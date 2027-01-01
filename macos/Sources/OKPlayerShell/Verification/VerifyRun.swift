import AppKit
import CryptoKit
import ScreenCaptureKit

struct VerificationOptions {
    let scenario: URL
    let fixture: URL
    let output: URL
    let profile: URL
    let appearance: String
    let negativeControl: Bool
    private(set) var hostedUnified = false
    let httpFixture: URL?
    let ytDlpExecutable: URL?
    let ffmpegExecutable: URL?
    let slowFfmpegExecutable: URL?
    let failFfmpegExecutable: URL?
    let phase: String?
    var scenarioID: String { scenario.deletingPathExtension().lastPathComponent }
    var control: String {
        guard negativeControl else { return "none" }
        return switch scenarioID {
        case "subtitle-lift": "subtitle_clearance_disabled"
        case "window-chrome": "title_misaligned"
        case "window-fullscreen": "video_fullscreen_disabled"
        case "window-fit": "initial_fit_disabled"
        case "window-float": "floating_level_disabled"
        case "osc-layout": "slot_collapse_disabled"
        case "osc-idle-and-pins": "panel_pin_disabled"
        case "osc-volume-speed": "volume_wheel_disabled"
        case "osc-volume-reset": "volume_unity_reset_disabled"
        case "osc-status": "copy_details_disabled"
        case "settings-shell-appearance": "appearance_persistence_disabled"
        case "settings-playback": "playback_persistence_disabled"
        case "settings-audio": "audio_normalization_command_ignored"
        case "settings-video": "video_rotation_disabled"
        case "settings-advanced": "mpv_config_live_apply_and_presentation_disabled"
        case "media-information": "media_information_source_refresh_disabled"
        case "settings-shortcuts": "shortcut_menu_refresh_disabled"
        case "settings-subtitles": "subtitle_style_apply_disabled"
        case "subtitle-extended": "subtitle_secondary_guard_and_clearance_disabled"
        case "updates-status": "bad_manifest_signature"
        case "settings-updates-route": "updates_search_route_disabled"
        case "audio-switcher", "subtitle-switcher": "track_pin_disabled"
        case "welcome-first-run": "welcome_focus_disabled"
        case "welcome-return": "inactive_video_visible"
        case "open-files-folders": "folder_picker_files_enabled"
        case "open-drag-drop": "welcome_drop_highlight_disabled"
        case "open-direct-url": "open_url_invalid_replaces_playback"
        case "open-youtube": "youtube_missing_tooling_unhandled"
        case "welcome-resume-shelf": "history_poster_disabled"
        case "history-page": "history_pagination_disabled"
        case "welcome-private-and-drop": "private_session_toggle_disabled"
        case "history-privacy-retention": "history_retention_persistence_disabled"
        case "history-remove-trash-clear": "history_trash_failure_removes_row"
        case "context-idle-and-playback": "context_clamp_disabled"
        case "command-keyboard": "text_priority_disabled"
        case "command-companion-space": "companion_space_disabled"
        case "about-identity": "about_copy_disabled"
        case "about-geometry": "about_owner_cleanup_disabled"
        case "about-first-activation": "settings_screen_anchor_disabled"
        case "window-drag": "window_drag_disabled"
        case "queue-show": "queue_pin_disabled"
        case "queue-edit": "queue_move_disabled"
        case "queue-single": "queue_add_disabled"
        case "queue-clear": "queue_clear_disabled"
        case "queue-modes-m3u": "auto_advance_toggle_disabled"
        case "chapters-panel": "chapter_arrows_disabled"
        case "chapters-interval-markers": "interval_markers_disabled"
        case "chapter-thumbnails": "seek_preview_stale_guard_disabled"
        case "bookmarks": "bookmark_private_guard_disabled"
        case "osc-seek-and-ab": "ab_loop_disabled"
        case "compact-mini": "compact_snap_disabled"
        case "compact-mini-floor": "compact_clearance_disabled"
        case "compact-music": "music_auto_entry_disabled"
        case "lyrics-sidecar": "lyrics_active_highlight_disabled"
        case "lyrics-lookup": "lyrics_lookup_cancel_disabled"
        case "karaoke-stems": "karaoke_cancel_disabled"
        case "karaoke-vocal-blend": "karaoke_blend_disabled"
        case "karaoke-service-settings": "karaoke_service_test_disabled"
        case "remote-control-settings": "remote_control_switch_disabled"
        case "karaoke-live-progress": "karaoke_live_ws_refused"
        case "karaoke-history": "karaoke_history_badge_hidden"
        case "ok-player-links": "ok_player_link_validation_disabled"
        case "system-media-controls": "system_media_controls_disabled"
        case "system-repeat-shuffle": "remote_playlist_modes_disabled"
        case "integration-browser-and-companion": "integration_status_misreported"
        case "settings-integration": "replay_cache_limit_persistence_disabled"
        case "integration-replay-cache": "replay_cache_cleared_before_reopen"
        case "capture-clean-and-subtitled": "screenshot_subtitles_omitted"
        case "capture-export-clip": "clip_export_stream_blocked"
        case "save-online-video": "save_video_prepared_exposed_as_completed"
        default: "unsupported_control"
        }
    }
    var controlDisablesClearance: Bool { control == "subtitle_clearance_disabled" }

    init?(arguments: [String]) {
        func value(_ option: String) -> String? {
            arguments.first { $0.hasPrefix(option + "=") }.map { String($0.dropFirst(option.count + 1)) }
        }
        guard let scenario = value("--verify-scenario"), let fixture = value("--verify-fixture"),
              let output = value("--verify-output"), let profile = value("--verify-profile"),
              let appearance = value("--verify-appearance") else { return nil }
        self.scenario = URL(fileURLWithPath: scenario)
        self.fixture = URL(fileURLWithPath: fixture)
        self.output = URL(fileURLWithPath: output, isDirectory: true)
        self.profile = URL(fileURLWithPath: profile, isDirectory: true)
        self.appearance = appearance
        httpFixture = value("--verify-http-fixture").flatMap { URL(string: $0) }
        ytDlpExecutable = value("--verify-yt-dlp").map { URL(fileURLWithPath: $0) }
        ffmpegExecutable = value("--verify-ffmpeg").map { URL(fileURLWithPath: $0) }
        slowFfmpegExecutable = value("--verify-slow-ffmpeg").map { URL(fileURLWithPath: $0) }
        failFfmpegExecutable = value("--verify-fail-ffmpeg").map { URL(fileURLWithPath: $0) }
        phase = value("--verify-phase")
        negativeControl = arguments.contains("--verify-negative-control")
        if let source = value("--verify-zip-source") {
            guard arguments.count == 7, validateUnifiedZIP(source: source) else { return nil }
            hostedUnified = true
        }
    }

    func config(shellCommands: [String]) -> SessionConfig {
        var config = SessionConfig.forApp(shellCommands: shellCommands)
        config.dataDir = profile.appendingPathComponent("data").path
        config.configDir = profile.appendingPathComponent("config").path
        config.cacheDir = profile.appendingPathComponent("cache").path
        if hostedUnified || ["local-media-tools", "jellyfin-history", "unified-copies", "unified-series", "unified-libraries", "unified-folders", "unified-queue", "unified-finder", "unified-jellyfin-tools", "unified-shelf"].contains(scenarioID) {
            config.mpvOptions.append(MpvOption(name: "ao", value: "null"))
        }
        if scenarioID == "osc-status" {
            config.mpvOptions += [
                MpvOption(name: "network-timeout", value: "12"),
                MpvOption(name: "cache", value: "yes"),
                MpvOption(name: "cache-pause-wait", value: "1"),
            ]
        }
        if let spec = try? readScenario(), let languages = spec.preferredSubtitleLanguages {
            config.mpvOptions.append(MpvOption(name: "slang", value: languages))
        }
        return config
    }

    func readScenario() throws -> VerificationScenario {
        try SessionJSON.makeDecoder().decode(VerificationScenario.self, from: Data(contentsOf: scenario))
    }

    func write(_ result: [String: Any]) throws {
        let bytes = try JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted, .sortedKeys])
        try bytes.write(to: output.appendingPathComponent("app-result.json"), options: .atomic)
    }

    func finish(status: String, error: String) -> Never {
        try? write(["status": status, "error": error])
        fputs("Verification: \(error)\n", stderr)
        exit(2)
    }
}

struct VerificationScenario: Decodable {
    struct Step: Decodable {
        let action: Action
        let seconds: Double?
        let name: String?
        let expect: Expectation?
        let subtitleLabels: [String]?
        let selectedSubtitle: String?
        let width: Double?
        let phase: String?
    }
    enum Action: String, Decodable {
        case open, pause, seek, capture
        case reviewLocalMedia = "review_local_media"
        case playTo = "play_to", playUntilHidden = "play_until_hidden", pointerReveal = "pointer_reveal"
        case enterFullscreen = "enter_fullscreen", leaveFullscreen = "leave_fullscreen"
        case checkSubtitleMenu = "check_subtitle_menu"
        case sizeWindow = "size_window", closeMedia = "close_media", doubleClick = "double_click"
        case smallWorkArea = "small_work_area", openPortrait = "open_portrait", resizeEdges = "resize_edges"
        case pin, unpin, overlapWindow = "overlap_window"
        case sizeOSC = "size_osc", checkMore = "check_more", checkSeek = "check_seek"
        case checkIdle = "check_idle", checkPins = "check_pins"
        case showVolume = "show_volume", checkWheel = "check_wheel", checkSpeedMute = "check_speed_mute"
        case setUnity = "set_unity", checkUnityReset = "check_unity_reset"
        case openStall = "open_stall", releaseStall = "release_stall", openFailure = "open_failure"
        case openBuffer = "open_buffer", releaseBuffer = "release_buffer"
        case checkFailureActions = "check_failure_actions", checkStale = "check_stale"
        case videoSettingsPicture = "video_settings_picture", videoSettingsGeometry = "video_settings_geometry"
        case videoSettingsFileScope = "video_settings_file_scope"
        case advancedEdit = "advanced_edit", advancedReject = "advanced_reject"
        case advancedReset = "advanced_reset", advancedDefaults = "advanced_defaults"
        case shortcutsEdit = "shortcuts_edit", shortcutsRoute = "shortcuts_route", shortcutsReset = "shortcuts_reset"
        case settingsShortcut = "settings_shortcut", settingsContext = "settings_context"
        case settingsLegacy = "settings_legacy", settingsSearch = "settings_search", settingsResize = "settings_resize"
        case settingsSystem = "settings_system", settingsLight = "settings_light", settingsAuto = "settings_auto"
        case settingsPlayerInput = "settings_player_input"
        case checkUpdate = "check_update"
        case updatesRoute = "updates_route", updatesStartCheck = "updates_start_check"
        case updatesFinishCheck = "updates_finish_check", updatesOffer = "updates_offer"
        case updatesSkip = "updates_skip", updatesOffline = "updates_offline", updatesAbout = "updates_about"
        case checkAudioSwitcher = "check_audio_switcher", checkSubtitleSwitcher = "check_subtitle_switcher"
        case checkTrackPin = "check_track_pin"
        case tabWelcome = "tab_welcome", cancelWelcomeOpen = "cancel_welcome_open"
        case pickerFiles = "picker_files", pickerFolder = "picker_folder", pickerPlaylist = "picker_playlist"
        case finderOpen = "finder_open", cancelPlaybackOpen = "cancel_playback_open"
        case badDrop = "bad_drop", dragEnter = "drag_enter", dragExit = "drag_exit"
        case dropMixed = "drop_mixed", dropSubtitle = "drop_subtitle"
        case waitForChromeHide = "wait_for_chrome_hide", advancePlaylist = "advance_playlist"
        case waitForEOF = "wait_for_eof", closeMediaShortcut = "close_media_shortcut"
        case openAnother = "open_another"
        case historyPlay = "history_play", historyArrow = "history_arrow"
        case historySearch = "history_search", historyClear = "history_clear", historyBack = "history_back"
        case historyResume = "history_resume", historyMore = "history_more", historyCompact = "history_compact"
        case welcomePrivatePrepare = "welcome_private_prepare"
        case welcomePrivateDragEnter = "welcome_private_drag_enter"
        case welcomePrivateDropPlay = "welcome_private_drop_play"
        case historyPrivacySession = "history_privacy_session"
        case historyPrivacyRecordAndRetain = "history_privacy_record_and_retain"
        case historyPrivacyArmRelaunch = "history_privacy_arm_relaunch"
        case historyPrivacyRelaunch = "history_privacy_relaunch"
        case historyRemoveAndTrashSheet = "history_remove_and_trash_sheet"
        case historyTrashCancelConfirmFail = "history_trash_cancel_confirm_fail"
        case historyClearSheet = "history_clear_sheet"
        case historyClearCancelAndConfirm = "history_clear_cancel_and_confirm"
        case checkContextIdle = "check_context_idle", checkContextSearch = "check_context_search"
        case checkContextEmpty = "check_context_empty"
        case checkContextPages = "check_context_pages", checkContextCorners = "check_context_corners"
        case checkPlaybackKeys = "check_playback_keys", checkQueueKeys = "check_queue_keys"
        case feedbackOpen = "feedback_open", feedbackSend = "feedback_send"
        case checkEscapePriority = "check_escape_priority", checkTextPriority = "check_text_priority"
        case checkCompanionSpace = "check_companion_space"
        case aboutPlayback = "about_playback", aboutMenu = "about_menu", aboutRail = "about_rail", aboutCopy = "about_copy"
        case aboutResize = "about_resize", aboutFooter = "about_footer", aboutClose = "about_close"
        case aboutFirstSettings = "about_first_settings", aboutFirstMenu = "about_first_menu"
        case dragBackground = "drag_background", dragVideo = "drag_video", dragScrubber = "drag_scrubber"
        case openQueue = "open_queue", openQueueURL = "open_queue_url", showQueue = "show_queue"
        case checkQueueJump = "check_queue_jump", previewQueueMove = "preview_queue_move"
        case checkQueueEdit = "check_queue_edit", openQueueMenu = "open_queue_menu"
        case checkQueueClear = "check_queue_clear"
        case checkQueueActions = "check_queue_actions", checkQueueAdd = "check_queue_add"
        case openQueueModes = "open_queue_modes", checkQueueRepeatOne = "check_queue_repeat_one"
        case checkQueueShuffleAll = "check_queue_shuffle_all", checkQueueShuffleEofAndM3u = "check_queue_shuffle_eof_and_m3u"
        case chaptersOpenPopulated = "chapters_open_populated", chaptersJumpAndArrows = "chapters_jump_and_arrows"
        case chaptersIntervalMarkers = "chapters_interval_markers"
        case chaptersFolderPageKeys = "chapters_folder_page_keys"
        case bookmarksAddRenameAndJump = "bookmarks_add_rename_and_jump"
        case bookmarksReopenPrivateDeleteAndUnwritable = "bookmarks_reopen_private_delete_and_unwritable"
        case seekThumbOpenAndHoverRapid = "seek_thumb_open_and_hover_rapid"
        case seekThumbSwitchToStream = "seek_thumb_switch_to_stream"
        case seekAbReadoutScrubAndStep = "seek_ab_readout_scrub_and_step"
        case seekAbSetLoopAndCapture = "seek_ab_set_loop_and_capture"
        case seekAbVerifyLoopClearAndLive = "seek_ab_verify_loop_clear_and_live"
        case playbackOpenPage = "playback_open_page", playbackCheckInitialResume = "playback_check_initial_resume"
        case playbackEditControls = "playback_edit_controls", playbackVerifyRelaunch = "playback_verify_relaunch"
        case enterMini = "enter_mini", dragMini = "drag_mini", resizeMini = "resize_mini"
        case restoreMini = "restore_mini", wheelMini = "wheel_mini", seekMini = "seek_mini"
        case idleMini = "idle_mini", accessibleMini = "accessible_mini"
        case musicPause = "music_pause", musicIdle = "music_idle", musicSeek = "music_seek"
        case musicQueue = "music_queue", musicNext = "music_next", musicRoundTrip = "music_round_trip"
        case openMusicVideo = "open_music_video", musicVideoRoundTrip = "music_video_round_trip"
        case lyricsAdvance = "lyrics_advance", lyricsSeekBack = "lyrics_seek_back"
        case lyricsClickRow = "lyrics_click_row", lyricsSwitchPlain = "lyrics_switch_plain"
        case lyricsSwitchMalformed = "lyrics_switch_malformed", lyricsSwitchMissing = "lyrics_switch_missing"
        case lyricsLookupLoading = "lyrics_lookup_loading", lyricsLookupCancelSwitch = "lyrics_lookup_cancel_switch"
        case lyricsLookupSynced = "lyrics_lookup_synced", lyricsLookupFuzzyPlain = "lyrics_lookup_fuzzy_plain"
        case lyricsLookupInstrumental = "lyrics_lookup_instrumental", lyricsLookupUnavailable = "lyrics_lookup_unavailable"
        case lyricsLookupTimeout = "lyrics_lookup_timeout", lyricsLookupCacheSidecar = "lyrics_lookup_cache_sidecar"
        case karaokeUnreachable = "karaoke_unreachable", karaokeStartProgress = "karaoke_start_progress"
        case karaokeCancel = "karaoke_cancel", karaokeReady = "karaoke_ready"
        case karaokeToggleOriginal = "karaoke_toggle_original", karaokeFailed = "karaoke_failed"
        case karaokeCachedReopen = "karaoke_cached_reopen"
        case karaokeBlendReady = "karaoke_blend_ready", karaokeBlendLevels = "karaoke_blend_levels"
        case karaokeBlendOriginal = "karaoke_blend_original", karaokeBlendNoVocals = "karaoke_blend_no_vocals"
        case karaokeServiceOpen = "karaoke_service_open", karaokeServiceBlank = "karaoke_service_blank"
        case karaokeServiceBadUrl = "karaoke_service_bad_url", karaokeServiceUnreachable = "karaoke_service_unreachable"
        case karaokeServiceUnauthorized = "karaoke_service_unauthorized"
        case karaokeServiceConnected = "karaoke_service_connected"
        case karaokeServiceRemoveToken = "karaoke_service_remove_token"
        case remoteControlOpen = "remote_control_open", remoteControlEnable = "remote_control_enable"
        case remoteControlPair = "remote_control_pair", remoteControlRemove = "remote_control_remove"
        case karaokeLiveProgress = "karaoke_live_progress", karaokeLiveCancel = "karaoke_live_cancel"
        case karaokeLiveReady = "karaoke_live_ready", karaokeLiveDrop = "karaoke_live_drop"
        case karaokeHistoryReady = "karaoke_history_ready", karaokeHistoryBadge = "karaoke_history_badge"
        case karaokeHistoryOpen = "karaoke_history_open", karaokeHistoryStale = "karaoke_history_stale"
        case karaokeHistoryCacheMiss = "karaoke_history_cache_miss"
        case openUrlOpenSheet = "open_url_open_sheet", openUrlSubmitDirect = "open_url_submit_direct"
        case openUrlInvalidPreserves = "open_url_invalid_preserves", openUrlPasteAndDrop = "open_url_paste_and_drop"
        case openUrlError = "open_url_error", openUrlRetryRecover = "open_url_retry_recover"
        case youtubeMissingTooling = "youtube_missing_tooling", youtubeResolveAndPlay = "youtube_resolve_and_play"
        case youtubeDashAndLive = "youtube_dash_and_live", youtubePrivateAndStale = "youtube_private_and_stale"
        case youtubeOutdatedError = "youtube_outdated_error"
        case integrationLinkOpen = "integration_link_open"
        case integrationLinkQueue = "integration_link_queue"
        case integrationLinkReject = "integration_link_reject"
        case integrationLinkDisable = "integration_link_disable"
        case integrationMediaPlaying = "integration_media_playing"
        case integrationMediaRemoteControl = "integration_media_remote_control"
        case integrationMediaModes = "integration_media_modes"
        case integrationCompanionLaunch = "integration_companion_launch"
        case integrationBrowserBridge = "integration_browser_bridge"
        case integrationSettingsPage = "integration_settings_page"
        case integrationToggleSchemeUi = "integration_toggle_scheme_ui"
        case settingsIntegrationPrepare = "settings_integration_prepare"
        case settingsIntegrationInspectAndToggle = "settings_integration_inspect_and_toggle"
        case replayCacheCaptureAndHit = "replay_cache_capture_and_hit"
        case replayCacheEvictMissPrivacyClear = "replay_cache_evict_miss_privacy_clear"
        case screenshotCleanAndSubtitled = "screenshot_clean_and_subtitled"
        case screenshotClipboardCopy = "screenshot_clipboard_copy"
        case screenshotSettingsAndErrors = "screenshot_settings_and_errors"
        case clipExportOpenEligible = "clip_export_open_eligible"
        case clipExportRunAndVerify = "clip_export_run_and_verify"
        case clipExportCancelAndFail = "clip_export_cancel_and_fail"
        case clipExportOnlineStream = "clip_export_online_stream"
        case subtitleExtendedNoSubs = "subtitle_extended_no_subs"
        case subtitleExtendedDualAndNav = "subtitle_extended_dual_and_nav"
        case subtitleExtendedSearchAndUnsupported = "subtitle_extended_search_and_unsupported"
        case subtitleSettingsOpenAndLiveStyle = "subtitle_settings_open_and_live_style"
        case subtitleSettingsAutoloadAndScope = "subtitle_settings_autoload_and_scope"
        case subtitleSettingsVerifyRelaunch = "subtitle_settings_verify_relaunch"
        case saveVideoPrepareAndProgress = "save_video_prepare_and_progress"
        case saveVideoCancelFailAndComplete = "save_video_cancel_fail_and_complete"
        case saveVideoPrivateAndLocal = "save_video_private_and_local"
        case audioSettingsEdit = "audio_settings_edit", audioSettingsReopen = "audio_settings_reopen"
        case mediaInformationOpen = "media_information_open", mediaInformationTab = "media_information_tab"
        case mediaInformationResize = "media_information_resize", mediaInformationCopy = "media_information_copy"
        case mediaInformationSwitch = "media_information_switch"
    }
    enum Expectation: String, Decodable {
        case noCue = "no_cue", clearance, baseMargin = "base_margin"
        case chromeHidden = "chrome_hidden"
        case welcome, playing, fullscreen, restored, landscape, portrait, idle, floating, normal, repinned
        case oscRow = "osc_row", oscHidden = "osc_hidden", oscPinned = "osc_pinned"
        case volume, speed, loading, buffering, failure, recovered
        case settingsLight = "settings_light", settingsAuto = "settings_auto", settingsPlayback = "settings_playback"
        case settingsAudio = "settings_audio"
        case updatesChecking = "updates_checking", updatesCurrent = "updates_current"
        case updatesAvailable = "updates_available", updatesOffline = "updates_offline"
        case mediaInformationStreams = "media_information_streams"
        case mediaInformationStats = "media_information_stats"
        case trackPanel = "track_panel", queuePanel = "queue_panel", chaptersPanel = "chapters_panel"
        case seekDetails = "seek_details"
        case openEvidence = "open_evidence"
        case openUrlEvidence = "open_url_evidence"
        case historyEvidence = "history_evidence"
        case contextWelcome = "context_welcome", contextVideo = "context_video"
        case contextEmpty = "context_empty", keyboardPlayback = "keyboard_playback"
        case contextResults = "context_results"
        case aboutIdentity = "about_identity", aboutFooter = "about_footer"
        case miniHover = "mini_hover", miniFloor = "mini_floor", miniHidden = "mini_hidden"
        case miniAccessible = "mini_accessible"
        case feedbackAttached = "feedback_attached"
        case musicArtwork = "music_artwork", musicHidden = "music_hidden", musicQueue = "music_queue"
        case musicPlaceholder = "music_placeholder", musicVideo = "music_video"
        case lyricsSynced = "lyrics_synced", lyricsPlain = "lyrics_plain", lyricsMissing = "lyrics_missing"
        case lyricsLoading = "lyrics_loading", lyricsInstrumental = "lyrics_instrumental"
        case lyricsNotFound = "lyrics_not_found"
        case karaokeProgress = "karaoke_progress", karaokeReady = "karaoke_ready", karaokeFailed = "karaoke_failed"
        case karaokeService = "karaoke_service"
        case remoteControl = "remote_control"
        case karaokeBlend = "karaoke_blend"
        case karaokeHistory = "karaoke_history"
        case integrationEvidence = "integration_evidence"
        case integrationSettings = "integration_settings"
        case screenshotEvidence = "screenshot_evidence"
        case screenshotSettings = "screenshot_settings"
        case clipExport = "clip_export"
        case subtitleExtended = "subtitle_extended"
        case subtitleTitleClear = "subtitle_title_clear"
        case subtitleTitleHidden = "subtitle_title_hidden"
        case subtitleSearch = "subtitle_search"
        case videoSettings = "video_settings"
        case settingsAdvanced = "settings_advanced"
        case settingsShortcuts = "settings_shortcuts"
        case videoRotatedFrame = "video_rotated_frame", videoFittedFrame = "video_fitted_frame"
        case settingsSubtitles = "settings_subtitles"
        case subtitleStyledFrame = "subtitle_styled_frame"
        case saveVideoProgress = "save_video_progress"
        case saveVideoCompleted = "save_video_completed"
    }
    let schemaVersion: Int
    let id: String
    let preferredSubtitleLanguages: String?
    let steps: [Step]
}

struct VerifyError: LocalizedError {
    let message: String
    let blocked: Bool
    init(_ message: String, blocked: Bool = false) {
        self.message = message
        self.blocked = blocked
    }
    var errorDescription: String? { message }
}

@MainActor
final class VerifyRun {
    unowned let app: PlayerApp
    let options: VerificationOptions
    var observations: [[String: Any]] = []
    private var hostedCaptures: [String: [String: Any]] = [:]
    var trackChecks: [String: Any] = [:]
    var copiedAboutDiagnostics: String?
    var failures: [String] = []
    /// The scenario's own phone, from its pairing to its removal.
    var remotePhone: LoopbackPhone?
    /// `karaoke-vocal-blend`: whether this engine built the mix graph (false = honest fallback).
    var blendEngineMixes = true
    var welcomeReturnFrame: CGImage?
    var initialFrame: CGRect?
    var preFullscreenFrame: CGRect?
    var preFullscreenTime: Double?
    var fullscreenEntries = 0
    var testWindow: NSWindow?
    var miniOriginal: (frame: CGRect, level: NSWindow.Level, id: Int, media: MediaSource?, client: SessionClient)?
    var miniChecks: [[String: Any]] = []
    /// Measurements of checks that capture no PNG (#1011, #1012); kept out of
    /// `checkpoints`, which mirror the scenario's capture steps.
    var interactionChecks: [[String: Any]] = []
    var lyricsDeepScrollOffset: CGFloat = 0
    var videoRotationVerified = false
    private var visibleCueBottom: CGFloat?
    private var hiddenCueBottom: CGFloat?
    private var compositorStatus = "not_probed"
    private var subtitleMenu: [String: [String]]?
    var initialShelfBounds: [String: HistoryControl]?

    init(app: PlayerApp, options: VerificationOptions) {
        self.app = app
        self.options = options
    }

    var snapshot: SessionSnapshot { app.client?.store.snapshot ?? SessionSnapshot() }
    var swaps: Int { app.video?.videoLayer.counts.swaps ?? 0 }

    func run() async {
        var result: [String: Any] = [
            "appearance": options.appearance, "pid": getpid(),
            "control": options.control,
        ]
        result["phase"] = options.phase
        if options.hostedUnified { result["verified_zip_scenario"] = options.scenarioID }
        var code: Int32 = 0
        do {
            let scenario = try options.readScenario()
            guard scenario.schemaVersion == 1, scenario.id == options.scenarioID else {
                throw VerifyError("Unsupported scenario or schema")
            }
            try await wait("mapped AppKit window registered with WindowServer", blocked: true) {
                guard let window = self.app.window, window.isVisible, window.windowNumber > 0, window.screen != nil,
                      let rows = CGWindowListCopyWindowInfo(.optionIncludingWindow,
                                                            CGWindowID(window.windowNumber)) as? [[String: Any]] else { return false }
                return rows.contains { ($0[kCGWindowOwnerPID as String] as? Int32) == getpid() }
            }
            guard let window = app.window else { throw VerifyError("The mapped player window disappeared", blocked: true) }
            let appearance: NSAppearance.Name = options.appearance == "dark" ? .darkAqua : .aqua
            if scenario.id == "settings-shell-appearance" || scenario.id == "settings-playback"
                || scenario.id == "settings-subtitles" || scenario.id == "settings-audio"
                || scenario.id == "settings-video" || scenario.id == "settings-advanced"
                || scenario.id == "media-information" || scenario.id == "settings-shortcuts"
                || scenario.id == "updates-status" || scenario.id == "settings-updates-route" || scenario.id.hasPrefix("about-")
                || scenario.id == "welcome-private-and-drop"
                || scenario.id == "history-privacy-retention" || scenario.id == "history-remove-trash-clear"
                || scenario.id == "integration-browser-and-companion"
                || scenario.id == "settings-integration" || scenario.id == "integration-replay-cache"
                || scenario.id == "capture-clean-and-subtitled"
                || scenario.id == "save-online-video" {
                app.settings.autoAppearance = NSAppearance(named: appearance)
            } else {
                window.appearance = NSAppearance(named: appearance)
                guard window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == appearance else {
                    throw VerifyError("Requested appearance is unavailable", blocked: true)
                }
            }
            result["window_id"] = window.windowNumber
            result["source_sha"] = Bundle.main.object(forInfoDictionaryKey: "OKPSourceSHA")
            result["revision"] = Bundle.main.object(forInfoDictionaryKey: "OKPSourceRevision")
            result["window_backing_scale"] = window.backingScaleFactor
            compositorStatus = CGPreflightScreenCaptureAccess() ? "available" : "permission_unavailable"
            let steps = scenario.steps.filter { $0.phase == options.phase }
            guard !steps.isEmpty else { throw VerifyError("Unknown verification phase") }
            for step in steps {
                if scenario.id.hasPrefix("window-") { try await performWindowStep(step) }
                else if scenario.id == "osc-seek-and-ab" || scenario.id == "chapter-thumbnails" {
                    try await performSeekDetailsStep(step)
                }
                else if scenario.id.hasPrefix("osc-") { try await performTransportStep(step) }
                else if scenario.id == "settings-shell-appearance" { try await performSettingsStep(step) }
                else if scenario.id == "settings-video" { try await performVideoSettingsStep(step) }
                else if scenario.id == "settings-advanced" { try await performAdvancedSettingsStep(step) }
                else if scenario.id == "settings-shortcuts" { try await performShortcutsStep(step) }
                else if scenario.id == "settings-playback" { try await performPlaybackSettingsStep(step) }
                else if scenario.id == "subtitle-extended" || scenario.id == "settings-subtitles" {
                    try await performSubtitlesStep(step)
                }
                else if scenario.id == "settings-audio" { try await performAudioSettingsStep(step) }
                else if scenario.id == "media-information" { try await performMediaInformationStep(step) }
                else if scenario.id == "updates-status" { try await performUpdateStep(step) }
                else if scenario.id == "settings-updates-route" { try await performUpdatesRouteStep(step) }
                else if scenario.id.hasPrefix("about-") { try await performAboutStep(step) }
                else if scenario.id == "queue-modes-m3u" { try await performQueueModesStep(step) }
                else if scenario.id == "chapters-panel" || scenario.id == "bookmarks"
                    || scenario.id == "chapters-interval-markers" { try await performChaptersStep(step) }
                else if scenario.id.hasPrefix("queue-") { try await performQueueStep(step) }
                else if scenario.id.hasSuffix("-switcher") { try await performTrackStep(step) }
                else if scenario.id == "welcome-return" { try await performWelcomeReturnStep(step) }
                else if scenario.id == "unified-jellyfin-tools" { try await verifyUnifiedJellyfinTools(window) }
                else if scenario.id == "unified-shelf" { try await verifyUnifiedShelf(window) }
                else if scenario.id == "unified-finder" { try await verifyUnifiedFinder(window) }
                else if scenario.id == "unified-queue" { try await verifyUnifiedQueue(window) }
                else if scenario.id == "unified-series" { try await verifyUnifiedSeries(window) }
                else if scenario.id == "unified-libraries" { try await verifyUnifiedLibraries(window) }
                else if scenario.id == "unified-copies" { try await verifyUnifiedCopies(window) }
                else if scenario.id == "unified-folders" { try await verifyUnifiedFolders(window) }
                else if scenario.id == "jellyfin-history" { try await verifyJellyfinHistory(window) }
                else if scenario.id == "unified-history" { try await verifyUnifiedHistory(window) }
                else if options.isHistoryScenario { try await performHistoryStep(step) }
                else if scenario.id == "open-direct-url" || scenario.id == "open-youtube" {
                    try await performOpenUrlStep(step)
                }
                else if scenario.id.hasPrefix("open-") || scenario.id == "welcome-first-run" {
                    try await performOpenStep(step)
                }
                else if scenario.id == "context-idle-and-playback" || scenario.id == "command-keyboard"
                    || scenario.id == "command-companion-space" {
                    try await performCommandStep(step)
                }
                else if scenario.id == "compact-music" { try await performMusicStep(step) }
                else if scenario.id == "lyrics-sidecar" { try await performLyricsStep(step) }
                else if scenario.id == "lyrics-lookup" { try await performLyricsLookupStep(step) }
                else if scenario.id == "karaoke-stems" { try await performKaraokeStep(step) }
                else if scenario.id == "karaoke-vocal-blend" { try await performKaraokeBlendStep(step) }
                else if scenario.id == "karaoke-service-settings" { try await performKaraokeServiceStep(step) }
                else if scenario.id == "remote-control-settings" { try await performRemoteControlStep(step) }
                else if scenario.id == "karaoke-live-progress" { try await performKaraokeLiveStep(step) }
                else if scenario.id == "karaoke-history" { try await performKaraokeHistoryStep(step) }
                else if scenario.id.hasPrefix("compact-mini") { try await performMiniStep(step) }
                else if scenario.id == "feedback-dialog" { try await performFeedbackStep(step) }
                else if scenario.id == "ok-player-links" || scenario.id == "system-media-controls"
                    || scenario.id == "system-repeat-shuffle"
                    || scenario.id == "integration-browser-and-companion" {
                    try await performIntegrationStep(step)
                }
                else if scenario.id == "settings-integration" || scenario.id == "integration-replay-cache" {
                    try await performReplayCacheStep(step)
                }
                else if scenario.id == "capture-clean-and-subtitled" {
                    try await performScreenshotStep(step)
                }
                else if scenario.id == "capture-export-clip" {
                    try await performClipExportStep(step)
                }
                else if scenario.id == "save-online-video" {
                    try await performSaveVideoStep(step)
                }
                else { try await perform(step) }
            }
            result["status"] = failures.isEmpty ? "passed" : "failed"
            code = failures.isEmpty ? 0 : 1
        } catch {
            result["error"] = error.localizedDescription
            result["status"] = (error as? VerifyError)?.blocked == true ? "blocked_environment" : "error"
            code = 2
        }
        result["checkpoints"] = observations.map { observation in
            guard let name = observation["name"] as? String, let capture = hostedCaptures[name] else {
                return observation
            }
            return observation.merging(capture) { _, measured in measured }
        }
        result["assertion_failures"] = failures
        result["compositor"] = compositorStatus
        result["subtitle_menu"] = subtitleMenu
        result["track_checks"] = trackChecks.isEmpty ? nil : trackChecks
        result["mini_checks"] = miniChecks.isEmpty ? nil : miniChecks
        result["interaction_checks"] = interactionChecks.isEmpty ? nil : interactionChecks
        result["copied_about_diagnostics"] = copiedAboutDiagnostics
        do {
            try options.write(result)
        } catch {
            fputs("Verification could not write its result: \(error)\n", stderr)
            code = 2
        }
        testWindow?.close()
        testWindow = nil
        app.shutdown()
        exit(code)
    }

    func perform(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .reviewLocalMedia:
            try await reviewLocalMedia()
        case .open:
            let before = swaps
            app.application(NSApp, open: [options.fixture])
            try await wait("fixture playback, external SRT selection and frame swap") {
                self.snapshot.source?.location == self.options.fixture.path &&
                self.snapshot.status == .playing && self.selectedExternal != nil && self.swaps > before
            }
        case .pause:
            try pressKey(" ", code: 49)
            try await wait("pause via window responder") { self.snapshot.status == .paused }
        case .seek:
            guard let seconds = step.seconds else { throw VerifyError("Seek lacks a timestamp") }
            let before = swaps
            try seek(seconds)
            try await wait("seek to \(seconds) s and fresh swap") {
                abs((self.snapshot.timePos ?? -1) - seconds) < 0.08 && self.swaps > before
            }
        case .playTo:
            guard let seconds = step.seconds else { throw VerifyError("Playback step lacks a timestamp") }
            try pressKey(" ", code: 49)
            try await wait("playing through subtitle packet at \(seconds) s") {
                self.snapshot.status == .playing && (self.snapshot.timePos ?? -1) >= seconds
            }
        case .playUntilHidden:
            try pressKey(" ", code: 49)
            try await wait("playing with OSC auto-hidden") {
                self.snapshot.status == .playing && !self.app.osc.isRevealed
            }
        case .pointerReveal:
            guard let window = app.window, let video = app.video,
                  let event = NSEvent.mouseEvent(with: .mouseMoved, location: video.convert(
                    CGPoint(x: video.bounds.midX, y: video.bounds.midY), to: nil),
                    modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                    windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 0, pressure: 0) else {
                throw VerifyError("Cannot construct an AppKit pointer event")
            }
            // Deliver to the same tracking-area responder that receives a real window mouse move.
            app.osc.mouseMoved(with: event)
            try await wait("OSC revealed by pointer tracking") { self.app.osc.isRevealed }
        case .enterFullscreen, .leaveFullscreen:
            let entering = step.action == .enterFullscreen
            guard let behaviour = app.windowBehaviour else {
                throw VerifyError("The native fullscreen controller is unavailable", blocked: true)
            }
            var completed = false
            let before = swaps
            behaviour.onFullscreenChanged = { completed = $0 == entering }
            defer { behaviour.onFullscreenChanged = nil }
            try pressKey(entering ? "f" : "\u{1b}", code: entering ? 3 : 53)
            try await wait("native fullscreen \(entering ? "entered" : "exited") and frame swapped", blocked: true) {
                completed && self.swaps > before
            }
        case .capture:
            guard let name = step.name, let expectation = step.expect else {
                throw VerifyError("Capture lacks its name or expectation")
            }
            try await capture(name, expecting: expectation)
        case .checkSubtitleMenu:
            guard let expectedLabels = step.subtitleLabels, let expectedSelected = step.selectedSubtitle else {
                throw VerifyError("Subtitle menu check lacks labels or selection")
            }
            let items = app.tracks.menuItems(.subtitle).prefix { !$0.isSeparatorItem }
            let labels = items.map(\.title)
            let selected = items.filter { $0.state == .on }.map(\.title)
            subtitleMenu = ["labels": labels, "selected": selected]
            if labels != expectedLabels || selected != [expectedSelected] {
                failures.append("subtitle_menu")
            }
        default:
            throw VerifyError("Unsupported subtitle step")
        }
    }

    private var selectedExternal: Track? {
        snapshot.tracks.first { $0.kind == .subtitle && $0.external && $0.selected }
    }

    /// `state`: what a timeout says about the parts of the condition.
    func wait(_ step: String, blocked: Bool = false, timeout: TimeInterval = 10,
              state: () -> String? = { nil }, condition: () -> Bool) async throws {
        let limit = ProcessInfo.processInfo.systemUptime + timeout
        while !condition() {
            if ProcessInfo.processInfo.systemUptime >= limit {
                throw VerifyError("Timed out: \(step)" + (state().map { " (\($0))" } ?? ""), blocked: blocked)
            }
            try await Task.sleep(nanoseconds: 30_000_000)
        }
        print("OKP_VERIFY \(step)")
        fflush(stdout)
    }

    /// Wait up to `timeout` seconds for `condition` without throwing if the
    /// caller wants to record a normal assertion failure instead of an error.
    @discardableResult
    func waitUntil(timeout: TimeInterval = 3, intervalNs: UInt64 = 30_000_000,
                   condition: () -> Bool) async throws -> Bool {
        let limit = ProcessInfo.processInfo.systemUptime + timeout
        while !condition() {
            if ProcessInfo.processInfo.systemUptime >= limit { return false }
            try await Task.sleep(nanoseconds: intervalNs)
        }
        return true
    }

    func pressKey(_ characters: String, code: UInt16, focusVideo: Bool = true,
                  modifiers: NSEvent.ModifierFlags = [], repeat isRepeat: Bool = false,
                  throughApplication: Bool = false) throws {
        guard let window = app.window, !focusVideo || window.makeFirstResponder(app.video),
              let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                           timestamp: ProcessInfo.processInfo.systemUptime,
                                           windowNumber: window.windowNumber, context: nil,
                                           characters: characters, charactersIgnoringModifiers: characters,
                                           isARepeat: isRepeat, keyCode: code) else {
            throw VerifyError("Cannot deliver a key event to the video responder")
        }
        if throughApplication { NSApp.sendEvent(event) } else { window.sendEvent(event) }
    }

    func seek(_ timestamp: Double) throws {
        guard let window = app.window else { throw VerifyError("The seek window disappeared", blocked: true) }
        window.contentView?.layoutSubtreeIfNeeded()
        let slider = app.osc.scrubber
        guard slider.isEnabled, slider.accessibilityRole() == .slider, let duration = snapshot.duration else {
            throw VerifyError("Seek AX slider is unavailable")
        }
        let inset = ScrubberView.inset
        let x = inset + (slider.bounds.width - 2 * inset) * timestamp / duration
        let location = slider.convert(CGPoint(x: x, y: slider.bounds.midY), to: nil)
        for type: NSEvent.EventType in [.leftMouseDown, .leftMouseUp] {
            guard let event = NSEvent.mouseEvent(with: type, location: location, modifierFlags: [],
                                                timestamp: ProcessInfo.processInfo.systemUptime,
                                                windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                clickCount: 1, pressure: type == .leftMouseDown ? 1 : 0) else {
                throw VerifyError("Cannot construct an AppKit seek event")
            }
            window.sendEvent(event)
        }
    }

    func dimensions(_ rect: CGRect) -> [String: Double] {
        ["x": rect.minX, "y": rect.minY, "width": rect.width, "height": rect.height]
    }

    static func subtitleFrame(expecting expectation: VerificationScenario.Expectation,
                              previousBottom: CGFloat?, read: () -> VideoEvidence?) async throws -> VideoEvidence? {
        // A seek can swap video before libmpv has updated the subtitle plane.
        let start = ProcessInfo.processInfo.systemUptime
        while true {
            let frame = read()
            let elapsed = ProcessInfo.processInfo.systemUptime - start
            if let frame, frame.videoPresent {
                if expectation == .noCue { return frame }
                // OSC visibility changes before mpv applies sub-pos to the same cue.
                // Accept movement in either direction. If it never moves, report the
                // actual frame before the OSC can auto-hide again.
                if frame.glyphPixels > 100, let bounds = frame.glyphBounds,
                   previousBottom != bounds.minY / 2 || elapsed >= 0.75 { return frame }
            }
            if elapsed >= 8 { return frame }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
    }

    private func capture(_ name: String, expecting expectation: VerificationScenario.Expectation) async throws {
        guard let root = app.window.contentView, let video = app.video, let track = selectedExternal else {
            throw VerifyError("The selected external SRT or video view disappeared")
        }
        let panel = app.osc.panel
        let expectsVisible = expectation != .baseMargin
        _ = try await waitUntil(timeout: 3) {
            root.layoutSubtreeIfNeeded()
            let rect = panel.convert(panel.bounds, to: video)
            let hit = self.app.osc.hitTest(panel.convert(CGPoint(x: panel.bounds.midX, y: panel.bounds.midY),
                                                         to: self.app.osc.superview)) != nil
            let visible = !panel.isHidden && panel.alphaValue > (expectsVisible ? 0.99 : 0)
            return visible == expectsVisible && hit == expectsVisible && rect.height > 0
        }
        let frameWidth = Int((video.bounds.width * 2).rounded())
        let frameHeight = Int((video.bounds.height * 2).rounded())
        guard frameWidth > 0, frameHeight > 0 else {
            throw VerifyError("The 2× framebuffer has no area", blocked: true)
        }
        let isReveal = name.hasSuffix("revealed-osc")
        let previousBottom = expectation == .baseMargin ? visibleCueBottom : (isReveal ? hiddenCueBottom : nil)
        var samples: [Int] = []
        let observed = try await Self.subtitleFrame(expecting: expectation, previousBottom: previousBottom) {
            let frame = video.videoLayer.verificationFrame(width: frameWidth, height: frameHeight)
            if let y = frame?.glyphBounds?.minY { samples.append(Int(y)) }
            return frame
        }
        guard let frame = observed, frame.videoPresent else {
            throw VerifyError("Genuine 2× libmpv capture is unavailable at \(name)", blocked: true)
        }
        let frameSwaps = swaps
        let time = snapshot.timePos ?? -1
        root.layoutSubtreeIfNeeded()
        let rect = panel.convert(panel.bounds, to: video)
        let panelHit = app.osc.hitTest(panel.convert(CGPoint(x: panel.bounds.midX, y: panel.bounds.midY),
                                                    to: app.osc.superview)) != nil
        let visible = !panel.isHidden && panel.alphaValue > 0
        guard visible == expectsVisible, panelHit == expectsVisible, rect.height > 0 else {
            throw VerifyError("OSC visibility/hit testing disagreed with checkpoint \(name)")
        }
        let file = options.output.appendingPathComponent(name + ".png")
        let captureMode: String
        let composite: CGImage
        let windowWidth = Int((root.bounds.width * 2).rounded())
        let windowHeight = Int((root.bounds.height * 2).rounded())
        if let compositor = await captureCompositor(width: windowWidth, height: windowHeight) {
            captureMode = "window_compositor_2x"
            composite = compositor
        } else {
            captureMode = "app_composite_2x"
            guard let image = windowComposite(root: root, video: video, frame: frame.image) else {
                throw VerifyError("Could not compose the 2× video and actual AppKit chrome", blocked: true)
            }
            composite = image
        }
        guard let png = NSBitmapImageRep(cgImage: composite).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode 2× PNG", blocked: true)
        }
        try png.write(to: file)

        var checkpoint: [String: Any] = [
            "name": name, "time_seconds": time, "playback": snapshot.status.rawValue,
            "fullscreen": app.window.styleMask.contains(.fullScreen),
            "track_id": track.id, "track_external": track.external, "swap_count": frameSwaps,
            "osc_visible": visible, "osc_hit_testable": panelHit, "osc_rect_points": dimensions(rect),
            "seek_ax_role": app.osc.scrubber.accessibilityRole()?.rawValue ?? "",
            "seek_ax_label": app.osc.scrubber.accessibilityLabel() ?? "",
            "window_frame_points": dimensions(app.window.frame),
            "video_bounds_points": dimensions(video.bounds), "glyph_pixels": frame.glyphPixels,
            "glyph_bottom_samples_pixels": samples,
            "render_scale": 2, "framebuffer_pixels": [frameWidth, frameHeight],
            "capture": captureMode, "color_space": (composite.colorSpace?.name as String?) ?? "unknown",
            "png": file.lastPathComponent,
        ]
        if let glyphs = frame.glyphBounds {
            checkpoint["glyph_bounds_pixels_bottom_origin"] = dimensions(glyphs)
        }
        observations.append(checkpoint)
        let glyphs = frame.glyphBounds
        switch expectation {
        case .noCue:
            guard glyphs == nil else { throw VerifyError("Fixture already has glyphs before its first cue") }
        case .clearance, .baseMargin:
            guard let glyphs, frame.glyphPixels > 100, glyphs.minY > 0,
                  glyphs.maxY < CGFloat(frameHeight) else {
                throw VerifyError("Known SRT cue was not painted inside the video at \(name)")
            }
            let bottom = glyphs.minY / 2
            if expectation == .clearance {
                if bottom < rect.maxY + 1 { failures.append("subtitle_clearance:\(name)") }
                if name.hasSuffix("second-cue") { visibleCueBottom = bottom }
                if isReveal, let hiddenCueBottom, bottom <= hiddenCueBottom + 1 {
                    failures.append("subtitle_reveal_did_not_lift")
                }
            } else {
                hiddenCueBottom = bottom
                guard let visibleCueBottom else { throw VerifyError("Missing visible checkpoint for the second cue") }
                if bottom >= visibleCueBottom - 1 || bottom >= rect.maxY {
                    failures.append("subtitle_base_margin_not_restored")
                }
            }
        default:
            throw VerifyError("Unsupported subtitle checkpoint")
        }
        print("OKP_VERIFY captured \(name) via \(captureMode)")
    }

    /// A live swap can precede the picture appearing in the verification FBO.
    func captureVideoFrame(_ video: VideoView, width: Int, height: Int, timeout: TimeInterval = 8,
                           matching: (VideoEvidence) -> Bool = { $0.hasPicture }) async throws -> VideoEvidence? {
        guard width > 0, height > 0 else { return nil }
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        while true {
            if let frame = video.videoLayer.verificationFrame(width: width, height: height), matching(frame) {
                return frame
            }
            if ProcessInfo.processInfo.systemUptime >= deadline { return nil }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
    }

    /// Keep the geometry at capture time. A scenario can resize the player and open other windows.
    func writeVerificationCapture(_ bitmap: NSBitmapImageRep, bounds: CGRect, name: String) throws {
        guard let png = bitmap.representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode \(name)")
        }
        if options.hostedUnified {
            let pixels = [bitmap.pixelsWide, bitmap.pixelsHigh]
            guard hostedCaptures[name] == nil, !bounds.isEmpty,
                  pixels == [Int((bounds.width * 2).rounded()), Int((bounds.height * 2).rounded())] else {
                throw VerifyError("Missing or duplicated 2x surface for \(name)")
            }
            hostedCaptures[name] = [
                "render_scale": 2, "window_bounds_points": dimensions(bounds), "png_pixels": pixels,
                "png_sha256": SHA256.hash(data: png).map { String(format: "%02x", $0) }.joined(),
            ]
        }
        guard SmokeSnapshots.write(png, in: options.output.path, as: name) else {
            throw VerifyError("Could not write \(name)")
        }
    }

    func captureCompositor(width: Int, height: Int, window: NSWindow? = nil) async -> CGImage? {
        let target = window ?? app.window!
        guard compositorStatus == "available" || compositorStatus == "captured" else { return nil }
        guard target.backingScaleFactor == 2 else {
            compositorStatus = "window_backing_is_not_2x"
            return nil
        }
        do {
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            guard let own = content.windows.first(where: { $0.windowID == CGWindowID(target.windowNumber) }) else {
                compositorStatus = "window_unavailable"
                return nil
            }
            let config = SCStreamConfiguration()
            config.width = width
            config.height = height
            config.showsCursor = false
            config.ignoreShadowsSingleWindow = true
            let image = try await SCScreenshotManager.captureImage(contentFilter: SCContentFilter(desktopIndependentWindow: own),
                                                                  configuration: config)
            guard image.width == width && image.height == height else {
                compositorStatus = "unexpected_dimensions"
                return nil
            }
            compositorStatus = "captured"
            return image
        } catch {
            compositorStatus = "capture_failed"
            return nil
        }
    }

}
