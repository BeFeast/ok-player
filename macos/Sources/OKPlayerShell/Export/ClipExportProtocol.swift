import Foundation

// Scoped clip export protocol types mirroring rust/crates/okp-session/src/clip_export.rs
// and pinned by rust/crates/okp-session/fixtures/clip_export/*.json.

enum ClipExportFormat: String, Codable, CaseIterable, Equatable {
    case videoClip = "video_clip"
    case animatedGif = "animated_gif"

    var fileExtension: String {
        switch self {
        case .videoClip: "mp4"
        case .animatedGif: "gif"
        }
    }

    var displayLabel: String {
        switch self {
        case .videoClip: "Video Clip (MP4)"
        case .animatedGif: "Animated GIF"
        }
    }
}

enum ClipExportAudio: String, Codable, Equatable {
    case original
    case muted
}

enum ClipLook: String, Codable, CaseIterable {
    case neutral, warm, cool, custom
}

struct ClipEdits: Codable, Equatable {
    var look: ClipLook
    var cubePath: String?
    var portraitPosition: UInt8?
    var assumeUntagged = false
}

enum ClipRenderOutput: Codable, Equatable {
    case preview
    case file(destination: String, audio: ClipExportAudio)
}

struct ClipFrameSteps: Codable, Equatable {
    var fps: Double
    var previousStart: String?
    var nextStart: String?
    var previousEnd: String?
    var nextEnd: String?
}

enum ClipExporterMode: String, Codable, CaseIterable, Equatable {
    case auto
    case executable
    case disabled
}

enum ClipExportAction: Codable, Equatable {
    case configure(mode: ClipExporterMode, executable: String? = nil)
    case start(startSeconds: Double, endSeconds: Double, format: ClipExportFormat, destination: String)
    case startWithAudio(startSeconds: Double, endSeconds: Double, format: ClipExportFormat,
                        destination: String, audio: ClipExportAudio)
    case startForSource(sourceGeneration: UInt64, startSeconds: Double, endSeconds: Double,
                        format: ClipExportFormat, destination: String, audio: ClipExportAudio)
    case render(sourceGeneration: UInt64, startSeconds: Double, endSeconds: Double,
                edits: ClipEdits, output: ClipRenderOutput)
    case cancel
    case dismiss
}

enum ClipExportActionResult: Codable, Equatable {
    case configured
    case started(jobId: UInt64, destination: String, requestedDurationSeconds: Double)
    case previewStarted(jobId: UInt64)
    case cancelling(jobId: UInt64)
    case dismissed
    case rejected(reason: String)
}

enum ClipExportJobState: String, Codable, CaseIterable, Equatable {
    case idle
    case running
    case cancelling
    case completed
    case cancelled
    case failed

    var isActive: Bool {
        self == .running || self == .cancelling
    }
}

struct ClipExportJobView: Codable, Equatable {
    var state: ClipExportJobState = .idle
    var jobId: UInt64?
    var format: ClipExportFormat?
    var destination: String?
    var requestedStartSeconds: Double?
    var requestedEndSeconds: Double?
    var requestedDurationSeconds: Double?
    var actualDurationSeconds: Double?
    var outputBytes: UInt64?
    var progressFraction: Double?
    var progressPercent: UInt8?
    var statusLabel = ""
    var detailMessage: String?
    var canCancel = false
}

struct ClipExportView: Codable, Equatable {
    var sourceEligible = false
    var sourceReason: String?
    var ffmpegAvailable = false
    var sourceTitle: String?
    var sourceDuration: Double?
    var abLoopStart: Double?
    var abLoopEnd: Double?
    var defaultStart: Double?
    var defaultEnd: Double?
    var defaultStartLabel = "00:00"
    var defaultEndLabel = "00:00"
    var evaluatedStartSeconds: Double?
    var evaluatedEndSeconds: Double?
    var evaluatedStartLabel: String?
    var evaluatedEndLabel: String?
    var rangeReady = false
    var rangeReason = ""
    var requestedDurationSeconds: Double?
    var requestedDurationLabel: String?
    var suggestedFilename = "clip.mp4"
    var format: ClipExportFormat = .videoClip
    var job = ClipExportJobView()
    var sourceGeneration: UInt64?
    var frameSteps: ClipFrameSteps?
    var previewPath: String?
}
