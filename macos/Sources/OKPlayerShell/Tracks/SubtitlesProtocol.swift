import Foundation

// Wire documents for scoped subtitle settings, secondary tracks, cue navigation,
// supported text search, and reserved provider capabilities
// (rust/crates/okp-session/src/subtitles.rs), pinned by fixtures/subtitles/*.json.

enum SubtitleCueStep: String, Codable, CaseIterable, Equatable {
    case previous, next
}

enum SubtitleAction: Codable, Equatable {
    /// `kept`: the viewer had it before the film opened again at the same address. `location` is the
    /// address the file belongs to: another film can open before its generation is read.
    case preloadJellyfin(path: String, language: String, name: String? = nil, sourceGeneration: UInt64, kept: Bool = false, location: String? = nil)
    /// The choice for this film: no pick of the viewer that goes on along the queue. Only what is
    /// remembered for the first film of a queue goes on.
    case restore(id: Int64? = nil, path: String? = nil, remembered: Bool = false)
    case driftAnchor(cueIndex: UInt64, context: SubtitleCueContext, first: Bool)
    case replayDialogue
    case secondaryOnPause(enabled: Bool)
    case selectSecondary(id: Int64?)
    case restoreSecondary(id: Int64?)
    case updateSettings(
        scale: Double? = nil,
        position: Int64? = nil,
        style: String? = nil,
        defaultLanguage: String? = nil,
        clearDefaultLanguage: Bool = false,
        autoLoadExternal: Bool? = nil
    )
    case stepCue(direction: SubtitleCueStep)
    case seekToCue(startSeconds: Double, context: SubtitleCueContext)
    case syncCue(cueIndex: UInt64, context: SubtitleCueContext)
    case undoCueSync(context: SubtitleCueContext)
    case cycleStyle
    case attemptScribe
    case attemptOnlineSearch
}

enum SubtitleActionResult: Codable, Equatable {
    case retimedSrt(text: String)
    case done(message: String, settings: SubtitleSettingsView)
    case unchanged(message: String, settings: SubtitleSettingsView)
    case unavailable(message: String)
    case failed(message: String)
}

/// What is on in the opening `sourceGeneration`; `path` is that of a track in a file of its own.
struct SubtitleNow: Codable, Equatable {
    var sourceGeneration: UInt64
    var trackId: Int64?
    var path: String?
    var delay: Double
}

struct SubtitleLanguageChoice: Codable, Equatable {
    var value: String?
    var label: String
}

struct SubtitleStyleChoice: Codable, Equatable {
    var key: String
    var label: String
}

struct SecondaryTrackChoice: Codable, Equatable {
    var id: Int64?
    var label: String
    var selected: Bool
    var isPrimary: Bool
}

struct SubtitleSearchCapabilityView: Codable, Equatable {
    var available: Bool
    var reason: String
    var message: String

    static let noActiveTrack = SubtitleSearchCapabilityView(
        available: false,
        reason: "no_active_track",
        message: "Select a subtitle track to search"
    )
}

struct SubtitleServiceStatusView: Codable, Equatable {
    var label: String
    var badge: String
    var message: String
    var available: Bool
}

struct SubtitleSettingsView: Codable, Equatable {
    var scale: Double
    var position: Int64
    var style: String
    var styleLabel: String
    var defaultLanguage: String?
    var autoLoadExternal: Bool
    var languageOptions: [SubtitleLanguageChoice]
    var styleOptions: [SubtitleStyleChoice]
    var hasMedia: Bool
    var primaryLabel: String
    var secondaryLabel: String
    var primaryTracks: [TrackChoice]
    var canOfferSecondary: Bool
    var secondaryOnPause: Bool? = nil
    var secondaryTracks: [SecondaryTrackChoice]
    var delay: SubtitleValue
    var liveScale: SubtitleValue
    var presetApplies: Bool
    var presetHint: String
    var presetStatus: String? = nil
    var canStepCue: Bool
    var search: SubtitleSearchCapabilityView
    var scribe: SubtitleServiceStatusView
    var onlineSearch: SubtitleServiceStatusView

    static let `default` = SubtitleSettingsView(
        scale: 1.0,
        position: 100,
        style: "Default",
        styleLabel: "Default",
        defaultLanguage: nil,
        autoLoadExternal: true,
        languageOptions: [
            SubtitleLanguageChoice(value: nil, label: "Last chosen language"),
            SubtitleLanguageChoice(value: "en,eng", label: "English"),
            SubtitleLanguageChoice(value: "ru,rus", label: "Russian"),
        ],
        styleOptions: [
            SubtitleStyleChoice(key: "Default", label: "Default"),
            SubtitleStyleChoice(key: "Bold", label: "Bold"),
            SubtitleStyleChoice(key: "Classic", label: "Classic"),
            SubtitleStyleChoice(key: "Contrast", label: "High contrast"),
        ],
        hasMedia: false,
        primaryLabel: "Off",
        secondaryLabel: "Off",
        primaryTracks: [TrackChoice(id: nil, label: "Off", selected: true)],
        canOfferSecondary: false,
        secondaryTracks: [SecondaryTrackChoice(id: nil, label: "Off", selected: true, isPrimary: false)],
        delay: SubtitleValue(value: 0.0, label: "0 ms", reported: 0.0),
        liveScale: SubtitleValue(value: 1.0, label: "100%", reported: 1.0),
        presetApplies: false,
        presetHint: "Presets apply to supported text subtitles. ASS/SSA keeps authored native styling, and image subtitles keep their bitmap appearance; size and position still apply.",
        presetStatus: nil,
        canStepCue: false,
        search: .noActiveTrack,
        scribe: SubtitleServiceStatusView(
            label: "Generate subtitles…",
            badge: "SOON",
            message: "Scribe subtitle generation is coming later. No network request will be made.",
            available: false
        ),
        onlineSearch: SubtitleServiceStatusView(
            label: "Search subtitles online…",
            badge: "SOON",
            message: "Online subtitle search is coming later. No network request will be made.",
            available: false
        )
    )
}

struct SubtitleCueMatchView: Codable, Equatable {
    var cueIndex: UInt64
    var context: SubtitleCueContext
    var startSeconds: Double
    var timestampLabel: String
    var text: String
}

struct SubtitleCueContext: Codable, Equatable {
    var sourceGeneration: UInt64
    var trackId: Int64
}

struct SubtitleSearchView: Codable, Equatable {
    var available: Bool
    var status: String
    var matches: [SubtitleCueMatchView]
}
