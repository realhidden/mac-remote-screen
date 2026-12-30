import AVFoundation
import os
import CoreAudio
import CoreMedia
import Foundation
import ScreenCaptureKit

/// Sound for a clone-mode screen: the Mac's output goes to the screen's speakers, the screen's
/// microphone comes back as an input device. Only while the stream mirrors a real display - the
/// same rule as keyboard and pointer. Wire format is s16le 48 kHz (stereo out, mono in),
/// see common/src/lib.rs `audio`; the sound going out may be compressed (`Adpcm`).
public enum AudioWire {
    public static let magic: UInt8 = 0x41 // 'A'
    public static let format = "s16le48000"
    public static let rate = 48_000
    /// Largest payload either side sends or accepts.
    public static let maxPayload = 4096

    /// In a record's flags: compressed.
    public static let flagAdpcm: UInt8 = 0x01

    /// One audio record: audio header (flags, ts 0, length) + PCM.
    public static func record(_ pcm: [UInt8], flags: UInt8 = 0) -> [UInt8] {
        var out = [UInt8]()
        out.reserveCapacity(Wire.frameHeaderLen + pcm.count)
        out.append(magic)
        out.append(flags)
        appendBE32(0, to: &out)
        appendBE32(UInt32(pcm.count), to: &out)
        out += pcm
        return out
    }

    /// Split PCM into records of at most `maxPayload` bytes, on whole stereo frames.
    public static func records(_ pcm: [UInt8]) -> [[UInt8]] {
        stride(from: 0, to: pcm.count, by: maxPayload).map {
            record(Array(pcm[$0..<min($0 + maxPayload, pcm.count)]))
        }
    }

    /// Nothing anybody could hear: no sample further than one step from zero.
    static func isSilent(_ pcm: [UInt8]) -> Bool {
        stride(from: 0, to: pcm.count - 1, by: 2).allSatisfy {
            (-1...1).contains(Int16(bitPattern: UInt16(pcm[$0]) | UInt16(pcm[$0 + 1]) << 8))
        }
    }
}

/// How the Mac's sound goes to one screen: not at all to a muted one, compressed to a slow CPU, for
/// which the packets are more work than taking it apart, and compressed to any screen while the way
/// there is tight, until that has been over for a while.
public struct SoundChoice {
    public enum Form { case none, pcm, adpcm }
    static let tightFor = 30.0
    /// What the screen says it has a use for, `Wire.sound...`: PCM until it says something else.
    public var wanted = Wire.soundOn
    private var lastTight = Date.distantPast

    public init() {}

    public mutating func form(slow: Bool, tight: Bool, now: Date = Date()) -> Form {
        if tight { lastTight = now }
        guard wanted & Wire.soundOn != 0 else { return .none }
        let compress = slow || now.timeIntervalSince(lastTight) < Self.tightFor
        return compress && wanted & Wire.soundAdpcm != 0 ? .adpcm : .pcm
    }
}

/// Stereo sound at a quarter of the size: common/src/lib.rs `adpcm` says how and takes it apart.
public struct Adpcm {
    private static let step: [Int] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97,
        107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
        876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428,
        4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350,
        22385, 24623, 27086, 29794, 32767,
    ]
    private static let next = [-1, -1, -1, -1, 2, 4, 6, 8]
    /// Left's and right's place in `step`, kept from one record to the next.
    private var index = [0, 0]

    public init() {}

    /// The records for some PCM, each complete in itself.
    public mutating func records(_ pcm: [UInt8]) -> [[UInt8]] {
        var out: [[UInt8]] = []
        for from in stride(from: 0, to: pcm.count, by: AudioWire.maxPayload) {
            out.append(AudioWire.record(compress(pcm[from..<min(from + AudioWire.maxPayload, pcm.count)]), flags: AudioWire.flagAdpcm))
        }
        return out
    }

    private mutating func compress(_ pcm: ArraySlice<UInt8>) -> [UInt8] {
        let frames = pcm.count / 4
        guard frames > 0 else { return [] }
        var out = [UInt8](repeating: 0, count: 8 + frames)
        for c in 0..<2 {
            func sample(_ f: Int) -> Int {
                let at = pcm.startIndex + f * 4 + c * 2
                return Int(Int16(bitPattern: UInt16(pcm[at]) | UInt16(pcm[at + 1]) << 8))
            }
            var value = sample(0), i = index[c]
            out[c * 4] = UInt8(truncatingIfNeeded: value >> 8)
            out[c * 4 + 1] = UInt8(truncatingIfNeeded: value)
            out[c * 4 + 2] = UInt8(i)
            for f in 0..<frames {
                let step = Self.step[i], off = sample(f) - value
                let code = min(7, abs(off) * 4 / step)
                let d = ((2 * code + 1) * step) >> 3
                value = max(-32768, min(32767, off < 0 ? value - d : value + d))
                i = max(0, min(88, i + Self.next[code]))
                out[8 + f] |= UInt8(off < 0 ? code | 8 : code) << (c * 4)
            }
            index[c] = i
        }
        return out
    }
}

/// Interleaved signed 16-bit little-endian from the float buffers ScreenCaptureKit delivers.
func pcm16Stereo(from sampleBuffer: CMSampleBuffer) -> [UInt8]? {
    guard let fmt = CMSampleBufferGetFormatDescription(sampleBuffer),
          let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(fmt)?.pointee,
          asbd.mFormatID == kAudioFormatLinearPCM else { return nil }
    var sizeNeeded = 0
    CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer, bufferListSizeNeededOut: &sizeNeeded, bufferListOut: nil, bufferListSize: 0,
        blockBufferAllocator: nil, blockBufferMemoryAllocator: nil, flags: 0, blockBufferOut: nil)
    let raw = UnsafeMutableRawPointer.allocate(byteCount: sizeNeeded, alignment: 16)
    defer { raw.deallocate() }
    let list = raw.bindMemory(to: AudioBufferList.self, capacity: 1)
    var block: CMBlockBuffer?
    guard CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer, bufferListSizeNeededOut: nil, bufferListOut: list, bufferListSize: sizeNeeded,
        blockBufferAllocator: nil, blockBufferMemoryAllocator: nil, flags: 0, blockBufferOut: &block) == noErr
    else { return nil }
    let buffers = UnsafeMutableAudioBufferListPointer(list)
    let frames = CMSampleBufferGetNumSamples(sampleBuffer)
    let channels = Int(asbd.mChannelsPerFrame)
    guard frames > 0, channels >= 1, asbd.mBitsPerChannel == 32,
          asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0 else { return nil }
    let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0
    func sample(_ f: Int, _ c: Int) -> Float {
        if planar {
            guard c < buffers.count, let p = buffers[c].mData?.assumingMemoryBound(to: Float.self) else { return 0 }
            return p[f]
        }
        guard let p = buffers[0].mData?.assumingMemoryBound(to: Float.self) else { return 0 }
        return p[f * channels + c]
    }
    var out = [UInt8](repeating: 0, count: frames * 4)
    for f in 0..<frames {
        for c in 0..<2 {
            let v = sample(f, min(c, channels - 1))
            let s = Int16(max(-1, min(1, v)) * 32767)
            let u = UInt16(bitPattern: s)
            out[f * 4 + c * 2] = UInt8(u & 0xFF)
            out[f * 4 + c * 2 + 1] = UInt8(u >> 8)
        }
    }
    return out
}

/// The Mac's system sound, captured with ScreenCaptureKit (no virtual driver needed; this
/// process's own sound is excluded).
public final class SystemAudioCapture: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private var stream: SCStream?
    private let onPCM: ([UInt8]) -> Void
    private let queue = DispatchQueue(label: "hu.hidden.mrs.audio")
    private var silent = 0 // bytes in a row, on `queue`

    public init(onPCM: @escaping ([UInt8]) -> Void) {
        self.onPCM = onPCM
    }

    public func start() {
        Task {
            do {
                let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
                guard let display = content.displays.first else { print("[audio] no display to attach capture to"); return }
                let config = SCStreamConfiguration()
                config.capturesAudio = true
                config.excludesCurrentProcessAudio = true
                config.sampleRate = AudioWire.rate
                config.channelCount = 2
                // The stream has to carry a picture; make it the cheapest one there is.
                config.width = 2
                config.height = 2
                config.minimumFrameInterval = CMTime(value: 1, timescale: 1)
                let stream = SCStream(filter: SCContentFilter(display: display, excludingWindows: []),
                                      configuration: config, delegate: self)
                try stream.addStreamOutput(self, type: .audio, sampleHandlerQueue: queue)
                try await stream.startCapture()
                self.stream = stream
                print("[audio] capturing the Mac's sound")
            } catch {
                print("[audio] capture failed: \(error) (needs Screen Recording access)")
            }
        }
    }

    public func stop() {
        let s = stream
        stream = nil
        Task { try? await s?.stopCapture() }
    }

    public func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
                       of type: SCStreamOutputType) {
        guard type == .audio, sampleBuffer.isValid, let pcm = pcm16Stereo(from: sampleBuffer) else { return }
        silent = AudioWire.isSilent(pcm) ? silent + pcm.count : 0
        // Half a second of silence, then nothing: 1.5 Mbit/s for no sound, and 130 packets a second.
        if silent <= AudioWire.rate * 2 { onPCM(pcm) }
    }

    public func stream(_ stream: SCStream, didStopWithError error: Error) {
        print("[audio] capture stopped: \(error.localizedDescription)")
    }
}

/// A 440 Hz tone at 48 kHz stereo, paced in real time, for tests that have no sound to capture.
public final class ToneSource: @unchecked Sendable {
    private var timer: DispatchSourceTimer?
    private var n = 0
    private let onPCM: ([UInt8]) -> Void

    public init(onPCM: @escaping ([UInt8]) -> Void) { self.onPCM = onPCM }

    public func start() {
        let t = DispatchSource.makeTimerSource(queue: DispatchQueue(label: "hu.hidden.mrs.tone"))
        t.schedule(deadline: .now(), repeating: .milliseconds(20))
        t.setEventHandler { [weak self] in
            guard let self else { return }
            var out = [UInt8](repeating: 0, count: 960 * 4) // 20 ms
            for f in 0..<960 {
                let v = Int16(sin(Double(self.n) * 440 * 2 * .pi / 48_000) * 8000)
                self.n += 1
                let u = UInt16(bitPattern: v)
                for c in 0..<2 {
                    out[f * 4 + c * 2] = UInt8(u & 0xFF)
                    out[f * 4 + c * 2 + 1] = UInt8(u >> 8)
                }
            }
            self.onPCM(out)
        }
        t.resume()
        timer = t
    }

    public func stop() { timer?.cancel(); timer = nil }
}

/// Our own audio driver (server/MicDriver): the input "MRS Microphone", fed through a hidden output.
public enum MicDriver {
    public static let bundleName = "MRSMicrophone.driver"
    public static let installedPath = "/Library/Audio/Plug-Ins/HAL/" + bundleName

    public static var installed: Bool { device("MRSMicrophoneFeed") != nil }

    /// An app is recording from it.
    public static var inUse: Bool {
        guard let id = device("MRSMicrophone") else { return false }
        var a = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyDeviceIsRunningSomewhere,
                                           mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var v: UInt32 = 0, size: UInt32 = 4
        return AudioObjectGetPropertyData(id, &a, 0, nil, &size, &v) == noErr && v != 0
    }

    static func device(_ uid: String) -> AudioDeviceID? {
        var a = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
                                           mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var cf = uid as CFString
        var id: AudioDeviceID = 0, size = UInt32(MemoryLayout<AudioDeviceID>.size)
        let e = withUnsafeMutablePointer(to: &cf) {
            AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &a,
                                       UInt32(MemoryLayout<CFString>.size), $0, &size, &id)
        }
        return e == noErr && id != kAudioObjectUnknown ? id : nil
    }
}

/// The screen's microphone behind "MRS Microphone": asks for its sound (`onWant`) while an app
/// records from the device, and plays it in then.
public final class MicFeed: @unchecked Sendable {
    private let queue = DispatchQueue(label: "hu.hidden.mrs.mic", qos: .userInitiated)
    private let onWant: (Bool) -> Void
    private var timer: DispatchSourceTimer?
    private var playback: MicWriter?

    public init(onWant: @escaping (Bool) -> Void) { self.onWant = onWant }

    public func start() {
        queue.async { [self] in
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.schedule(deadline: .now(), repeating: 0.5, leeway: .milliseconds(100))
            t.setEventHandler { [weak self] in self?.check() }
            t.resume()
            timer = t
        }
    }

    private func check() {
        let want = MicDriver.inUse
        if want, playback == nil {
            playback = MicWriter()
            if playback != nil { onWant(true) }
        } else if !want, playback != nil {
            onWant(false)
            playback?.stop()
            playback = nil
        }
    }

    public func write(_ pcm: [UInt8]) { queue.async { self.playback?.write(pcm) } }

    public func stop() {
        queue.sync {
            timer?.cancel()
            timer = nil
            playback?.stop()
            playback = nil
        }
    }
}

/// The screen's microphone sound, on its way from the network to the driver: about 60 ms wait here,
/// for the WiFi's unevenness. Written on one thread, read on the audio thread.
public final class MicBuffer: @unchecked Sendable {
    static let target = 2880, most = 9600 // frames: 60 ms, 200 ms
    private let ring = UnsafeMutablePointer<Float32>.allocate(capacity: 16384)
    private let lock = OSAllocatedUnfairLock()
    private var head = 0, count = 0, playing = false

    public init() {}
    deinit { ring.deallocate() }

    /// Mono s16le.
    public func write(_ pcm: [UInt8]) {
        lock.withLockUnchecked {
            for i in 0..<pcm.count / 2 {
                let s = Int16(bitPattern: UInt16(pcm[i * 2]) | UInt16(pcm[i * 2 + 1]) << 8)
                ring[(head + count) & 16383] = Float32(s) / 32768
                count += 1
                // Too far behind (a stall, or the screen's clock runs faster): skip to the newest.
                if count > Self.most { head += count - Self.target; count = Self.target }
            }
        }
    }

    /// The next samples; silence until enough has come in, and again after running dry.
    public func read(_ out: UnsafeMutablePointer<Float32>, _ frames: Int) {
        lock.withLockUnchecked {
            if !playing, count >= Self.target { playing = true }
            let n = playing ? min(frames, count) : 0
            for i in 0..<n { out[i] = ring[(head + i) & 16383] }
            for i in n..<max(n, frames) { out[i] = 0 }
            head += n
            count -= n
            if n < frames { playing = false }
        }
    }
}

/// Plays into our own driver's hidden output, which takes just this format (48 kHz mono float).
/// Not with AVAudioEngine: that stops itself when it is pointed at a device with another format.
final class MicWriter {
    private let device: AudioDeviceID
    private let buffer = MicBuffer()
    private var proc: AudioDeviceIOProcID?

    init?() {
        guard let id = MicDriver.device("MRSMicrophoneFeed") else { return nil }
        device = id
        let e = AudioDeviceCreateIOProcIDWithBlock(&proc, id, nil) { [buffer] _, _, _, out, _ in
            for b in UnsafeMutableAudioBufferListPointer(out) {
                guard let p = b.mData?.assumingMemoryBound(to: Float32.self) else { continue }
                buffer.read(p, Int(b.mDataByteSize) / 4)
            }
        }
        guard e == noErr, let proc, AudioDeviceStart(id, proc) == noErr else {
            NSLog("[audio] microphone: cannot play into the driver (%d)", e)
            stop()
            return nil
        }
    }

    func write(_ pcm: [UInt8]) { buffer.write(pcm) }

    func stop() {
        guard let p = proc else { return }
        AudioDeviceStop(device, p)
        AudioDeviceDestroyIOProcID(device, p)
        proc = nil
    }
}

/// The screen's microphone, played into a virtual loopback device (BlackHole and the like) so it
/// shows up as an input elsewhere. Pick one by (part of) its name, or leave the name empty to look
/// for it.
public final class MicPlayback: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false)!
    private(set) public var deviceName = ""
    private var scheduled = 0
    private let lock = NSLock()
    private var observer: NSObjectProtocol?

    /// Names tried, in order, when none was given.
    static let loopbackHints = ["BlackHole", "Loopback", "Soundflower", "VB-Cable"]

    public init?(deviceHint: String) {
        guard let (id, name) = Self.findOutputDevice(hint: deviceHint) else {
            print("[audio] microphone: no loopback output device found"
                  + (deviceHint.isEmpty ? "" : " matching \"\(deviceHint)\"")
                  + ". Install a virtual audio device (e.g. BlackHole) to receive this screen's microphone.")
            return nil
        }
        var dev = id
        guard let unit = engine.outputNode.audioUnit,
              AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                   &dev, UInt32(MemoryLayout<AudioDeviceID>.size)) == noErr else {
            print("[audio] microphone: cannot route to \(name)")
            return nil
        }
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: format)
        do { try engine.start() } catch { print("[audio] microphone engine: \(error)"); return nil }
        player.play()
        // Changing the device can stop the engine a moment after it started.
        observer = NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: engine,
                                                          queue: .main) { [weak self] _ in
            guard let self, !self.engine.isRunning, (try? self.engine.start()) != nil else { return }
            self.player.play()
        }
        deviceName = name
        print("[audio] microphone plays into \(name)")
    }

    /// Name of the loopback output device that would be used, or nil when there is none.
    public static func availableDevice(hint: String) -> String? {
        findOutputDevice(hint: hint)?.1
    }

    /// Mono s16le 48 kHz from the screen.
    public func write(_ pcm: [UInt8]) {
        let frames = pcm.count / 2
        guard frames > 0, let buf = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames)) else { return }
        buf.frameLength = AVAudioFrameCount(frames)
        let dst = buf.floatChannelData![0]
        for i in 0..<frames {
            let s = Int16(bitPattern: UInt16(pcm[i * 2]) | UInt16(pcm[i * 2 + 1]) << 8)
            dst[i] = Float(s) / 32768
        }
        lock.lock()
        // Latency guard: a backlog of more than ~300 ms is stale, drop the new chunk.
        if scheduled > 14 { lock.unlock(); return }
        scheduled += 1
        lock.unlock()
        player.scheduleBuffer(buf) { [weak self] in
            self?.lock.lock(); self?.scheduled -= 1; self?.lock.unlock()
        }
    }

    public func stop() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        player.stop()
        engine.stop()
    }

    static func findOutputDevice(hint: String) -> (AudioDeviceID, String)? {
        var size: UInt32 = 0
        var addr = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDevices,
                                              mScope: kAudioObjectPropertyScopeGlobal,
                                              mElement: kAudioObjectPropertyElementMain)
        guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size) == noErr else { return nil }
        var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &ids) == noErr else { return nil }
        func name(_ id: AudioDeviceID) -> String {
            var a = AudioObjectPropertyAddress(mSelector: kAudioObjectPropertyName,
                                               mScope: kAudioObjectPropertyScopeGlobal,
                                               mElement: kAudioObjectPropertyElementMain)
            var cf: Unmanaged<CFString>?
            var sz = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
            guard AudioObjectGetPropertyData(id, &a, 0, nil, &sz, &cf) == noErr, let s = cf?.takeRetainedValue() else { return "" }
            return s as String
        }
        func hasOutput(_ id: AudioDeviceID) -> Bool {
            var a = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreams,
                                               mScope: kAudioDevicePropertyScopeOutput,
                                               mElement: kAudioObjectPropertyElementMain)
            var sz: UInt32 = 0
            return AudioObjectGetPropertyDataSize(id, &a, 0, nil, &sz) == noErr && sz > 0
        }
        let candidates = ids.filter(hasOutput).map { ($0, name($0)) }
        let wanted = hint.isEmpty ? loopbackHints : [hint]
        for h in wanted {
            if let m = candidates.first(where: { $0.1.localizedCaseInsensitiveContains(h) }) { return m }
        }
        return nil
    }
}

/// `mrs-server --audio-selftest [--mic-device NAME]`: capture the Mac's sound for a few seconds and
/// report bytes and peak level, then play a tone into the microphone loopback device. A quick way
/// to see whether Screen Recording access and the loopback device are set up, without a screen.
public func runAudioSelfTest(arguments: [String]) -> Never {
    setvbuf(stdout, nil, _IOLBF, 0)
    var bytes = 0
    var peak: Int16 = 0
    let lock = NSLock()
    let capture = SystemAudioCapture { pcm in
        lock.lock(); defer { lock.unlock() }
        bytes += pcm.count
        for i in stride(from: 0, to: pcm.count - 1, by: 2) {
            let s = Int16(bitPattern: UInt16(pcm[i]) | UInt16(pcm[i + 1]) << 8)
            peak = max(peak, s == Int16.min ? Int16.max : abs(s))
        }
    }
    print("[selftest] capturing the Mac's sound for 6 s - play something")
    capture.start()
    Thread.sleep(forTimeInterval: 6)
    capture.stop()
    lock.lock()
    print("[selftest] captured \(bytes) bytes (\(bytes / (AudioWire.rate * 4)) s), peak \(peak) of 32767"
          + (bytes == 0 ? "  -> nothing arrived: grant Screen Recording access to this terminal/app" : ""))
    lock.unlock()

    let hint = arguments.firstIndex(of: "--mic-device").flatMap { arguments.indices.contains($0 + 1) ? arguments[$0 + 1] : nil } ?? ""
    if let mic = MicPlayback(deviceHint: hint) {
        print("[selftest] playing a 440 Hz tone into \(mic.deviceName) for 3 s")
        var n = 0
        for _ in 0..<150 {
            var pcm = [UInt8](repeating: 0, count: 960 * 2)
            for f in 0..<960 {
                let u = UInt16(bitPattern: Int16(sin(Double(n) * 440 * 2 * .pi / 48_000) * 8000))
                n += 1
                pcm[f * 2] = UInt8(u & 0xFF); pcm[f * 2 + 1] = UInt8(u >> 8)
            }
            mic.write(pcm)
            Thread.sleep(forTimeInterval: 0.02)
        }
        mic.stop()
    }
    exit(0)
}
