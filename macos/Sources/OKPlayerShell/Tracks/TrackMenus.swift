import Foundation

// The audio and subtitle menus as plain values, built from the session's `tracks`
// view. The OSC popovers and the menu bar's Audio and Subtitles submenus render the
// same items, so what they list and what choosing an item sends is decided here
// and tested without AppKit. Every label and readout is the session's.

/// What choosing a track menu item does.
enum TrackMenuAction: Equatable {
    /// `Command.selectTrack` with this kind and id; `nil` turns subtitles off.
    case select(kind: TrackKind, id: Int64?)
    /// Subtitles of YouTube, which the session reads first.
    case selectCaption(language: String, automatic: Bool)
    /// Select or turn off the secondary subtitle track.
    case selectSecondary(id: Int64?)
    case replayDialogue
    case secondaryOnPause(enabled: Bool)
    case openScenes
    case openSubtitleServices
    /// Open Create with Scribe for the playing file, Jellyfin or YouTube video.
    case openTranscription
    /// Open the subtitle file panel, which the shell carries out (`add-subtitle`).
    case addSubtitle
    /// Step to the previous or next subtitle cue.
    case stepCue(SubtitleCueStep)
    /// Open the supported subtitle text search panel.
    case openSearch
    /// The same panel, for a viewer who hears a line that the subtitles show too early or too late.
    case matchLine
    /// Cycle the subtitle style preset.
    case cycleStyle
    /// Open Settings → Subtitles.
    case openSubtitleSettings
    /// Run a registry command the session carries out: the delay and size steps.
    case invoke(id: String)
    case resetDelay, resetSize
}

/// One item of a track menu.
struct TrackMenuItem: Equatable {
    enum Kind: Equatable {
        /// A track to switch to; checked while it plays.
        case choice
        /// An action such as Add Subtitle File….
        case command
        /// A section heading inside a track menu (for example, Secondary).
        case sectionHeader
        /// Text in place of an empty list.
        case placeholder
        case separator
    }

    var kind: Kind
    var title = ""
    var checked = false
    var enabled = false
    var action: TrackMenuAction?
    var detail: String? = nil
    /// A tooltip in place of the title.
    var help: String? = nil

    static let separator = TrackMenuItem(kind: .separator)
}

/// A subtitle adjustment row of the subtitle popover: the value and its two steps.
struct SubtitleAdjustment: Equatable {
    var title: String
    /// The session's readout: `+50 ms`, `110%`.
    var value: String
    var enabled: Bool
    var decrease: TrackMenuAction
    var increase: TrackMenuAction
    var reset: TrackMenuAction
    var decreaseHelp: String
    var increaseHelp: String
}

enum TrackMenus {
    /// The registry command that opens the subtitle file panel; the shell carries it out.
    static let addSubtitle = "add-subtitle"
    static let previousCue = "subtitle-previous-cue"
    static let nextCue = "subtitle-next-cue"
    static let delayForward = "subtitle-delay-forward"
    static let delayBack = "subtitle-delay-back"
    static let sizeUp = "subtitle-size-up"
    static let sizeDown = "subtitle-size-down"
    /// The delay and size steps, which show a readout.
    static let steps: Set<String> = [delayForward, delayBack, sizeUp, sizeDown]
    /// The registry rows the menu bar shows as the Audio and Subtitles submenus.
    static let audioCommand = "audio-track"
    static let subtitlesCommand = "subtitles"

    /// The Audio menu: one item per audio track, the playing one checked.
    static func audioItems(_ view: TracksView?) -> [TrackMenuItem] {
        let rows = view?.audio ?? []
        guard !rows.isEmpty else {
            return [TrackMenuItem(kind: .placeholder, title: "No audio tracks")]
        }
        return rows.map { choice(.audio, $0, enabled: view?.adjustable ?? false) }
    }

    /// The Subtitles menu: Off and one item per subtitle track, then Add Subtitle File….
    static func subtitleItems(_ view: TracksView?) -> [TrackMenuItem] {
        let enabled = view?.adjustable ?? false
        let rows = view?.subtitles ?? [TrackChoice(id: nil, label: "Off", selected: true)]
        return rows.map { choice(.subtitle, $0, enabled: enabled) } + [
            .separator,
            TrackMenuItem(kind: .command, title: "Add Subtitle File…", enabled: enabled, action: .addSubtitle),
        ]
    }

    /// The extended Subtitles popover and menu: primary tracks, optional secondary tracks,
    /// dialogue replay, search, subtitle providers, style cycling and Settings.
    static func extendedSubtitleItems(_ view: SubtitleSettingsView, captions: [CaptionOffer] = [],
                                      secondaryGuardDisabled: Bool = false) -> [TrackMenuItem] {
        var items = view.primaryTracks.map { choice(.subtitle, $0, enabled: view.hasMedia) }
        items += captions.map { caption($0, enabled: view.hasMedia) }
        items.append(.separator)
        items.append(TrackMenuItem(kind: .command, title: "Match a Line to the Film…", enabled: view.search.available, action: .matchLine))
        if view.canOfferSecondary {
            items.append(.separator)
            items.append(TrackMenuItem(kind: .sectionHeader, title: "Secondary"))
            for row in view.secondaryTracks {
                let allowSelection = secondaryGuardDisabled ? view.hasMedia : (view.hasMedia && !row.isPrimary)
                let checked = secondaryGuardDisabled ? (row.selected || row.isPrimary) : row.selected
                items.append(TrackMenuItem(
                    kind: .choice,
                    title: row.label,
                    checked: checked,
                    enabled: allowSelection,
                    action: .selectSecondary(id: row.id),
                    detail: row.isPrimary && !secondaryGuardDisabled ? "Primary" : nil
                ))
            }
            let onPause = view.secondaryOnPause == true
            items.append(TrackMenuItem(
                kind: .command, title: "Show on Pause and Replay Only",
                checked: onPause, enabled: view.hasMedia,
                action: .secondaryOnPause(enabled: !onPause)
            ))
        }
        items.append(.separator)
        items.append(TrackMenuItem(kind: .command, title: "Add Subtitle File…", enabled: view.hasMedia, action: .addSubtitle))
        items.append(TrackMenuItem(kind: .command, title: "Get Subtitles…", enabled: view.hasMedia, action: .openSubtitleServices))
        items.append(TrackMenuItem(kind: .command, title: "Transcribe with Scribe…", enabled: view.hasMedia, action: .openTranscription))
        items.append(TrackMenuItem(kind: .command, title: "What Did They Say?", enabled: view.hasMedia, action: .replayDialogue))
        items.append(TrackMenuItem(kind: .command, title: "Find a Scene…", enabled: view.hasMedia, action: .openScenes))
        items.append(TrackMenuItem(kind: .command, title: "Previous Subtitle Cue", enabled: view.canStepCue, action: .stepCue(.previous)))
        items.append(TrackMenuItem(kind: .command, title: "Next Subtitle Cue", enabled: view.canStepCue, action: .stepCue(.next)))
        items.append(TrackMenuItem(
            kind: .command,
            title: "Search Current Subtitle…",
            enabled: view.search.available,
            action: .openSearch,
            detail: view.search.available ? nil : view.search.message
        ))
        items.append(TrackMenuItem(
            kind: .command,
            title: "Style: \(view.styleLabel)",
            enabled: view.hasMedia && view.presetApplies,
            action: .cycleStyle,
            detail: view.presetStatus
        ))
        items.append(.separator)
        items.append(TrackMenuItem(
            kind: .command,
            title: "More in Settings → Subtitles",
            enabled: true,
            action: .openSubtitleSettings
        ))
        return items
    }

    static func extendedAdjustments(_ view: SubtitleSettingsView) -> [SubtitleAdjustment] {
        [
            SubtitleAdjustment(title: "Delay", value: view.delay.label, enabled: view.hasMedia,
                               decrease: .invoke(id: delayBack), increase: .invoke(id: delayForward), reset: .resetDelay,
                               decreaseHelp: "Show subtitles earlier", increaseHelp: "Show subtitles later"),
            SubtitleAdjustment(title: "Size", value: view.liveScale.label, enabled: view.hasMedia,
                               decrease: .invoke(id: sizeDown), increase: .invoke(id: sizeUp), reset: .resetSize,
                               decreaseHelp: "Make subtitles smaller", increaseHelp: "Make subtitles larger"),
        ]
    }

    /// The items for `kind`.
    static func items(_ kind: TrackKind, _ view: TracksView?) -> [TrackMenuItem] {
        kind == .audio ? audioItems(view) : subtitleItems(view)
    }

    /// The delay and size rows of the subtitle popover, stepping like Z / Shift+Z and [ / ].
    static func adjustments(_ view: TracksView?) -> [SubtitleAdjustment] {
        guard let view else { return [] }
        return [
            SubtitleAdjustment(title: "Delay", value: view.subtitleDelay.label, enabled: view.adjustable,
                               decrease: .invoke(id: delayBack), increase: .invoke(id: delayForward), reset: .resetDelay,
                               decreaseHelp: "Show subtitles earlier", increaseHelp: "Show subtitles later"),
            SubtitleAdjustment(title: "Size", value: view.subtitleScale.label, enabled: view.adjustable,
                               decrease: .invoke(id: sizeDown), increase: .invoke(id: sizeUp), reset: .resetSize,
                               decreaseHelp: "Make subtitles smaller", increaseHelp: "Make subtitles larger"),
        ]
    }

    /// The session command `action` sends; `nil` for shell-owned panels/navigation.
    static func command(for action: TrackMenuAction) -> Command? {
        switch action {
        case .select(let kind, let id): return .selectTrack(kind: kind, id: id)
        case .selectCaption(let language, let automatic): return .selectCaption(language: language, automatic: automatic)
        case .selectSecondary(let id): return .subtitles(action: .selectSecondary(id: id))
        case .stepCue(let direction): return .subtitles(action: .stepCue(direction: direction))
        case .cycleStyle: return .subtitles(action: .cycleStyle)
        case .replayDialogue: return .subtitles(action: .replayDialogue)
        case .secondaryOnPause(let enabled): return .subtitles(action: .secondaryOnPause(enabled: enabled))
        case .invoke(let id): return .invokeCommand(id: id)
        case .resetDelay: return .setSubtitleDelay(seconds: 0)
        case .resetSize: return .setSubtitleScale(scale: 1)
        case .addSubtitle, .openSearch, .matchLine, .openSubtitleSettings, .openScenes, .openSubtitleServices, .openTranscription:
            return nil
        }
    }

    /// The on-screen readout after the registry command `id` ran; `nil` for a
    /// command without one.
    static func readout(after id: String, in view: TracksView) -> String? {
        switch id {
        case delayForward, delayBack: return "Subtitle delay: \(view.subtitleDelay.label)"
        case sizeUp, sizeDown: return "Subtitle size: \(view.subtitleScale.label)"
        default: return nil
        }
    }

    /// A row below the tracks, in the words of the Linux player.
    private static func caption(_ offer: CaptionOffer, enabled: Bool) -> TrackMenuItem {
        let title: String
        switch offer.state {
        case .offered: title = offer.label
        case .loading: title = offer.label + " · loading…"
        case .failed: title = offer.label + " · did not load, try again"
        }
        return TrackMenuItem(kind: .choice, title: title, enabled: enabled && offer.state != .loading,
                             action: .selectCaption(language: offer.language, automatic: offer.automatic), help: offer.message)
    }

    private static func choice(_ kind: TrackKind, _ row: TrackChoice, enabled: Bool) -> TrackMenuItem {
        TrackMenuItem(kind: .choice, title: row.label, checked: row.selected, enabled: enabled,
                      action: .select(kind: kind, id: row.id), detail: row.audioDetail)
    }
}

/// The subtitle files the file panel offers: core `media_formats::SUBTITLE_EXTENSIONS`.
/// The session refuses any other file, whatever the panel lets through.
enum SubtitleFiles {
    static let extensions = ["srt", "ass", "ssa", "sub", "vtt", "idx", "sup"]
}
