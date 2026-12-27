import Accelerate
import Foundation
import VideoToolbox
import CoreMedia
import CoreVideo
import CX264

/// H.264 encoder using VideoToolbox (VTCompressionSession).
/// Feeds BGRA pixel data, delivers H.264 Annex-B NAL units out.
/// For a screen with a slow CPU (`easy`) x264 instead, whose stream takes little decoding: x264enc.c.
public final class H264Encoder: NSObject {
    private var session: VTCompressionSession?
    private let easy: Bool
    /// Only used on `x264Queue`, also to open and close it.
    private var x264: OpaquePointer?
    private let x264Queue = DispatchQueue(label: "mrs.x264", qos: .userInteractive)
    private let width: Int32
    private let height: Int32
    private let fps: Int32
    private(set) var bitrate: Int
    private var outputCallback: (([UInt8], Bool) -> Void)?
    private var frameIndex: Int64 = 0
    /// Set by `requestKeyFrame()`, cleared once it has been honoured. Not
    /// atomic: it is written from the server's own queue and read on the
    /// encoder's output path, and a lost request is harmless because the flag
    /// is re-asserted on every client connect. Making it atomic would imply a
    /// guarantee the path does not need.
    private var forceNextKeyFrame = false
    /// SPS+PPS in Annex-B form, pulled from the format description once. Prepended to
    /// each keyframe so a decoder can (re)initialize at any keyframe.
    private var spspps: [UInt8] = []
    /// The brightness to apply on the way in. A table over pixels this encoder
    /// is copying anyway, not a second pass over them.
    private var brightness: BrightnessControl

    /// Longest gap between keyframes the encoder may leave. Nothing on the wire needs one (see
    /// `start`); this only bounds how long a screen shows a decoder's mistake.
    static let keyFrameSeconds = 60

    /// The average alone is only a wish: a full-screen moving picture went out at 17 Mbit/s for a
    /// setting of 12, and an old screen's decoding time follows the bits. VideoToolbox stays far under
    /// a limit: at 1.0 times the setting that scene got 6 Mbit/s, at 1.8 it gets the 12. Bytes, seconds.
    private static func rateLimits(_ bitrate: Int) -> [Double] { [Double(bitrate) * 1.8 / 8 * 0.5, 0.5] }

    public init(width: Int32, height: Int32, fps: Int32, bitrate: Int = 8_000_000,
                brightness: BrightnessControl = BrightnessControl(), easy: Bool = false) {
        self.easy = easy
        self.width = width
        self.height = height
        self.fps = fps
        self.bitrate = bitrate
        self.brightness = brightness
    }

    public func start(onFrame: @escaping ([UInt8], Bool) -> Void) {
        self.outputCallback = onFrame
        if easy {
            x264 = x264Queue.sync { mrs_x264_open(width, height, fps, Int32(bitrate)) }
            if x264 != nil { return }
            print("[h264] no x264: VideoToolbox instead")
        }

        let properties: [String: Any] = [
            kVTCompressionPropertyKey_AverageBitRate as String: bitrate,
            kVTCompressionPropertyKey_DataRateLimits as String: Self.rateLimits(bitrate),
            kVTCompressionPropertyKey_ExpectedFrameRate as String: fps,
            // One keyframe a minute, not per second. The transport is TCP, so nothing is ever lost
            // and a P-frame chain cannot break; a client that joins or resumes gets a keyframe on
            // demand (`requestKeyFrame`, asserted on every connect). A once-a-second IDR is the
            // largest thing in a screen stream and was most of the bitrate on a quiet desktop.
            kVTCompressionPropertyKey_MaxKeyFrameInterval as String: Int(fps) * Self.keyFrameSeconds,
            kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration as String: Self.keyFrameSeconds,
            kVTCompressionPropertyKey_RealTime as String: true,
            // No B-frames. VideoToolbox used them by default - half the slices
            // of a live capture were B - which costs a frame of lookahead in
            // the encoder and, because the SPS then cannot promise zero
            // reordering, makes the client's decoder hold up to a DPB's worth
            // of pictures (4 at level 3.2, ~130 ms) before showing any.
            kVTCompressionPropertyKey_AllowFrameReordering as String: false,
            // CAVLC, not CABAC: parsing CABAC was 60% of the decode time on the screens, which are
            // old laptops. Same frames, 2026-12: decode + convert 1.63 -> 1.23 ms (edge264) and
            // 1.95 -> 1.32 ms (openh264, the 32-bit Macs) for 13% more bits and 0.9 dB at 51 dB.
            kVTCompressionPropertyKey_H264EntropyMode as String: kVTH264EntropyMode_CAVLC,
            // What the screens decode, and what `submit` and DisplayCapture hand over.
            kVTCompressionPropertyKey_YCbCrMatrix as String: kCVImageBufferYCbCrMatrix_ITU_R_601_4,
        ]

        var sessionOut: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: kCFAllocatorDefault,
            outputCallback: { (refcon, _sourceFrameRefCon, encodeStatus, infoFlags, sampleBuffer) in
                guard let refcon else { return }
                let enc = Unmanaged<H264Encoder>.fromOpaque(refcon).takeUnretainedValue()
                if encodeStatus == noErr, let sb = sampleBuffer {
                    enc.handleOutput(sampleBuffer: sb, infoFlags: infoFlags)
                }
            },
            refcon: UnsafeMutableRawPointer(Unmanaged.passUnretained(self).toOpaque()),
            compressionSessionOut: &sessionOut
        )

        guard status == noErr, let s = sessionOut else {
            print("[h264] VTCompressionSessionCreate failed: \(status)")
            return
        }

        let propertyStatus = VTSessionSetProperties(
            s,
            propertyDictionary: properties as CFDictionary
        )
        if propertyStatus != noErr {
            print("[h264] failed to configure encoder properties: \(propertyStatus)")
        }
        VTCompressionSessionPrepareToEncodeFrames(s)
        self.session = s
        print("[h264] encoder ready: \(width)x\(height)@\(fps) bitrate=\(bitrate / 1000)kbps")
    }

    /// Change the target bitrate on a running encoder.
    ///
    /// VideoToolbox takes this live - it is a session property, not an
    /// allocation - so adapting quality does not mean tearing down the encoder
    /// and dropping every client. The frame rate is deliberately not touched:
    /// a live display cannot be reconfigured (docs/VIRTUAL-DISPLAY.md hazard 1)
    /// and the rate a client asks for is not ours to second-guess.
    ///
    /// Returns false if the session refused it, so a caller can leave its own
    /// idea of the current bitrate alone rather than believing a change that
    /// did not happen.
    @discardableResult
    public func setBitrate(_ newBitrate: Int) -> Bool {
        if x264 != nil, newBitrate > 0 {
            x264Queue.async { [self] in x264.map { mrs_x264_bitrate($0, Int32(newBitrate)) } }
            return true
        }
        guard let s = session, newBitrate > 0 else { return false }
        let property: [String: Any] = [
            kVTCompressionPropertyKey_AverageBitRate as String: newBitrate,
            kVTCompressionPropertyKey_DataRateLimits as String: Self.rateLimits(newBitrate),
        ]
        let status = VTSessionSetProperties(s, propertyDictionary: property as CFDictionary)
        guard status == noErr else {
            print("[h264] live bitrate change to \(newBitrate / 1000)kbps refused: \(status)")
            return false
        }
        print("[h264] bitrate now \(newBitrate / 1000)kbps")
        return true
    }

    /// Ask for the next frame out to be a keyframe, whatever the interval says.
    ///
    /// Set when a client connects to a stream that was paused because nobody was
    /// watching. Without it a resuming stream can be undecodable for a whole
    /// `MaxKeyFrameInterval`, and a static screen may never produce one at all -
    /// which is a client that connects, receives a handshake, and then shows
    /// nothing. Safe to call from any thread and any time, including when
    /// nothing is being encoded: the flag simply waits for the next frame.
    private struct PoolKey: Hashable {
        let width: Int
        let height: Int
        let format: OSType
    }
    private var pools: [PoolKey: CVPixelBufferPool] = [:]

    public func requestKeyFrame() {
        forceNextKeyFrame = true
    }

    /// From a pool rather than a fresh IOSurface-backed allocation per frame. VideoToolbox
    /// returns buffers to the pool when it is done with them, so in the steady state this
    /// allocates nothing.
    private func makeBuffer(width: Int, height: Int, format: OSType) -> CVPixelBuffer? {
        let key = PoolKey(width: width, height: height, format: format)
        if pools[key] == nil {
            var created: CVPixelBufferPool?
            let attrs: [String: Any] = [
                kCVPixelBufferWidthKey as String: width,
                kCVPixelBufferHeightKey as String: height,
                kCVPixelBufferPixelFormatTypeKey as String: format,
                kCVPixelBufferIOSurfacePropertiesKey as String: [:] as CFDictionary,
            ]
            CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attrs as CFDictionary, &created)
            pools[key] = created
        }
        var out: CVPixelBuffer?
        let status = pools[key].map { CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, $0, &out) } ?? kCVReturnError
        if status != kCVReturnSuccess { print("[h264] could not make a pixel buffer: \(status)") }
        return out
    }

    /// Feed a frame for encoding.
    ///
    /// Both capture layouts are handled natively. VideoToolbox takes biplanar
    /// 4:2:0 directly, so the `SCStream` path does **no** conversion: the
    /// planes are copied straight into a `CVPixelBuffer` of the same format.
    /// Converting 4:2:0 to BGRA first would mean touching every pixel on the
    /// CPU, which is more work than the capture and the encode put together.
    public func encodeFrame(_ frame: CapturedFrame) {
        guard session != nil || x264 != nil else { return }

        let pixelFormat: OSType
        switch frame.format {
        case .bgra:
            pixelFormat = kCVPixelFormatType_32BGRA
        case .biplanar420:
            pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        }

        guard let buffer = makeBuffer(width: frame.width, height: frame.height, format: pixelFormat) else { return }

        CVPixelBufferLockBaseAddress(buffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }

        // One snapshot for the whole frame, taken once. The control is behind a
        // lock and this runs on the capture queue, so reading it per pixel
        // would be absurd; reading it per frame is what makes a slider move
        // take effect on the next frame instead of the next stream.
        let lut = brightness.snapshot()

        if frame.format == .bgra {
            let base = CVPixelBufferGetBaseAddress(buffer)!
            let bpr = CVPixelBufferGetBytesPerRow(buffer)
            // The source stride, not width*4. ScreenCaptureKit pads rows to a
            // 64-byte boundary, so a 1366-wide BGRA frame arrives with a
            // stride of 5504 rather than 5464. Copying as if it were tight
            // reads short on every row and shears the picture progressively
            // down the frame.
            let rowSize = min(frame.bytesPerRow, frame.width * 4)
            frame.luma.withUnsafeBytes { src in
                let sPtr = src.baseAddress!.assumingMemoryBound(to: UInt8.self)
                if let table = lut.rgb, rowSize >= frame.width * 4 {
                    // Brightness replaces the copy rather than following it.
                    // Same single pass over the same bytes, so this is not an
                    // extra full-frame operation: measured 0.525ms against
                    // 0.151ms for the `memcpy` loop at 1366x768, and the
                    // difference is the table lookup, not another read of the
                    // frame. Verified byte-exact against the same table applied
                    // one byte at a time, with differing source and destination
                    // strides, and with the destination's row padding left
                    // untouched.
                    var s = vImage_Buffer(
                        data: UnsafeMutableRawPointer(mutating: sPtr),
                        height: vImagePixelCount(frame.height),
                        width: vImagePixelCount(frame.width), rowBytes: frame.bytesPerRow)
                    var d = vImage_Buffer(
                        data: UnsafeMutableRawPointer(base), height: vImagePixelCount(frame.height),
                        width: vImagePixelCount(frame.width), rowBytes: bpr)
                    table.withUnsafeBufferPointer { t in
                        _ = vImageTableLookUp_ARGB8888(&s, &d, t.baseAddress!, t.baseAddress!,
                                                       t.baseAddress!, t.baseAddress!,
                                                       vImage_Flags(kvImageNoFlags))
                    }
                    return
                }
                for y in 0..<frame.height {
                    memcpy(
                        base.assumingMemoryBound(to: UInt8.self).advanced(by: y * bpr),
                        sPtr.advanced(by: y * frame.bytesPerRow),
                        rowSize
                    )
                }
            }
        } else {
            // Biplanar: luma is plane 0, the interleaved CbCr is plane 1. The
            // buffer's own strides are used on both sides, so a capture stride
            // wider than width*1.5 still lands correctly.
            guard let chroma = frame.chroma,
                  let lumaBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 0),
                  let chromaBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 1) else { return }
            let lumaBpr = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
            let lumaSrcBpr = frame.bytesPerRow
            let chromaBpr = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1)
            let chromaSrcBpr = frame.chromaBytesPerRow

            frame.luma.withUnsafeBytes { src in
                let sPtr = src.baseAddress!.assumingMemoryBound(to: UInt8.self)
                if let table = lut.luma, lumaSrcBpr >= frame.width, lumaBpr >= frame.width {
                    // The substitution the whole design rests on, and the
                    // cheapest version of it: one pass over the luma plane
                    // either way, 0.074ms against the 0.029ms the `memcpy` loop
                    // below costs. Chroma is deliberately not touched - it is a
                    // colour difference, and scaling it would drain colour out
                    // of the image instead of dimming it.
                    var s = vImage_Buffer(
                        data: UnsafeMutableRawPointer(mutating: sPtr),
                        height: vImagePixelCount(frame.height),
                        width: vImagePixelCount(frame.width), rowBytes: lumaSrcBpr)
                    var d = vImage_Buffer(
                        data: UnsafeMutableRawPointer(lumaBase), height: vImagePixelCount(frame.height),
                        width: vImagePixelCount(frame.width), rowBytes: lumaBpr)
                    table.withUnsafeBufferPointer { t in
                        _ = vImageTableLookUp_Planar8(&s, &d, t.baseAddress!,
                                                      vImage_Flags(kvImageNoFlags))
                    }
                    return
                }
                for y in 0..<frame.height {
                    memcpy(lumaBase.assumingMemoryBound(to: UInt8.self).advanced(by: y * lumaBpr),
                           sPtr.advanced(by: y * lumaSrcBpr),
                           min(lumaSrcBpr, frame.width))
                }
            }
            chroma.withUnsafeBytes { src in
                let sPtr = src.baseAddress!.assumingMemoryBound(to: UInt8.self)
                for y in 0..<(frame.height / 2) {
                    memcpy(chromaBase.assumingMemoryBound(to: UInt8.self).advanced(by: y * chromaBpr),
                           sPtr.advanced(by: y * chromaSrcBpr),
                           min(chromaSrcBpr, (frame.width + 1) / 2 * 2))
                }
            }
        }

        submit(buffer)
    }

    /// Encode a captured surface as it is: no copy, unless the picture is dimmed.
    public func encode(_ source: CVPixelBuffer) {
        guard session != nil || x264 != nil else { return }
        submit(dimmed(source) ?? source)
    }

    /// `source` with the brightness applied, or nil at full brightness (or on failure).
    private func dimmed(_ source: CVPixelBuffer) -> CVPixelBuffer? {
        guard let table = brightness.snapshot().luma,
              CVPixelBufferGetPixelFormatType(source) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
              let copy = makeBuffer(width: CVPixelBufferGetWidth(source), height: CVPixelBufferGetHeight(source),
                                    format: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange) else { return nil }
        CVBufferPropagateAttachments(source, copy)
        CVPixelBufferLockBaseAddress(source, .readOnly)
        CVPixelBufferLockBaseAddress(copy, [])
        defer {
            CVPixelBufferUnlockBaseAddress(copy, [])
            CVPixelBufferUnlockBaseAddress(source, .readOnly)
        }
        func plane(_ b: CVPixelBuffer, _ i: Int, bytesPerPixel: Int) -> vImage_Buffer {
            vImage_Buffer(data: CVPixelBufferGetBaseAddressOfPlane(b, i),
                          height: vImagePixelCount(CVPixelBufferGetHeightOfPlane(b, i)),
                          width: vImagePixelCount(CVPixelBufferGetWidthOfPlane(b, i) * bytesPerPixel),
                          rowBytes: CVPixelBufferGetBytesPerRowOfPlane(b, i))
        }
        // Luma only: chroma is a colour difference (see `BrightnessLUT.luma`).
        var y = plane(source, 0, bytesPerPixel: 1), yOut = plane(copy, 0, bytesPerPixel: 1)
        vImageTableLookUp_Planar8(&y, &yOut, table, vImage_Flags(kvImageNoFlags))
        var c = plane(source, 1, bytesPerPixel: 2), cOut = plane(copy, 1, bytesPerPixel: 2)
        vImageCopyBuffer(&c, &cOut, 1, vImage_Flags(kvImageNoFlags))
        return copy
    }

    private var transfer: VTPixelTransferSession?

    /// BGRA to BT.601 4:2:0, which is what the screens decode. Given BGRA, the encoder converts
    /// with BT.709 at these sizes whatever its matrix property says, and every saturated colour
    /// is off (pure red came out as 233,0,2).
    private func bt601(_ source: CVPixelBuffer) -> CVPixelBuffer? {
        guard CVPixelBufferGetPixelFormatType(source) == kCVPixelFormatType_32BGRA else { return nil }
        if transfer == nil {
            VTPixelTransferSessionCreate(allocator: nil, pixelTransferSessionOut: &transfer)
            if let transfer {
                VTSessionSetProperty(transfer, key: kVTPixelTransferPropertyKey_DestinationYCbCrMatrix,
                                     value: kCVImageBufferYCbCrMatrix_ITU_R_601_4)
            }
        }
        guard let transfer, let out = makeBuffer(
            width: CVPixelBufferGetWidth(source), height: CVPixelBufferGetHeight(source),
            format: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            VTPixelTransferSessionTransferImage(transfer, from: source, to: out) == noErr else { return nil }
        return out
    }

    private func submit(_ source: CVPixelBuffer) {
        let buffer = bt601(source) ?? source
        let pts = CMTime(value: frameIndex, timescale: fps)
        let dur = CMTime(value: 1, timescale: fps)
        frameIndex += 1

        // Force the first frame to be a keyframe (IDR) so a fresh decoder has an entry
        // point immediately; subsequent keyframes follow MaxKeyFrameInterval.
        // `forceNextKeyFrame` is the same request made from outside, which is
        // what a client connecting to a resumed stream needs - it cannot wait
        // out the interval, and the screen may well be static.
        let wantsKeyFrame = frameIndex == 1 || forceNextKeyFrame
        if wantsKeyFrame { forceNextKeyFrame = false }
        if x264 != nil {
            x264Queue.async { [self] in encodeEasy(buffer, key: wantsKeyFrame) }
            return
        }
        guard let s = session else { return }
        let frameProperties = wantsKeyFrame
            ? [kVTEncodeFrameOptionKey_ForceKeyFrame as String: kCFBooleanTrue] as CFDictionary : nil
        let status = VTCompressionSessionEncodeFrame(
            s, imageBuffer: buffer, presentationTimeStamp: pts, duration: dur,
            frameProperties: frameProperties, sourceFrameRefcon: nil, infoFlagsOut: nil)
        if status != noErr { print("[h264] encodeFrame error: \(status)") }
    }

    /// On `x264Queue`.
    private func encodeEasy(_ b: CVPixelBuffer, key: Bool) {
        guard let x264, CVPixelBufferGetPixelFormatType(b) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
              CVPixelBufferGetWidth(b) >= Int(width), CVPixelBufferGetHeight(b) >= Int(height) else { return }
        CVPixelBufferLockBaseAddress(b, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(b, .readOnly) }
        guard let y = CVPixelBufferGetBaseAddressOfPlane(b, 0), let uv = CVPixelBufferGetBaseAddressOfPlane(b, 1) else { return }
        var out: UnsafePointer<UInt8>?, isKey = false
        let n = mrs_x264_encode(x264, y.assumingMemoryBound(to: UInt8.self), Int32(CVPixelBufferGetBytesPerRowOfPlane(b, 0)),
                                uv.assumingMemoryBound(to: UInt8.self), Int32(CVPixelBufferGetBytesPerRowOfPlane(b, 1)),
                                key, &out, &isKey)
        guard n > 0, let out else { print("[h264] x264 gave no picture"); return }
        outputCallback?([UInt8](UnsafeBufferPointer(start: out, count: Int(n))), isKey)
    }

    private func handleOutput(sampleBuffer: CMSampleBuffer, infoFlags: VTEncodeInfoFlags) {
        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }

        // A keyframe is a sample not marked "not sync".
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false)
            as? [[CFString: Any]]
        let isKeyFrame = !(attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false)

        // Pull SPS/PPS from the format description on the first access unit, and prepend them to
        // every keyframe so a decoder can (re)initialize there.
        if spspps.isEmpty { extractParamSets(from: sampleBuffer) }
        let prefix = isKeyFrame ? spspps : []

        let length = CMBlockBufferGetDataLength(blockBuffer)
        var status: OSStatus = noErr
        let out = [UInt8](unsafeUninitializedCapacity: prefix.count + length) { dst, count in
            _ = dst.initialize(from: prefix)
            let au = dst.baseAddress! + prefix.count
            status = CMBlockBufferCopyDataBytes(blockBuffer, atOffset: 0, dataLength: length, destination: au)
            if status == noErr { lengthsToStartCodes(au, length) }
            count = status == noErr ? prefix.count + length : 0
        }
        guard status == noErr else { return }
        outputCallback?(out, isKeyFrame)
    }

    /// Extract the parameter sets (SPS, PPS, and any SPS extensions) from the sample
    /// buffer's format description into `spspps` (Annex-B form: `00 00 00 01 <nal>` for
    /// each, in order).
    private func extractParamSets(from sampleBuffer: CMSampleBuffer) {
        guard let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer) else { return }
        var count: size_t = 0
        guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            formatDesc,
            parameterSetIndex: 0,
            parameterSetPointerOut: nil,
            parameterSetSizeOut: nil,
            parameterSetCountOut: &count,
            nalUnitHeaderLengthOut: nil
        ) == noErr else {
            print("[h264] failed to read parameter-set count")
            return
        }
        var out: [UInt8] = []
        for i in 0..<Int(count) {
            var ptr: UnsafePointer<UInt8>?
            var size: size_t = 0
            guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                formatDesc,
                parameterSetIndex: size_t(i),
                parameterSetPointerOut: &ptr,
                parameterSetSizeOut: &size,
                parameterSetCountOut: nil,
                nalUnitHeaderLengthOut: nil
            ) == noErr, let p = ptr, size > 0 else { continue }
            out += [0, 0, 0, 1]
            out += Array(UnsafeBufferPointer(start: p, count: Int(size)))
        }
        if !out.isEmpty {
            spspps = out
            print("[h264] SPS/PPS captured (\(count) NAL unit(s), \(spspps.count) bytes Annex-B)")
        }
    }

    public func stop() {
        x264Queue.sync {
            if let x264 { mrs_x264_close(x264) }
            x264 = nil
        }
        if let s = session {
            // Let the callbacks in flight finish: they hold an unretained pointer to `self`.
            VTCompressionSessionCompleteFrames(s, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(s)
        }
        session = nil
    }
}

/// H.264 as VideoToolbox emits it (each NAL unit behind a 4-byte big-endian length) to Annex-B,
/// in place: a start code is four bytes too.
func lengthsToStartCodes(_ p: UnsafeMutablePointer<UInt8>, _ count: Int) {
    var i = 0
    while i + 4 <= count {
        let n = Int(p[i]) << 24 | Int(p[i + 1]) << 16 | Int(p[i + 2]) << 8 | Int(p[i + 3])
        (p[i], p[i + 1], p[i + 2], p[i + 3]) = (0, 0, 0, 1)
        i += 4 + n
    }
}
