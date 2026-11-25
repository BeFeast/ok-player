import Foundation

/// Persisted output format for saved screenshots (`okp_core::settings::ScreenshotFormat`).
enum ScreenshotFormat: String, Codable, CaseIterable, Equatable {
    case png, jpeg, webp

    var label: String {
        switch self {
        case .png: return "PNG"
        case .jpeg: return "JPEG"
        case .webp: return "WebP"
        }
    }
}

/// Capture mode for a saved screenshot (`okp_core::screenshot::ScreenshotMode`).
enum ScreenshotMode: String, Codable, CaseIterable, Equatable {
    case clean
    case withSubtitles = "with_subtitles"
}

struct ScreenshotFormatOption: Codable, Equatable {
    var format: ScreenshotFormat
    var label: String
    var `extension`: String

    static let defaultOptions: [ScreenshotFormatOption] = [
        ScreenshotFormatOption(format: .png, label: "PNG", extension: "png"),
        ScreenshotFormatOption(format: .jpeg, label: "JPEG", extension: "jpg"),
        ScreenshotFormatOption(format: .webp, label: "WebP", extension: "webp"),
    ]
}

/// Settings → Video screenshot state projected by the Rust session.
struct ScreenshotSettingsView: Codable, Equatable {
    var format: ScreenshotFormat
    var availableFormats: [ScreenshotFormatOption]
    var configuredDirectory: String?
    var effectiveDirectory: String
    var defaultDirectory: String
    var canResetDirectory: Bool

    static let `default` = ScreenshotSettingsView(
        format: .png,
        availableFormats: ScreenshotFormatOption.defaultOptions,
        configuredDirectory: nil,
        effectiveDirectory: "",
        defaultDirectory: "",
        canResetDirectory: false
    )
}

/// Actions dispatched through `Command.screenshot`.
enum ScreenshotAction: Codable, Equatable {
    case saveClean
    case saveWithSubtitles
    case copyFrame
    case consumeClipboard(requestId: UInt64)
    case setSettings(format: ScreenshotFormat? = nil, directory: String? = nil, resetDirectory: Bool = false)
}

/// Synchronous reply to `Command.screenshot`.
enum ScreenshotActionResult: Codable, Equatable {
    case started(requestId: UInt64)
    case done(settings: ScreenshotSettingsView)
    case unavailable(message: String)
}

/// Asynchronous screenshot lifecycle events emitted in `Event.screenshot`.
enum ScreenshotEvent: Codable, Equatable {
    case captureDispatched(requestId: UInt64)
    case saved(requestId: UInt64, path: String, displayPath: String, mode: ScreenshotMode, format: ScreenshotFormat)
    case clipboardReady(requestId: UInt64, path: String)
    case canceled(requestId: UInt64, message: String)
    case failed(requestId: UInt64, message: String)
    case settingsChanged
}
