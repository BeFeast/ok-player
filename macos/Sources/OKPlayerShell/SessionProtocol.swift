import Foundation

// The JSON documents the Rust session exchanges with the shell (docs/session-abi.md).
//
// Every type mirrors one in rust/crates/okp-session/src/protocol.rs. Rust tags
// commands, results and events externally with snake_case names and writes every
// variant as an object, even an empty one. Swift's synthesised `Codable` for enums
// with labelled associated values produces the same shape once keys go through the
// snake_case strategies of `SessionJSON`. The golden documents in
// rust/crates/okp-session/fixtures pin it on both sides.

enum SessionJSON {
    /// The `schema_version` of every envelope this shell writes and reads.
    static let schemaVersion = 1

    static func makeDecoder() -> JSONDecoder {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return decoder
    }

    static func makeEncoder() -> JSONEncoder {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        encoder.outputFormatting = [.sortedKeys]
        return encoder
    }
}

enum Platform: String, Codable, CaseIterable {
    case linux, macos
}

struct AppIdentity: Codable, Equatable {
    var name: String
    var platform: Platform
}

struct MpvOption: Codable, Equatable {
    var name: String
    var value: String
}

/// What the shell passes when it creates a session.
struct SessionConfig: Codable, Equatable {
    var schemaVersion = SessionJSON.schemaVersion
    var app: AppIdentity
    var dataDir: String
    var configDir: String
    var cacheDir: String
    var hwdec: String?
    var mpvOptions: [MpvOption] = []
    /// The registry commands this shell carries out itself (dialogs, window and
    /// clipboard actions). A command neither the session nor the shell carries out
    /// is reported unavailable.
    var shellCommands: [String] = []
}

enum SourceKind: String, Codable, CaseIterable {
    case local, url
}

struct MediaSource: Codable, Equatable {
    var kind: SourceKind
    var location: String
}

enum SeekMode: String, Codable, CaseIterable {
    case absolute, relative
}

enum SeekPrecision: String, Codable, CaseIterable {
    case exact, keyframe
}

enum TrackKind: String, Codable, CaseIterable {
    case audio, subtitle
}

/// An intent from the shell. The session validates it before libmpv sees it.
enum Command: Codable, Equatable {
    case open(source: MediaSource, resumeFrom: Double? = nil, audioTrack: Int64? = nil, subtitleTrack: Int64? = nil)
    case close
    case restoreQueue
    /// Before `restoreQueue`, after an update: the film played when the viewer agreed to it, at this time.
    case playOn(pressed: String)
    case discardQueueResume
    /// `queueIncomplete`: the shell knows that the open queue is not all of it. This one never says so.
    case closeForQuit(queueIncomplete: Bool? = nil)
    case cancelUrlOpen(requestId: UInt64)
    case setPaused(paused: Bool)
    case togglePause
    case seek(seconds: Double, mode: SeekMode, precision: SeekPrecision)
    case setVolume(volume: Double)
    case setMute(muted: Bool)
    case setSpeed(speed: Double)
    /// `id: nil` turns that kind of track off.
    case selectTrack(kind: TrackKind, id: Int64?)
    /// Read these subtitles of the open YouTube video, one of the query `captions`, and select them
    /// once their text is there.
    case selectCaption(language: String, automatic: Bool)
    case setSubtitleDelay(seconds: Double)
    /// Run a command of the registry (`Query.commandRegistry`) by its id.
    case invokeCommand(id: String)
    /// A watch-history action, answered with `DispatchResult.history`.
    case history(action: HistoryAction)
    /// Open, step through and edit the playlist.
    case playlist(action: PlaylistAction)
    /// Change the volume by `delta` percent; the session clamps it (OSC/TransportProtocol.swift).
    case nudgeVolume(delta: Double)
    /// Mute as the core does: a level of 0 that the next toggle takes back to the
    /// last level above it (docs/session-abi.md, "Transport controls").
    case toggleMute
    /// Load a subtitle file for the current media and select it (Tracks/).
    case addSubtitle(path: String)
    /// Subtitle size as a factor, 1 = 100 %; the session keeps it within 0.25-4.
    case setSubtitleScale(scale: Double)
    /// Change the subtitle size by `delta` from the size the session asked for last.
    case nudgeSubtitleScale(delta: Double)
    /// Write the app theme through the shared settings profile.
    case setAppearanceTheme(theme: AppearanceSelection)
    case audioSettings(action: AudioSettingsAction)
    /// Persist and apply scoped playback settings defaults.
    case setPlaybackSettings(resume: Bool? = nil, autoAdvance: Bool? = nil, `repeat`: RepeatMode? = nil,
                             shuffle: Bool? = nil, gapless: Bool? = nil, defaultVolume: Double? = nil)
    /// On-demand Level 1 LRCLIB lookup, cancel, or endpoint configuration.
    case lyrics(action: LyricsAction)
    /// On-demand karaoke: start, cancel, playback mode, or service configuration.
    case karaoke(action: KaraokeAction)
    /// Configure how `yt-dlp` is discovered or overridden for this session.
    case configureUrlResolver(mode: UrlResolverMode, executable: String? = nil, timeoutMs: UInt64? = nil)
    case prefetchUrl(url: String?)
    /// Validate and execute an `ok-player://` link off the caller's thread.
    case handleLink(uri: String, origin: LinkOrigin)
    /// Route a command-line / companion / browser handoff argv.
    case handleLaunchArgs(args: [String], origin: LinkOrigin)
    /// Enable or disable handling incoming `ok-player://` links in OK Player.
    case setUriSchemeHandling(enabled: Bool)
    /// Chapter selection/navigation and persistent bookmark management.
    case chapters(action: ChaptersAction)
    /// Replay-cache settings, cancellation, and clear actions.
    case replayCache(action: ReplayCacheAction)
    /// Frame stepping, Go to Time, Copy current time, A–B loop, and seek preview hover cleanup.
    case seekDetails(action: SeekDetailsAction)
    /// Clean/subtitled screenshots, clipboard frame copy, and screenshot settings.
    case videoSettings(edit: VideoSettingsEdit)
    case setMpvConfig(text: String)
    case editShortcuts(edit: ShortcutEdit)
    case screenshot(action: ScreenshotAction)
    /// Shared interval clip/GIF export configuration, execution, cancellation, and dismissal.
    case clipExport(action: ClipExportAction)
    /// Scoped subtitle settings, secondary track, cue stepping, style cycling, and reserved services.
    case subtitles(action: SubtitleAction)
    /// Asynchronous Save Video preparation, destination confirmation, and cancellation.
    case saveVideo(action: SaveVideoAction)
    /// The shell's part of YouTube's bot-wall recovery (YouTube/YouTubeAccessProtocol.swift).
    case youtubeAccess(action: YoutubeAccessAction)
}

struct CommandEnvelope: Codable, Equatable {
    var schemaVersion = SessionJSON.schemaVersion
    var command: Command
}

enum RejectReason: String, Codable, CaseIterable {
    case noActiveMedia = "no_active_media"
    case notFinite = "not_finite"
    case malformed
    case unsupportedSchemaVersion = "unsupported_schema_version"
    case invalidArgument = "invalid_argument"
    case unknownCommand = "unknown_command"
    case unavailable
}

enum DispatchResult: Codable, Equatable {
    case accepted(requestId: UInt64)
    case noOp
    case rejected(reason: RejectReason, message: String)
    case failed(requestId: UInt64, message: String)
    /// An invoked registry command the shell carries out itself; nothing reached
    /// the engine.
    case perform
    /// The answer to a `history` command.
    case history(result: HistoryActionResult)
    /// The answer to a bookmark mutation inside a `chapters` command.
    case chapters(result: ChaptersActionResult)
    /// The answer to a `seek_details` command.
    case seekDetails(result: SeekDetailsActionResult)
    /// The answer to a `screenshot` command.
    case screenshot(result: ScreenshotActionResult)
    /// The answer to a `clip_export` command.
    case clipExport(result: ClipExportActionResult)
    /// The answer to a `subtitles` command.
    case subtitles(result: SubtitleActionResult)
    /// The answer to a `save_video` command.
    case saveVideo(result: SaveVideoActionResult)
    /// Carried out by the session itself (a playlist edit, or an open whose
    /// folders are being read); nothing reached the engine yet. Events report the
    /// effect.
    case applied
}

struct DispatchReply: Codable, Equatable {
    var schemaVersion: Int
    var result: DispatchResult
}

enum Query: Codable, Equatable {
    case snapshot
    case audioMetadata
    /// Local sidecar lyrics for the current audio track, projected at `at` or
    /// the current published playhead.
    case lyrics(at: Double? = nil)
    /// Local sidecar, disk cache, and on-demand LRCLIB lyrics for the current
    /// audio track, projected at `at` or the current published playhead.
    case lyricsLookup(at: Double? = nil)
    /// Opt in to current and upcoming word highlights for Karaoke Stage.
    case lyricsStage(at: Double? = nil)
    /// Karaoke state for the current audio file.
    case karaoke
    /// Karaoke service settings and the last connection test (Settings → Integration).
    case karaokeService
    /// See `SessionClient.windowFit` and `SessionClient.initialWindowFit`.
    case windowFit(video: WindowSize, backingScale: Double, visibleFrame: WindowRect, minSize: WindowSize?,
                   chrome: WindowSize?)
    case initialWindowFit(backingScale: Double, visibleFrame: WindowRect, minSize: WindowSize?, chrome: WindowSize?)
    case compactWindowSize(video: WindowSize, maximum: WindowSize, proposed: WindowSize?, current: WindowSize?)
    case compactWindowPlacement(frame: WindowRect, visibleFrame: WindowRect, snap: Bool)
    case videoClick(pressCount: Int32)
    /// Every registry command, resolved against the session state and the window
    /// state only the shell knows. Query it when a menu opens.
    case commandRegistry(fullscreen: Bool = false, miniPlayer: Bool = false)
    case commandSurface(fullscreen: Bool, page: CommandMenu, query: String)
    case compactCommandSurface(page: CommandMenu, query: String)
    /// Every bindable action with its chords on the config's platform.
    case shortcutTable
    /// The actions whose key repeats while held; every other one runs once per press.
    case repeatingShortcuts
    /// A watch-history query, answered with `QueryResult.history`.
    case history(query: HistoryQuery)
    /// The playlist as it is now.
    case playlist
    case queueView
    /// Chapters, current chapter, OSC chapter step eligibility, and bookmarks.
    case chapters
    case chapterFrames
    /// Scoped seek details: FPS/frame readout, Go to Time metadata, live fallback, and A–B loop.
    case seekDetails
    /// Hover preview projection (timecode, chapter, and scheduled thumbnail) at `fraction`.
    case seekPreview(fraction: Double)
    /// Scoped clip export eligibility, range validation, suggested filename, and active/recent job status.
    case clipExport(startText: String? = nil, endText: String? = nil, format: ClipExportFormat? = nil)
    /// What the transport controls show; with `at`, the readout at that position.
    case transport(at: Double? = nil)
    case oscLayout(width: Int, spacing: Int, padding: Int, slots: [OscSlotMeasure])
    /// What covers the video (Status/StatusProtocol.swift).
    case statusSurface
    /// The file types the Open panel offers (Open/OpenProtocol.swift).
    case openFormats
    /// What opening these local paths does, `folders` being those known to be
    /// folders (Open/OpenRouter.swift).
    case openPaths(paths: [String], folders: [String])
    /// Up-front Open URL state: `yt-dlp` availability, hint, and placeholder.
    case openUrlState
    /// Validate and plan user-supplied URL text without touching active playback.
    case planOpenUrl(text: String)
    /// What the audio and subtitle menus show (Tracks/TracksProtocol.swift).
    case tracks
    case settings
    case playbackSettings
    case audioSettings
    /// The Media Information sheet; `appBuild` and `platform` head its Copy all text.
    case mediaInformation(appBuild: String, platform: String)
    case mediaInformationWithPage(appBuild: String, platform: String)
    case settingsSearch(text: String)
    case engineDiagnostics
    /// Cheap pre-validation inspection of a candidate URI string.
    case inspectLink(uri: String)
    /// Evaluate platform probes + live session state for Settings → Integration.
    case integrationStatus(probe: IntegrationProbe)
    /// Current replay-cache status, active-source coverage, storage usage, and limits.
    case replayCache
    /// Current screenshot format and save folder settings.
    case videoSettings
    case advancedSettings
    case screenshotSettings
    /// Scoped subtitle defaults, live primary/secondary tracks, delay/size, style, and capabilities.
    case subtitleSettings
    /// The subtitles that YouTube has for the open video and that are no track yet.
    case captions
    case sceneSelection
    case jellyfinSubtitlePlayback(atEngine: Bool)
    /// The primary subtitle and the delay, asked of the engine itself, which waits a moment at most.
    case subtitleNow
    /// Search cues in the active supported external text subtitle track.
    case subtitleSearch(query: String, limit: UInt32? = nil)
    /// Current Save Video phase, progress, and remembered saved path.
    case saveVideo
}

struct QueryEnvelope: Codable, Equatable {
    var schemaVersion = SessionJSON.schemaVersion
    var query: Query
}

enum QueryResult: Codable, Equatable {
    case snapshot(snapshot: SessionSnapshot)
    case audioMetadata(source: MediaSource?, value: AudioMetadata?)
    case lyrics(lyrics: LyricsSnapshot)
    case lyricsLookup(lyrics: LyricsLookupSnapshot)
    case lyricsStage(lyrics: LyricsLookupSnapshot)
    case karaoke(karaoke: KaraokeSnapshot)
    case karaokeService(karaokeService: KaraokeServiceSnapshot)
    case windowFit(frame: WindowRect?)
    case compactWindowSize(size: WindowSize?)
    case videoClick(intent: VideoClickIntent)
    case commandRegistry(commands: [RegistryCommand])
    case commandSurface(surface: CommandSurface)
    case shortcutTable(shortcuts: [ShortcutRow])
    /// Shortcut action ids (`ShortcutRow.action`).
    case repeatingShortcuts(actions: [String])
    case history(result: HistoryQueryResult)
    case playlist(playlist: PlaylistState)
    case queueView(view: UpNextList)
    case chapters(view: ChaptersView)
    case chapterFrames(replayPath: String?, frames: [ChapterFrame])
    case seekDetails(view: SeekDetailsView)
    case seekPreview(preview: SeekPreviewView)
    case clipExport(view: ClipExportView)
    case transport(transport: TransportView)
    case oscLayout(layout: OscBarLayout)
    case statusSurface(surface: StatusSurface)
    case openFormats(formats: OpenFormats)
    case openPaths(plan: OpenPlan)
    case openUrlState(state: OpenUrlStateView)
    case openUrlPlan(plan: OpenUrlPlan)
    case tracks(tracks: TracksView)
    case settings(settings: SettingsState)
    case playbackSettings(playback: PlaybackSettingsState)
    case audioSettings(audio: AudioSettingsView)
    case mediaInformation(sourceGeneration: UInt64, status: Status, information: MediaInfoSheet?)
    case mediaInformationWithPage(sourceGeneration: UInt64, status: Status, information: MediaInfoSheet?)
    case settingsSearch(hits: [SettingsSearchHit])
    case engineDiagnostics(diagnostics: EngineDiagnostics)
    case linkInspection(inspection: LinkInspection)
    case integrationStatus(status: IntegrationStatusView)
    case replayCache(replayCache: ReplayCacheView)
    case videoSettings(settings: VideoSettingsView)
    case advancedSettings(settings: AdvancedSettingsView)
    case screenshotSettings(settings: ScreenshotSettingsView)
    case subtitleSettings(settings: SubtitleSettingsView)
    case captions(captions: [CaptionOffer])
    /// `subtitleCarried`: the subtitle that is on, or Off, was picked in an earlier row of the queue.
    /// `subtitleRun`: the same as long as the language may go on from one opening to the next.
    case sceneSelection(path: String?, trackId: Int64?, sourceGeneration: UInt64, subtitleCarried: Bool, subtitleRun: UInt64)
    case jellyfinSubtitlePlayback(playback: JellyfinSubtitlePlayback?)
    /// nil when the engine is busy, or something else has opened meanwhile.
    case subtitleNow(answer: SubtitleNow?)
    case subtitleSearch(search: SubtitleSearchView)
    case saveVideo(state: SaveVideoView)
    case rejected(reason: RejectReason, message: String)
}

struct QueryReply: Codable, Equatable {
    var schemaVersion: Int
    var result: QueryResult
}

enum CommandGroup: String, Codable, CaseIterable {
    case playbackNavigation = "playback_navigation"
    case tracksSubtitles = "tracks_subtitles"
    case viewWindow = "view_window"
    case mediaFile = "media_file"
    case tools, settings
}

/// A place in the player command menu: its first level or one of its pages.
enum CommandMenu: String, Codable, CaseIterable {
    case topLevel = "top_level"
    case video, playback, window
    case toolsAdvanced = "tools_advanced"
}

struct ShortcutModifiers: Codable, Equatable {
    var ctrl = false
    var alt = false
    var shift = false
    /// The Command key.
    var cmd = false
}

/// One key plus modifiers.
struct ShortcutChord: Codable, Equatable {
    /// The canonical key name (`space`, `comma`, `Left`, `o`).
    var key: String
    var modifiers: ShortcutModifiers
    /// The display text (`Shift+Cmd+O`).
    var label: String
}

/// One registry command, resolved against the state at the time of the query.
struct RegistryCommand: Codable, Equatable {
    /// What `Command.invokeCommand` takes.
    var id: String
    var group: CommandGroup
    /// `nil` for a keyboard-only command.
    var menu: CommandMenu?
    var label: String
    /// Whether the session or this shell can run it at all; hide it when not.
    var available: Bool
    var enabled: Bool
    var checked: Bool
    /// The primary chord bound to it on this platform.
    var shortcut: ShortcutChord?
}

struct CommandSurface: Codable, Equatable {
    let entries: [CommandSurfaceEntry]
    let preferredWidth: Int
    let maxHeight: Int
}

enum CommandSurfaceEntry: Codable, Equatable {
    case command(row: RegistryCommand)
    case page(page: CommandMenu, label: String)
    case group(label: String)
    case separator
}

/// One bindable action of the shortcut table.
struct ShortcutRow: Codable, Equatable {
    var action: String
    var label: String
    /// The registry id to invoke.
    var command: String
    var primary: ShortcutChord?
    var secondary: ShortcutChord?
}

enum ShortcutSlot: String, Codable, Equatable {
    case primary, secondary
}

enum ShortcutEdit: Codable, Equatable {
    case assign(action: String, slot: ShortcutSlot, chord: ShortcutChord)
    case clearSecondary(action: String)
    case reset(action: String)
    case resetAll
}

enum Status: String, Codable, CaseIterable {
    case idle, opening, playing, paused, ended
}

enum EndReason: String, Codable, CaseIterable {
    case eof, stopped, quit, error, redirect
}

enum ErrorKind: String, Codable, CaseIterable {
    case loadFailed = "load_failed"
    case commandFailed = "command_failed"
    case engine
    /// A playlist open's folders and playlist files held nothing playable; what
    /// was loaded goes on (Open/PlayerOpen.swift).
    case nothingPlayable = "nothing_playable"
}

struct Track: Codable, Equatable {
    var id: Int64
    var kind: TrackKind
    var selected: Bool
    var external: Bool
    var `default`: Bool
    var title: String?
    var lang: String?
    /// Only what is foreign in the film.
    var forced = false
    var hearingImpaired = false

    /// Of the tracks of one language the lowest goes first, as with `JellyfinSubtitleTrack`.
    var rank: Int { forced ? 2 : hearingImpaired ? 1 : 0 }

    /// A subtitle file of the server that the film is from. The core gives it such a title.
    var isFromServer: Bool { external && (title == "Jellyfin" || title?.hasPrefix("Jellyfin · ") == true) }
}

struct Chapter: Codable, Equatable {
    var index: Int64
    var time: Double
    var title: String?
}

struct AudioMetadata: Codable, Equatable {
    var title: String?
    var artist: String?
    var album: String?
}

struct VideoGeometry: Codable, Equatable {
    var width: Int32
    var height: Int32
    var displayAspect: Double
}

/// The full state the shell renders from.
struct SessionSnapshot: Codable, Equatable {
    var status = Status.idle
    var source: MediaSource?
    var timePos: Double?
    var duration: Double?
    var volume: Double?
    var mute = false
    var speed: Double?
    var subtitleDelay = 0.0
    var tracks: [Track] = []
    var chapters: [Chapter] = []
    var endReason: EndReason?
    var title: String?
    var video: VideoGeometry?
    var buffering = false
    var cacheAhead: Double?
    /// `timePos` is where the player is going. It has not arrived, so that is no place to keep.
    var seeking = false
    /// The first frame of this source has been shown, or its sound has begun. Before that the video
    /// layer can still hold the picture of the source before.
    var presented = false
    /// That picture is of this same source, which was opened again right behind itself, as Repeat does.
    var pictureKept = false

    /// Apply one change of a `snapshot_changed` event, as the Rust
    /// `SessionSnapshot::apply` does.
    mutating func apply(_ change: SnapshotChange) {
        switch change {
        case .status(let value): status = value
        case .source(let value): source = value
        case .timePos(let value): timePos = value
        case .duration(let value): duration = value
        case .volume(let value): volume = value
        case .mute(let value): mute = value
        case .speed(let value): speed = value
        case .subtitleDelay(let value): subtitleDelay = value
        case .tracks(let value): tracks = value
        case .chapters(let value): chapters = value
        case .endReason(let value): endReason = value
        case .title(let value): title = value
        case .video(let value): video = value
        case .buffering(let value): buffering = value
        case .cacheAhead(let value): cacheAhead = value
        case .seeking(let value): seeking = value
        case .presented(let value): presented = value
        case .pictureKept(let value): pictureKept = value
        }
    }
}

/// One changed snapshot field and its new value.
enum SnapshotChange: Codable, Equatable {
    case status(value: Status)
    case source(value: MediaSource?)
    case timePos(value: Double?)
    case duration(value: Double?)
    case volume(value: Double?)
    case mute(value: Bool)
    case speed(value: Double?)
    case subtitleDelay(value: Double)
    case tracks(value: [Track])
    case chapters(value: [Chapter])
    case endReason(value: EndReason?)
    case title(value: String?)
    case video(value: VideoGeometry?)
    case buffering(value: Bool)
    case cacheAhead(value: Double?)
    case seeking(value: Bool)
    case presented(value: Bool)
    case pictureKept(value: Bool)
}

/// One entry of a drained batch: at most one `snapshotChanged`, first; then at
/// most one `playlistChanged`; errors, history events and notices in the order
/// they happened; `shutdown` last.
enum Event: Codable, Equatable {
    case snapshotChanged(changes: [SnapshotChange])
    /// The playlist changed: its items, current item, play modes or scanning.
    case playlistChanged(playlist: PlaylistState)
    case error(kind: ErrorKind, message: String, requestId: UInt64?)
    case shutdown
    case history(event: HistoryEvent)
    /// A one-line message for the toast (Status/StatusRules.swift).
    case notice(text: String)
    /// The film played to its end and begins again in the same open stream.
    case filmRepeated
    /// This source played to its end. The snapshot can show the next one of the queue already.
    case filmEnded(source: MediaSource, duration: Double?)
    /// The connection broke in the middle of a film, which was last played at `place`.
    case filmCutShort(place: Double)
    /// Local sidecar lyrics state changed; query `lyrics` again.
    case lyricsChanged
    /// Karaoke state changed; query `karaoke` again.
    case karaokeChanged
    /// Replay-cache status, progress, or storage changed; query `replayCache` again.
    case replayCacheChanged
    case chapterFramesChanged
    case audioSettingsChanged
    /// A–B loop, source generation, or seek details changed; query `seek_details` again.
    case seekDetailsChanged
    /// A requested seek-preview thumbnail decoded for `sourceGeneration` and is ready to copy.
    case seekPreviewReady(key: String, sourceGeneration: UInt64)
    /// Asynchronous screenshot capture, completion, clipboard handoff, or settings update.
    case screenshot(event: ScreenshotEvent)
    /// Clip export job state or progress changed; query `clip_export` again.
    case clipExportChanged
    /// Subtitle defaults, secondary track, or style applicability changed; query `subtitle_settings` again.
    case subtitlesChanged
    /// The subtitles that YouTube offers, or the state of one, changed; query `captions` again.
    case captionsChanged
    case videoSettingsChanged
    /// Asynchronous Save Video progress, destination retry, completion, cancellation, or failure.
    case saveVideo(event: SaveVideoEvent)
    /// The session needs the player's YouTube web view, or hands back rotated sign-in cookies.
    case youtubeAccess(event: YoutubeAccessEvent)
    case urlOpenProgress(progress: UrlOpenProgress)
    case urlOpenPreviewChanged
}

extension Event {
    /// Whether `name` (an `events` entry's key, after the decoder's snake case
    /// conversion) is an event this shell knows.
    static func isKnown(_ name: String) -> Bool {
        CodingKeys(stringValue: name) != nil
    }
}

struct EventBatch: Codable, Equatable {
    var schemaVersion: Int
    var events: [Event]

    private enum CodingKeys: String, CodingKey {
        case schemaVersion, events
    }

    init(schemaVersion: Int, events: [Event]) {
        self.schemaVersion = schemaVersion
        self.events = events
    }

    /// Decodes the entries one by one and drops an event this shell does not know,
    /// keeping the rest of the batch (docs/session-abi.md, "Compatibility within a
    /// version"). A known event that does not decode still fails the batch.
    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        schemaVersion = try container.decode(Int.self, forKey: .schemaVersion)
        var entries = try container.nestedUnkeyedContainer(forKey: .events)
        var events: [Event] = []
        while !entries.isAtEnd {
            if let event = try entries.decode(EventEntry.self).event {
                events.append(event)
            }
        }
        self.events = events
    }
}

/// One entry of a batch's `events`: the event, or `nil` for one this shell does
/// not know.
private struct EventEntry: Decodable {
    let event: Event?

    init(from decoder: Decoder) throws {
        let names = try decoder.container(keyedBy: EntryName.self).allKeys
        guard names.contains(where: { Event.isKnown($0.stringValue) }) else {
            event = nil
            return
        }
        event = try Event(from: decoder)
    }

    private struct EntryName: CodingKey {
        let stringValue: String
        var intValue: Int? { nil }
        init(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { return nil }
    }
}

// MARK: - Watch history (rust/crates/okp-session/src/history/wire.rs)
//
// Resume, progress and per-file memory need no command: the session does them as
// media opens, plays and changes. These are the shell's ways in: the private
// session, removing an entry, and the two lists it renders.

enum HistoryRetention: String, Codable, CaseIterable, Equatable {
    case forever
    case days7 = "days_7"
    case days30 = "days_30"
    case days90 = "days_90"
    case days365 = "days_365"

    static let defaultOptions: [HistoryRetentionOption] = [
        HistoryRetentionOption(retention: .forever, days: 0, label: "Forever"),
        HistoryRetentionOption(retention: .days7, days: 7, label: "7 days"),
        HistoryRetentionOption(retention: .days30, days: 30, label: "30 days"),
        HistoryRetentionOption(retention: .days90, days: 90, label: "90 days"),
        HistoryRetentionOption(retention: .days365, days: 365, label: "365 days"),
    ]
}

struct HistoryRetentionOption: Codable, Equatable {
    var retention: HistoryRetention
    var days: Int64
    var label: String
}

enum HistoryAction: Codable, Equatable {
    /// While the private session is on, nothing new is recorded and nothing
    /// remembered is applied to an open.
    case setPrivate(enabled: Bool)
    case setContinueHidden(source: MediaSource, hidden: Bool)
    case setHistoryHidden(source: MediaSource, hidden: Bool)
    case setCategory(source: MediaSource, category: HistoryCategory?)
    case setRemoteHidden(id: String, updatedAtUnix: Int64, fromHistory: Bool, hidden: Bool)
    /// Forget one entry; the media itself is untouched.
    case remove(source: MediaSource)
    /// The missing media is now at `to`: its entry and saved position move there.
    case relocate(source: MediaSource, to: MediaSource)
    /// Remove those of the confirmed `sources` whose files are still gone; files on a
    /// drive that is not connected keep their entries.
    case removeMissing(sources: [MediaSource])
    /// Remove all persisted history rows without deleting user media.
    case clear
    /// Persist retention to settings and prune older history rows.
    case setRetention(retention: HistoryRetention)
    /// Commit a confirmed native Trash of a local file.
    case commitTrashed(source: MediaSource)
    /// Reopen an entry from History or the Continue watching shelf. Answers like
    /// `open`; only this reopen plays a URL from the replay cache, as on Linux.
    case open(source: MediaSource, resumeFrom: Double? = nil)
}

enum HistoryActionResult: Codable, Equatable {
    case done
    /// There was nothing to change.
    case unchanged
    /// The history file could not be written; nothing changed.
    case failed(message: String)
}

enum HistoryCategory: String, Codable, CaseIterable {
    case movie, series, youtube, clip, concert, other
}

/// Snapshot for ranking only. The signed-in library retains the playback route.
struct HistoryCandidate: Codable, Equatable {
    var id: String
    var title: String
    var category: HistoryCategory
    var position: Double
    var duration: Double
    var finished: Bool
    var updatedAtUnix: Int64
    var seriesId: String? = nil
    var device: String? = nil
    var nextEpisode: Bool = false
    var previewFrom: Double? = nil
    /// Same bytes, checked for the active profile and still valid at query time.
    var equivalentPaths: [String] = []
}

enum HistoryQuery: Codable, Equatable {
    case libraryMarks(paths: [String])
    case continueWatching(limit: UInt32, utcOffsetSeconds: Int32, remote: [HistoryCandidate] = [])
    /// `missing` keeps only the entries whose files were last found gone.
    case timeline(search: String, utcOffsetSeconds: Int32, limit: UInt32, category: HistoryCategory? = nil,
                  remote: [HistoryCandidate] = [], missing: Bool = false)
    /// How many files are gone, as last found; `changed` follows when a check in the
    /// background finds another number.
    case missing
    /// The newest entries for the welcome screen's Continue watching shelf.
    /// `utcOffsetSeconds` is the shell's current offset from UTC, for the labels.
    case welcomeShelf(limit: UInt32, utcOffsetSeconds: Int32)
    /// Every entry for the History page, newest first and grouped by day, keeping
    /// those whose title, folder or location contains `search` (empty keeps all).
    case page(search: String = "", utcOffsetSeconds: Int32)
    /// A growing prefix, including unavailable files, in the same stable order.
    case pageWindow(search: String, utcOffsetSeconds: Int32, limit: UInt32)
    /// Current privacy and retention state for Settings and History controls.
    case privacy
}

enum HistoryState: String, Codable, CaseIterable {
    case finished, progress, barely
}

struct LibraryMark: Codable, Equatable {
    var path: String
    var duration, progress: Double
    var state: HistoryState
    var stateLabel: String
    var resumeFrom, previewFrom: Double?
    var label: String { state == .finished ? "✓ Finished" : stateLabel }
}

enum HistoryBucket: String, Codable, CaseIterable {
    case today, yesterday
    case earlierThisWeek = "earlier_this_week"
    case earlier
}

/// One remembered source, ready to render.
struct HistoryEntry: Codable, Equatable {
    /// What to open to play it again.
    var source: MediaSource
    var title: String
    /// The folder breadcrumb, or the location itself when it has no folder.
    var location: String
    /// Seconds; 0 once finished.
    var position: Double
    /// Seconds; 0 when unknown.
    var duration: Double
    /// Watched fraction, 0 to 1.
    var progress: Double
    var state: HistoryState
    var stateLabel: String
    var whenLabel: String
    var updatedAtUnix: Int64
    /// Where opening it starts, or `nil` for the start.
    var resumeFrom: Double?
    /// Replies omit this flag when the source is available.
    var available: Bool? = nil
    /// `true` when the unavailable file may only be on a drive that is not connected,
    /// also while the disk has not answered yet.
    var offline: Bool? = nil
    /// `true` when a ready karaoke result is cached for the local file as it is now;
    /// omitted otherwise.
    var karaoke: Bool? = nil
    var category: HistoryCategory? = nil
    var previewFrom: Double? = nil
    var group: String? = nil
    var hiddenFromContinue: Bool? = nil
    var recent: Bool? = nil
    var remoteId: String? = nil
    var seriesId: String? = nil
    var nextEpisode: Bool? = nil
    var device: String? = nil
}

/// One day group of the History page.
struct HistorySection: Codable, Equatable {
    var bucket: HistoryBucket
    var header: String
    var entries: [HistoryEntry]
}

enum HistoryQueryResult: Codable, Equatable {
    case libraryMarks(privateSession: Bool, marks: [LibraryMark])
    case welcomeShelf(privateSession: Bool, entries: [HistoryEntry])
    /// `readFailed`: the history file could not be read at start, so only what was
    /// recorded since is listed; `unreadableCopy` is where that file was moved.
    case page(privateSession: Bool, readFailed: Bool, unreadableCopy: String?, summary: String, endCap: String,
              sections: [HistorySection])
    case missing(count: UInt64)
    case privacy(privateSession: Bool, retention: HistoryRetention, retentionOptions: [HistoryRetentionOption],
                 cleared: Bool, entryCount: UInt64)
}

enum HistoryEvent: Codable, Equatable {
    /// The media that just loaded started from its remembered position.
    case resumed(position: Double)
    /// What the history queries answer has changed; query again.
    case changed
    case privateSession(enabled: Bool)
    /// The history file could not be written; reported once until a save succeeds.
    case saveFailed(message: String)
}

// MARK: - Playlist (rust/crates/okp-session/src/playlist/mod.rs)

/// What happens when an item ends.
enum RepeatMode: String, Codable, CaseIterable {
    case off, one, all
}

/// Where queued sources go.
enum QueueMode: String, Codable, CaseIterable {
    case append
    case playNext = "play_next"
}

/// What the viewer has done to the Jellyfin library. The session decides which of its rows stay.
enum LibraryChange: String, Codable, CaseIterable {
    case policy
    case privateSession = "private_session"
    case signedOut = "signed_out"
}

/// A playlist command. Indexes count from 0 in the order of `PlaylistState.items`.
enum PlaylistAction: Codable, Equatable {
    case openTitle(source: MediaSource, resumeFrom: Double? = nil)
    /// Files, folders, M3U playlists or URLs, replacing the playlist.
    case open(sources: [MediaSource], subtitles: [String]? = nil)
    case openSaved(sources: [MediaSource], index: Int, youtubeTitles: [String?]? = nil)
    case next
    case previous
    case jump(index: Int)
    case queue(sources: [MediaSource], mode: QueueMode)
    /// Move the item at `index` to play right after the current one.
    case playNext(index: Int)
    /// Move the item at `from` to `to` (a position after its removal).
    case move(from: Int, to: Int)
    /// Never the last item, and the current one only while it waits for Play.
    case remove(index: Int)
    /// Remove every item except the current one.
    case clearQueue
    case libraryChanged(change: LibraryChange)
    case setRepeat(mode: RepeatMode)
    /// A `seed` makes the order reproducible.
    case setShuffle(enabled: Bool, seed: UInt64? = nil)
    /// Enable or disable automatic advancement at EOF.
    case setAutoAdvance(enabled: Bool)
    /// Save the current playlist in identity order as an M3U file.
    case savePlaylist(path: String)
}

/// One item of the playlist.
struct PlaylistEntry: Codable, Equatable {
    var source: MediaSource
    /// A short label: the file name, or the URL's last segment.
    var title: String
}

struct PlaylistState: Codable, Equatable {
    /// Guest rows stay private until an explicit public open replaces them.
    var guest: Bool? = nil
    var originalUrl: String? = nil
    var items: [PlaylistEntry] = []
    var currentIndex: Int?
    var nextIndex: Int?
    var previousIndex: Int?
    var `repeat` = RepeatMode.off
    var shuffle = false
    /// A folder or playlist file is being read.
    var scanning = false
    /// Nothing is open, and the current entry waits for Play, which starts it at this second: the YouTube
    /// video of the last launch, or whatever is in front of films that were added with Play Next.
    var waitingAt: Int?
    /// Play was pressed for that entry, which has no address yet. It plays by itself as soon as it can,
    /// for a minute from the press.
    var playAsked: Bool? = nil
}

/// The video that waits, as Home and Up Next show it.
struct WaitingVideo: Equatable {
    let title: String
    let place: Int
    let heading: String
    /// Play was pressed, and the server has not answered yet.
    var asked = false

    var clock: String { LocalEditionText.clock(Double(place)) ?? "0:00" }
}

extension PlaylistState {
    var waiting: WaitingVideo? {
        guard let waitingAt, let currentIndex, items.indices.contains(currentIndex) else { return nil }
        let entry = items[currentIndex]
        let title = entry.source.playbackTitle(entry.title)
        let unnamed: String
        let resume: String
        if entry.source.isYouTubeVideoPage {
            unnamed = "YouTube video"
            resume = "You stopped in a YouTube video"
        } else if entry.source.isJellyfinStream {
            unnamed = "Jellyfin title"
            resume = "Resume a Jellyfin title"
        } else {
            unnamed = "Video"
            resume = "Resume playback"
        }
        return WaitingVideo(title: title == "OK Player" || title.isEmpty ? unnamed : title,
                            place: waitingAt, heading: waitingAt > 0 ? resume : "Up next", asked: playAsked == true)
    }

    /// The title that opens by itself now, because Play was pressed for it when `before` was the queue.
    func opensAsAsked(before: PlaylistState, playing source: MediaSource?) -> String? {
        guard before.playAsked == true, playAsked != true, waitingAt == nil, let source,
              let currentIndex, items.indices.contains(currentIndex), items[currentIndex].source == source
        else { return nil }
        return before.waiting?.title
    }

    /// The entry that plays next: the one that waits, or else the one after what plays.
    var next: MediaSource? {
        guard let currentIndex else { return nil }
        let index = waitingAt == nil ? currentIndex + 1 : currentIndex
        return items.indices.contains(index) ? items[index].source : nil
    }

    /// Whether something waits that can be taken out, or played, as the others can.
    var canRemoveWaiting: Bool {
        guard waitingAt != nil, let currentIndex else { return false }
        return items.indices.contains(currentIndex)
    }
}
