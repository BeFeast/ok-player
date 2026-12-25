import AppKit

typealias AppearanceSelection = AppearanceTheme

enum AppearanceTheme: String, Codable, CaseIterable {
    case light, dark, auto

    var appearanceOverride: NSAppearance? {
        switch self {
        case .light: return NSAppearance(named: .aqua)
        case .dark: return NSAppearance(named: .darkAqua)
        case .auto: return nil
        }
    }
}

enum SettingsPage: String, Codable {
    case appearance, playback, subtitles, video, audio, shortcuts, integration, updates, advanced, about

    var tint: NSColor {
        switch self {
        case .appearance: return .systemOrange
        case .playback, .updates: return .systemBlue
        case .video, .integration: return .systemIndigo
        case .subtitles: return .systemTeal
        case .audio: return .systemPink
        case .shortcuts, .advanced, .about: return .secondaryLabelColor
        }
    }

    var symbol: String {
        switch self {
        case .appearance: return "sun.max.fill"
        case .playback: return "play.circle"
        case .subtitles: return "captions.bubble.fill"
        case .video: return "display"
        case .audio: return "speaker.wave.2.fill"
        case .shortcuts: return "keyboard"
        case .integration: return "link"
        case .updates: return "arrow.down.circle"
        case .advanced: return "curlybraces"
        case .about: return "info.circle"
        }
    }
}

struct SettingsDestination: Codable, Equatable {
    let id: SettingsPage
    let title: String
    let available: Bool
}

struct SettingsSearchHit: Codable, Equatable {
    let label: String
    let destination: SettingsDestination
}

struct SettingsState: Codable, Equatable {
    let theme: AppearanceTheme
    let sections: [SettingsDestination]
    let about: SettingsDestination
    /// What to tell the viewer once about a settings file that could not be used.
    var notice: String?
}

struct GaplessSettingState: Codable, Equatable {
    let enabled: Bool
    let available: Bool
    let stateLabel: String
    let actionLabel: String
    let detail: String

    static let deferred = GaplessSettingState(
        enabled: false, available: false, stateLabel: "Deferred", actionLabel: "Unavailable",
        detail: "OK Player currently loads the next item after end-of-file, so continuous audio cannot be guaranteed."
    )
}

struct PlaybackSettingsState: Codable, Equatable {
    let resume: Bool
    let autoAdvance: Bool
    let `repeat`: RepeatMode
    let shuffle: Bool
    let defaultVolume: Double
    let gapless: GaplessSettingState

    static let `default` = PlaybackSettingsState(
        resume: true, autoAdvance: true, repeat: .off, shuffle: false, defaultVolume: 100.0, gapless: .deferred
    )
}

struct PlaybackSettingsPatch: Equatable {
    var resume: Bool?
    var autoAdvance: Bool?
    var `repeat`: RepeatMode?
    var shuffle: Bool?
    var gapless: Bool?
    var defaultVolume: Double?
}
