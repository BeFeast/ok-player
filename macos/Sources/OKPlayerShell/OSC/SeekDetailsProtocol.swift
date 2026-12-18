import AppKit
import COKPCore
import Foundation

// Scoped seek details, A–B loop, and seek hover preview protocol types mirroring
// rust/crates/okp-session/src/seek_details.rs and pinned by
// rust/crates/okp-session/fixtures/seek_details/*.json.

enum PreviewCapability: String, Codable, CaseIterable, Equatable {
    case unavailable
    case timeOnly = "time_only"
    /// The session has a local frame cache for this file or Jellyfin stream.
    case localThumbnail = "local_thumbnail"
}

enum AbLoopMarkKind: String, Codable, CaseIterable, Equatable {
    case start, end, combined
}

struct AbLoopMarker: Codable, Equatable {
    var time: Double
    var fraction: Double
    var kind: AbLoopMarkKind
    var label: String
}

struct AbLoopRegion: Codable, Equatable {
    var startFraction: Double
    var endFraction: Double
}

struct AbLoopView: Codable, Equatable {
    var a: Double?
    var b: Double?
    var active = false
    var looping = false
    var aLabel: String?
    var bLabel: String?
    var indicator: String?
    var markers: [AbLoopMarker] = []
    var region: AbLoopRegion?
    var clipExportReady = false
}

struct SeekDetailsView: Codable, Equatable {
    var hasMedia = false
    var seekable = false
    var liveUnknownDuration = false
    var position: Double?
    var duration: Double?
    var containerFps: Double?
    var currentFrame: Int64?
    var currentReadout: String?
    var copyTimeText: String?
    var goToTimeInitial = "0:00"
    var goToTimeHint = "Duration unknown"
    var previewCapability: PreviewCapability = .unavailable
    var sourceGeneration: UInt64 = 0
    var abLoop = AbLoopView()
}

struct SeekPreviewView: Codable, Equatable {
    var visible = false
    var capability: PreviewCapability = .unavailable
    var sourceGeneration: UInt64 = 0
    var fraction = 0.0
    var time = 0.0
    var timeLabel = "00:00"
    var chapterIndex: Int?
    var chapterTitle: String?
    var thumbnailTime: Double?
    var thumbnailKey: String?
    var thumbnailReady = false

    /// Both a cache hit and a later ready event must match the current hover.
    var frameKey: String? { capability == .localThumbnail ? thumbnailKey : nil }
}

enum SeekDetailsAction: Codable, Equatable {
    case frameStep(forward: Bool)
    case goToTime(text: String)
    case toggleAbLoop
    case clearAbLoop
    case copyCurrentTime
    case clearPreviewHover
}

enum SeekDetailsActionResult: Codable, Equatable {
    case stepped(target: Double, readout: String)
    case jumped(target: Double, readout: String)
    case invalidTimecode(message: String)
    case copiedTime(text: String, readout: String)
    case abLoopUpdated(abLoop: AbLoopView, notice: String?)
    case cleared
    case unavailable(message: String)
}

extension SessionClient {
    static let previewFrameWidth = 160
    static let previewFrameHeight = 90

    /// Copy one cached 160×90 native-order BGRx seek-preview frame from the Rust
    /// session's bounded cache and wrap it as an `NSImage`.
    func copyPreviewFrame(key: String) -> NSImage? {
        guard let handle else { return nil }
        let width = Self.previewFrameWidth
        let height = Self.previewFrameHeight
        var pixels = Data(count: width * height * 4)
        let count = UInt(pixels.count)
        let ok = key.withCString { cKey in
            pixels.withUnsafeMutableBytes { buffer in
                okp_session_copy_preview_frame(
                    handle,
                    cKey,
                    buffer.bindMemory(to: UInt8.self).baseAddress,
                    count
                )
            }
        }
        guard ok,
              let provider = CGDataProvider(data: pixels as CFData),
              let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        let format = CGBitmapInfo.byteOrder32Little.union(
            CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue)
        )
        guard let cgImage = CGImage(
            width: width,
            height: height,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: width * 4,
            space: colorSpace,
            bitmapInfo: format,
            provider: provider,
            decode: nil,
            shouldInterpolate: true,
            intent: .defaultIntent
        ) else { return nil }
        return NSImage(cgImage: cgImage, size: NSSize(width: 144, height: 81))
    }
}
