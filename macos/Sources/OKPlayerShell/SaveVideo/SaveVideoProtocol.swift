import Foundation

/// High-level lifecycle phase of a Save Video job (`okp_session::save_video::SaveVideoPhase`).
enum SaveVideoPhase: String, Codable, CaseIterable, Equatable {
    case idle
    case awaitingDestination = "awaiting_destination"
    case downloading
    case finalizing
    case copying
    case canceling
}

/// Actions dispatched through `Command.saveVideo`.
enum SaveVideoAction: Codable, Equatable {
    case prepare(sourceUrl: String? = nil, title: String? = nil)
    case confirmDestination(jobId: UInt64, path: String)
    case dismissPicker(jobId: UInt64, error: String? = nil)
    case cancel(jobId: UInt64? = nil)
}

/// Synchronous reply to `Command.saveVideo`.
enum SaveVideoActionResult: Codable, Equatable {
    case prepared(
        jobId: UInt64,
        originalUrl: String,
        title: String,
        suggestedFilename: String,
        requiredExtension: String,
        fromCache: Bool
    )
    case started(jobId: UInt64)
    case chooseAgain(
        jobId: UInt64,
        message: String,
        suggestedFilename: String,
        requiredExtension: String
    )
    case done
    case unavailable(message: String)
}

/// Portable snapshot returned by `Query.saveVideo`.
struct SaveVideoView: Codable, Equatable {
    var phase: SaveVideoPhase
    var jobId: UInt64?
    var originalUrl: String?
    var title: String?
    var suggestedFilename: String?
    var requiredExtension: String?
    var targetPath: String?
    var stageLabel: String?
    var progressFraction: Double?
    var percent: UInt8?
    var downloadedBytes: UInt64
    var totalBytes: UInt64?
    var canCancel: Bool
    var fromCache: Bool
    var currentSavedPath: String?

    static let idle = SaveVideoView(
        phase: .idle,
        jobId: nil,
        originalUrl: nil,
        title: nil,
        suggestedFilename: nil,
        requiredExtension: nil,
        targetPath: nil,
        stageLabel: nil,
        progressFraction: nil,
        percent: nil,
        downloadedBytes: 0,
        totalBytes: nil,
        canCancel: false,
        fromCache: false,
        currentSavedPath: nil
    )
}

/// Asynchronous Save Video lifecycle events emitted in `Event.saveVideo`.
enum SaveVideoEvent: Codable, Equatable {
    case progress(
        jobId: UInt64,
        phase: SaveVideoPhase,
        title: String,
        targetPath: String,
        stageLabel: String,
        progressFraction: Double?,
        percent: UInt8?,
        downloadedBytes: UInt64,
        totalBytes: UInt64?,
        canCancel: Bool
    )
    case chooseAgain(
        jobId: UInt64,
        message: String,
        suggestedFilename: String,
        requiredExtension: String
    )
    case saved(
        jobId: UInt64,
        originalUrl: String,
        path: String,
        displayPath: String,
        extension: String,
        bytes: UInt64,
        recordedMapping: Bool,
        notice: String
    )
    case canceled(jobId: UInt64, message: String)
    case dismissed(jobId: UInt64)
    case failed(jobId: UInt64, message: String)
}
