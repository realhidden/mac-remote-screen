import CoreMedia
import ScreenCaptureKit
import Foundation

/// Keeps the most recent sample so the test can report a real frame size.
final class LifetimeOutput: NSObject, SCStreamOutput, @unchecked Sendable {
    private static let lock = NSLock()
    private static var _last: (w: Int, h: Int)?
    static var lastSample: (w: Int, h: Int)? {
        lock.lock(); defer { lock.unlock() }; return _last
    }
    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer,
                of type: SCStreamOutputType) {
        guard type == .screen, let attachment = CMSampleBufferGetSampleAttachmentsArray(
            sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let first = attachment.first,
              let status = first[.status] as? Int,
              status == 0 else { return }
        let dims = CMSampleBufferGetFormatDescription(sample)
        var w = 0, h = 0
        if let dims {
            let size = CMVideoFormatDescriptionGetDimensions(dims)
            w = Int(size.width); h = Int(size.height)
        }
        Self.lock.lock(); Self._last = (w, h); Self.lock.unlock()
    }
}
