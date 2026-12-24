import AppKit

/// The application owns one Settings window and applies only themes acknowledged
/// by the session. The Settings window has its own responder chain and key loop.
final class PlayerSettings {
    private(set) var window: SettingsWindow?
    private weak var client: SessionClient?
    /// Settings → Integration → YouTube: the player's own YouTube sign-in (#1117).
    var youTubeAccount: YouTubeAccountModel?
    var jellyfinLibrary: JellyfinLibrary?
    var remoteControl: RemoteControl?
    private var theme: AppearanceTheme = .auto
    /// Why this launch runs with default settings although there is a settings file.
    private(set) var fileNotice: String?
    private let appearanceDefaults: UserDefaults
    private(set) var privateSession = false
    private(set) var retention: HistoryRetention = .forever
    private(set) var retentionOptions: [HistoryRetentionOption] = HistoryRetention.defaultOptions
    private(set) var historyEntryCount: UInt64 = 0
    private(set) var playback: PlaybackSettingsState = .default
    private(set) var subtitleSettings: SubtitleSettingsView = .default
    private var audioProblem: String?
    private(set) var videoSettings: VideoSettingsView?
    private var videoProblem: String?
    var skipMpvConfigApply: (String) -> Bool = { _ in false }
    var useLegacyAdvancedPresentationForVerification = false
    private(set) var screenshotSettings: ScreenshotSettingsView = .default
    private(set) var integrationStatus: IntegrationStatusView = .empty
    private(set) var replayCache: ReplayCacheView = .empty
    private(set) var karaokeService: KaraokeServiceSnapshot = .empty
    /// Verification negative control (`karaoke_service_test_disabled`): Test Connection does nothing.
    var allowsKaraokeServiceTest = true
    var autoAppearance: NSAppearance? { didSet { applyAppearance() } }
    var writeTheme: ((AppearanceSelection) -> Result<AppearanceTheme, SessionClientError>)?
    var writeRetention: ((HistoryRetention) -> Result<HistoryRetention, SessionClientError>)?
    var writePlayback: ((PlaybackSettingsPatch) -> Result<PlaybackSettingsState, SessionClientError>)?
    var writeSubtitleSettings: ((SubtitleSettingsPatch) -> Result<SubtitleSettingsView, SessionClientError>)?
    var writeReplayCacheLimit: ((UInt64) -> Result<ReplayCacheView, SessionClientError>)?
    var videoGeometryCommands: () -> [RegistryCommand] = { [] }
    var onVideoGeometryCommand: ((String) -> Void)?
    var onShortcutsChanged: (([ShortcutRow]) -> Void)?
    var chooseScreenshotFolder: ((String) -> String?)?
    var probeIntegration: () -> IntegrationProbe = { IntegrationProbe() }
    var onClearHistory: (() -> Void)?
    var onAddSubtitleFile: (() -> Void)?
    var onOpenSubtitleServices: (() -> Void)?
    /// Quit in the Dock and a logout reach the app while it is hidden or behind others,
    /// where nobody would see the question of `stopsQuit`. A test can stand in for it.
    var activateApp: () -> Void = {
        if NSApp.isHidden { NSApp.unhideWithoutActivation() }
        NSApp.activate(ignoringOtherApps: true)
    }
    /// The visible frame of the screen the player window is on: Settings and
    /// About open there (#1011).
    var playerScreenFrame: () -> CGRect? = { nil }
    /// Verification negative control (`settings_screen_anchor_disabled`):
    /// Settings keeps whatever frame it had, even on another display.
    var anchorsToPlayerScreen = true
    /// Hosted verification stands in a frame saved on another display for the
    /// autosaved one when the window is created.
    var verificationSavedFrame: CGRect?
    let updates: PlayerUpdates

    init(updateDefaults: UserDefaults? = .standard, appearanceDefaults: UserDefaults = .standard) {
        self.appearanceDefaults = appearanceDefaults
        updates = PlayerUpdates(defaults: updateDefaults)
    }

    func connect(_ client: SessionClient) {
        self.client = client
        if case .settings(let state)? = client.query(.settings) {
            theme = state.theme
            fileNotice = state.notice
        }
        if case .playbackSettings(let state)? = client.query(.playbackSettings) { playback = state }
        applyAppearance()
        window?.showTheme(theme, problem: nil)
        window?.showPlayback(playback, problem: nil)
        refreshSubtitles()
        refreshScreenshots()
        refreshVideoSettings()
        refreshPrivacy()
        refreshIntegration()
        refreshReplayCache()
        refreshKaraokeService()
    }

    func refreshSubtitles(problem: String? = nil) {
        if case .subtitleSettings(let view)? = client?.query(.subtitleSettings) {
            subtitleSettings = view
        }
        window?.showSubtitles(subtitleSettings, problem: problem)
    }

    func refreshVideoSettings() {
        if case .videoSettings(let view)? = client?.query(.videoSettings) {
            videoSettings = view
        }
        window?.showVideoSettings(videoSettings, problem: videoProblem)
    }

    private func refreshAdvancedSettings(problem: String? = nil) {
        var settings: AdvancedSettingsView?
        if case .advancedSettings(let view)? = client?.query(.advancedSettings) {
            settings = view
        }
        window?.showAdvancedSettings(settings, problem: problem)
    }

    private func applyMpvConfig(_ text: String) {
        guard !skipMpvConfigApply(text) else { return }
        switch client?.dispatch(.setMpvConfig(text: text)) {
        case .applied?, .noOp?:
            refreshAdvancedSettings()
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshAdvancedSettings(problem: message)
        default:
            refreshAdvancedSettings(problem: "Could not apply mpv.conf.")
        }
    }

    private func editShortcuts(_ edit: ShortcutEdit) {
        switch client?.dispatch(.editShortcuts(edit: edit)) {
        case .applied?, .noOp?:
            guard case .shortcutTable(let rows)? = client?.query(.shortcutTable) else {
                window?.shortcutsPane?.showProblem("Could not reload shortcuts.")
                return
            }
            window?.showShortcuts(rows)
            onShortcutsChanged?(rows)
        case .rejected(_, let message)?, .failed(_, let message)?:
            window?.shortcutsPane?.showProblem(message)
        default:
            window?.shortcutsPane?.showProblem("Could not save shortcuts.")
        }
    }

    private func editVideo(_ edit: VideoSettingsEdit) {
        switch client?.dispatch(.videoSettings(edit: edit)) {
        case .applied?, .noOp?:
            videoProblem = nil
        case .rejected(_, let message)?, .failed(_, let message)?:
            videoProblem = message
        default:
            videoProblem = "Video settings are unavailable."
        }
        refreshVideoSettings()
    }

    func refreshScreenshots(problem: String? = nil) {
        if case .screenshotSettings(let view)? = client?.query(.screenshotSettings) {
            screenshotSettings = view
        }
        window?.showScreenshots(screenshotSettings, problem: problem)
    }

    func refreshIntegration(problem: String? = nil) {
        let probe = probeIntegration()
        if case .integrationStatus(let status)? = client?.query(.integrationStatus(probe: probe)) {
            integrationStatus = status
        }
        window?.showIntegration(integrationStatus, problem: problem)
    }

    func refreshKaraokeService(problem: String? = nil) {
        if case .karaokeService(let view)? = client?.query(.karaokeService) {
            karaokeService = view
        }
        window?.showKaraokeService(karaokeService, problem: problem)
    }

    /// Save the karaoke service URL and token edit through the session (which validates and
    /// writes settings.json). Returns whether the session accepted it.
    @discardableResult
    func saveKaraokeService(serviceUrl: String, token: KaraokeTokenEdit) -> Bool {
        switch client?.dispatch(.karaoke(action: .saveService(serviceUrl: serviceUrl, token: token))) {
        case .applied?, .noOp?:
            window?.karaokeServicePane?.clearTypedToken()
            refreshKaraokeService()
            return true
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshKaraokeService(problem: message)
        default:
            refreshKaraokeService(problem: "Could not save the karaoke service settings.")
        }
        return false
    }

    /// Save pending edits, then test the saved service; the outcome arrives with `karaokeChanged`.
    func testKaraokeService(serviceUrl: String, token: KaraokeTokenEdit) {
        guard allowsKaraokeServiceTest, saveKaraokeService(serviceUrl: serviceUrl, token: token) else { return }
        switch client?.dispatch(.karaoke(action: .testConnection)) {
        case .applied?, .noOp?:
            refreshKaraokeService()
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshKaraokeService(problem: message)
        default:
            refreshKaraokeService(problem: "Could not test the karaoke service.")
        }
    }

    func refreshReplayCache(problem: String? = nil) {
        if case .replayCache(let view)? = client?.query(.replayCache) {
            replayCache = view
        }
        window?.showReplayCache(replayCache, problem: problem)
    }

    func refreshPrivacy(problem: String? = nil) {
        if case .history(.privacy(let isPrivate, let retention, let options, _, let entryCount))? =
            client?.query(.history(query: .privacy)) {
            privateSession = isPrivate
            self.retention = retention
            retentionOptions = options.isEmpty ? HistoryRetention.defaultOptions : options
            historyEntryCount = entryCount
        }
        window?.showPrivacy(privateSession: privateSession, retention: retention, options: retentionOptions,
                            entryCount: historyEntryCount, problem: problem)
    }

    func show(page: SettingsPage? = nil, rememberFrame: Bool) {
        prepareWindow(page: page, rememberFrame: rememberFrame)?.makeKeyAndOrderFront(nil)
    }

    func prepareWindow(page: SettingsPage?, rememberFrame: Bool) -> SettingsWindow? {
        guard let client, case .settings(let state)? = client.query(.settings) else { return nil }
        if case .playbackSettings(let current)? = client.query(.playbackSettings) { playback = current }
        if window == nil {
            let made = SettingsWindow(state: state, playback: playback, appearanceDefaults: appearanceDefaults)
            made.updates = updates
            made.youTubeAccount = youTubeAccount
            made.jellyfinLibrary = jellyfinLibrary
            made.remoteControl = remoteControl
            updates.changed = { [weak made] in made?.refreshUpdates() }
            made.search = { [weak self] text in
                guard case .settingsSearch(let hits)? = self?.client?.query(.settingsSearch(text: text)) else { return [] }
                return hits
            }
            made.onSelectTheme = { [weak self] choice in self?.selectTheme(choice) }
            made.onTogglePrivateSession = { [weak self] enabled in self?.setPrivateSession(enabled) }
            made.onSelectRetention = { [weak self] choice in self?.selectRetention(choice) }
            made.onClearHistory = { [weak self] in self?.onClearHistory?() }
            made.onUpdatePlayback = { [weak self] patch in self?.updatePlayback(patch) }
            made.onUpdateSubtitles = { [weak self] patch in self?.updateSubtitles(patch) }
            made.onSelectPrimarySubtitle = { [weak self] id in self?.selectPrimarySubtitle(id) }
            made.onSelectSecondarySubtitle = { [weak self] id in self?.selectSecondarySubtitle(id) }
            made.onStepSubtitleDelay = { [weak self] later in self?.stepSubtitleDelay(later: later) }
            made.onResetSubtitleDelay = { [weak self] in self?.resetSubtitleDelay() }
            made.onAddSubtitleFile = { [weak self] in self?.onAddSubtitleFile?() }
            made.onOpenSubtitleServices = { [weak self] in self?.onOpenSubtitleServices?() }
            made.onShowAudio = { [weak self] in self?.refreshAudio() }
            made.onAudioCommand = { [weak self] command in self?.applyAudioCommand(command) }
            made.onEditShortcuts = { [weak self] edit in self?.editShortcuts(edit) }
            made.onApplyMpvConfig = { [weak self] text in self?.applyMpvConfig(text) }
            made.useLegacyAdvancedPresentationForVerification = useLegacyAdvancedPresentationForVerification
            made.onEditVideo = { [weak self] edit in self?.editVideo(edit) }
            made.videoGeometryCommands = { [weak self] in self?.videoGeometryCommands() ?? [] }
            made.onVideoGeometryCommand = { [weak self] id in self?.onVideoGeometryCommand?(id) }
            made.onSelectScreenshotFormat = { [weak self] format in self?.setScreenshotFormat(format) }
            made.onChooseScreenshotDirectory = { [weak self] in self?.pickScreenshotDirectory() }
            made.onResetScreenshotDirectory = { [weak self] in self?.resetScreenshotDirectory() }
            made.onToggleUriScheme = { [weak self] enabled in self?.setUriSchemeHandling(enabled) }
            made.onRefreshIntegration = { [weak self] in
                self?.refreshIntegration()
                self?.refreshReplayCache()
                self?.window?.showIntegrationFeedback("Status refreshed")
            }
            made.onCopyIntegrationDiagnostics = { [weak self] in self?.copyIntegrationDiagnostics() }
            made.onToggleReplayCache = { [weak self] enabled in self?.setReplayCacheEnabled(enabled) }
            made.onSelectReplayCacheLimit = { [weak self] bytes in self?.setReplayCacheLimit(bytes) }
            made.onCancelReplayCacheDownload = { [weak self] in self?.cancelReplayCacheDownload() }
            made.onClearReplayCache = { [weak self] in self?.clearReplayCache() }
            made.onSaveKaraokeService = { [weak self] url, token in
                _ = self?.saveKaraokeService(serviceUrl: url, token: token)
            }
            made.onTestKaraokeService = { [weak self] url, token in
                self?.testKaraokeService(serviceUrl: url, token: token)
            }
            made.aboutDiagnostics = { [weak self] in
                let runtime: EngineDiagnostics?
                if case .engineDiagnostics(let diagnostics)? = self?.client?.query(.engineDiagnostics) {
                    runtime = diagnostics
                } else {
                    runtime = nil
                }
                return AboutDiagnostics(runtime: runtime, updates: self?.updates.view)
            }
            made.center()
            if rememberFrame { _ = made.setFrameAutosaveName("OKPlayerSettings") }
            if let saved = verificationSavedFrame { made.setFrame(saved, display: false) }
            window = made
            refreshAdvancedSettings()
        } else {
            window?.showTheme(state.theme, problem: nil)
            window?.showPlayback(playback, problem: nil)
        }
        if case .shortcutTable(let rows)? = client.query(.shortcutTable) {
            window?.showShortcuts(rows)
        }
        refreshSubtitles()
        refreshScreenshots()
        refreshVideoSettings()
        refreshPrivacy()
        refreshIntegration()
        refreshReplayCache()
        refreshKaraokeService()
        if window?.isMiniaturized == true { window?.deminiaturize(nil) }
        if let page { window?.navigate(to: page) }
        refreshAudio()
        guard let window else { return nil }
        if anchorsToPlayerScreen, let anchor = playerScreenFrame(),
           let placed = SettingsPlacement.frame(for: window.frame, on: anchor) {
            window.setFrame(placed, display: false)
        }
        return window
    }

    func refreshAudio() {
        guard let pane = window?.audioPane,
              case .audioSettings(let view)? = client?.query(.audioSettings) else { return }
        pane.show(view, problem: audioProblem)
    }

    func applyAudioCommand(_ command: Command) {
        switch client?.dispatch(command) {
        case .accepted?, .applied?, .noOp?: audioProblem = nil
        case .rejected(_, let message)?, .failed(_, let message)?: audioProblem = message
        default: audioProblem = "Could not update audio."
        }
        refreshAudio()
    }

    func close() {
        window?.close()
        window = nil
    }

    /// Quitting closes Settings, so an unsaved mpv.conf edit stops it until the viewer
    /// has decided; then `quit` runs. False when there is nothing to decide.
    func stopsQuit(_ quit: @escaping () -> Void) -> Bool {
        guard let window, window.hasUnsavedEdit else { return false }
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
        activateApp()
        window.leaveEditor(quit)
        return true
    }

    private func applyAppearance() {
        NSApp.appearance = theme.appearanceOverride ?? autoAppearance
    }

    private func selectTheme(_ selection: AppearanceSelection) {
        let result = writeTheme?(selection) ?? saveTheme(selection)
        switch result {
        case .success(let confirmed):
            // Both variants persist as Light. A failed profile write must leave the last choice intact.
            var lightChanged = false
            if selection == .light, confirmed == .light, let control = window?.themeControl, control.namedThemes,
               control.azure != appearanceDefaults.bool(forKey: Riviera.azureKey) {
                appearanceDefaults.set(control.azure, forKey: Riviera.azureKey)
                lightChanged = true
            }
            theme = confirmed
            applyAppearance()
            window?.showTheme(confirmed, problem: nil)
            if lightChanged {
                NotificationCenter.default.post(name: .okPlayerLightVariantChanged, object: self)
            }
        case .failure(let error):
            window?.showTheme(theme, problem: error.description)
        }
    }

    private func saveTheme(_ selection: AppearanceSelection) -> Result<AppearanceTheme, SessionClientError> {
        switch client?.dispatch(.setAppearanceTheme(theme: selection)) {
        case .applied?, .noOp?:
            if case .settings(let state)? = client?.query(.settings) { return .success(state.theme) }
        case .rejected(_, let message)?: return .failure(SessionClientError(description: message))
        default: break
        }
        return .failure(SessionClientError(description: "Could not read the app theme."))
    }

    private func setPrivateSession(_ enabled: Bool) {
        switch client?.dispatch(.history(action: .setPrivate(enabled: enabled))) {
        case .history(.done)?, .history(.unchanged)?:
            refreshPrivacy()
            refreshIntegration()
            refreshReplayCache()
        case .history(.failed(let message))?, .rejected(_, let message)?, .failed(_, let message)?:
            refreshPrivacy(problem: message)
        default:
            refreshPrivacy(problem: "Could not update private session.")
        }
    }

    private func selectRetention(_ selection: HistoryRetention) {
        let result = writeRetention?(selection) ?? saveRetention(selection)
        switch result {
        case .success(let confirmed):
            retention = confirmed
            refreshPrivacy()
        case .failure(let error):
            refreshPrivacy(problem: error.description)
        }
    }

    func saveRetention(_ selection: HistoryRetention) -> Result<HistoryRetention, SessionClientError> {
        switch client?.dispatch(.history(action: .setRetention(retention: selection))) {
        case .history(.done)?, .history(.unchanged)?:
            if case .history(.privacy(_, let confirmed, _, _, _))? = client?.query(.history(query: .privacy)) {
                return .success(confirmed)
            }
            return .success(selection)
        case .history(.failed(let message))?, .rejected(_, let message)?, .failed(_, let message)?:
            return .failure(SessionClientError(description: message))
        default:
            return .failure(SessionClientError(description: "Could not update history retention."))
        }
    }

    private func updatePlayback(_ patch: PlaybackSettingsPatch) {
        let result = writePlayback?(patch) ?? savePlayback(patch)
        switch result {
        case .success(let confirmed):
            playback = confirmed
            window?.showPlayback(confirmed, problem: nil)
        case .failure(let error):
            window?.showPlayback(playback, problem: error.description)
        }
    }

    private func savePlayback(_ patch: PlaybackSettingsPatch) -> Result<PlaybackSettingsState, SessionClientError> {
        let command = Command.setPlaybackSettings(
            resume: patch.resume, autoAdvance: patch.autoAdvance, repeat: patch.repeat,
            shuffle: patch.shuffle, gapless: patch.gapless, defaultVolume: patch.defaultVolume
        )
        switch client?.dispatch(command) {
        case .applied?, .noOp?:
            if case .playbackSettings(let state)? = client?.query(.playbackSettings) { return .success(state) }
        case .rejected(_, let message)?: return .failure(SessionClientError(description: message))
        default: break
        }
        return .failure(SessionClientError(description: "Could not read playback settings."))
    }

    func updateSubtitles(_ patch: SubtitleSettingsPatch) {
        let result = writeSubtitleSettings?(patch) ?? saveSubtitleSettings(patch)
        switch result {
        case .success(let confirmed):
            subtitleSettings = confirmed
            window?.showSubtitles(confirmed, problem: nil)
            window?.showSubtitlesFeedback("Subtitle settings updated")
        case .failure(let error):
            window?.showSubtitles(subtitleSettings, problem: error.description)
        }
    }

    func saveSubtitleSettings(_ patch: SubtitleSettingsPatch) -> Result<SubtitleSettingsView, SessionClientError> {
        let command = Command.subtitles(action: .updateSettings(
            scale: patch.scale,
            position: patch.position,
            style: patch.style,
            defaultLanguage: patch.defaultLanguage,
            clearDefaultLanguage: patch.clearDefaultLanguage,
            autoLoadExternal: patch.autoLoadExternal
        ))
        switch client?.dispatch(command) {
        case .subtitles(result: .done(_, let updated))?, .subtitles(result: .unchanged(_, let updated))?:
            return .success(updated)
        case .subtitles(result: .unavailable(let message))?, .subtitles(result: .failed(let message))?,
             .rejected(_, let message)?, .failed(_, let message)?:
            return .failure(SessionClientError(description: message))
        default:
            return .failure(SessionClientError(description: "Could not update subtitle settings."))
        }
    }

    private func selectPrimarySubtitle(_ id: Int64?) {
        switch client?.dispatch(.selectTrack(kind: .subtitle, id: id)) {
        case .accepted?, .noOp?, .applied?:
            refreshSubtitles()
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshSubtitles(problem: message)
        default:
            refreshSubtitles(problem: "Could not select subtitle track.")
        }
    }

    private func selectSecondarySubtitle(_ id: Int64?) {
        switch client?.dispatch(.subtitles(action: .selectSecondary(id: id))) {
        case .subtitles(result: .done(let message, let updated))?, .subtitles(result: .unchanged(let message, let updated))?:
            subtitleSettings = updated
            window?.showSubtitles(updated, problem: nil)
            window?.showSubtitlesFeedback(message)
        case .subtitles(result: .unavailable(let message))?, .subtitles(result: .failed(let message))?,
             .rejected(_, let message)?, .failed(_, let message)?:
            refreshSubtitles(problem: message)
        default:
            refreshSubtitles(problem: "Could not update secondary subtitle.")
        }
    }

    private func stepSubtitleDelay(later: Bool) {
        let id = later ? TrackMenus.delayForward : TrackMenus.delayBack
        switch client?.dispatch(.invokeCommand(id: id)) {
        case .accepted?, .noOp?, .applied?:
            refreshSubtitles()
            window?.showSubtitlesFeedback("Subtitle delay: \(subtitleSettings.delay.label)")
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshSubtitles(problem: message)
        default:
            refreshSubtitles(problem: "Could not adjust subtitle delay.")
        }
    }

    private func resetSubtitleDelay() {
        switch client?.dispatch(.setSubtitleDelay(seconds: 0)) {
        case .accepted?, .noOp?, .applied?:
            refreshSubtitles()
            window?.showSubtitlesFeedback("Subtitle delay reset to 0 ms")
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshSubtitles(problem: message)
        default:
            refreshSubtitles(problem: "Could not reset subtitle delay.")
        }
    }

    private func setUriSchemeHandling(_ enabled: Bool) {
        switch client?.dispatch(.setUriSchemeHandling(enabled: enabled)) {
        case .applied?, .noOp?:
            refreshIntegration()
            window?.showIntegrationFeedback(enabled ? "ok-player:// links enabled" : "ok-player:// links turned off")
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshIntegration(problem: message)
        default:
            refreshIntegration(problem: "Could not update URI scheme handling.")
        }
    }

    @discardableResult
    func copyIntegrationDiagnostics() -> String {
        refreshIntegration()
        let text = integrationStatus.diagnosticsText
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
        window?.showIntegrationFeedback("Diagnostics copied")
        return text
    }

    private func setReplayCacheEnabled(_ enabled: Bool) {
        switch client?.dispatch(.replayCache(action: .setEnabled(enabled: enabled))) {
        case .applied?, .noOp?:
            refreshReplayCache()
            window?.showReplayCacheFeedback(replayCache.lastNotice ?? (enabled ? "Replay cache on" : "Replay cache off"))
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshReplayCache(problem: message)
        default:
            refreshReplayCache(problem: "Could not update replay cache.")
        }
    }

    private func setReplayCacheLimit(_ maxBytes: UInt64) {
        let result = writeReplayCacheLimit?(maxBytes) ?? saveReplayCacheLimit(maxBytes)
        switch result {
        case .success(let updated):
            replayCache = updated
            window?.showReplayCache(updated, problem: nil)
            window?.showReplayCacheFeedback(updated.lastNotice)
        case .failure(let error):
            refreshReplayCache(problem: error.description)
        }
    }

    func saveReplayCacheLimit(_ maxBytes: UInt64) -> Result<ReplayCacheView, SessionClientError> {
        switch client?.dispatch(.replayCache(action: .setLimit(maxBytes: maxBytes))) {
        case .applied?, .noOp?:
            if case .replayCache(let view)? = client?.query(.replayCache) {
                return .success(view)
            }
            return .success(replayCache)
        case .rejected(_, let message)?, .failed(_, let message)?:
            return .failure(SessionClientError(description: message))
        default:
            return .failure(SessionClientError(description: "Could not update replay cache limit."))
        }
    }

    private func cancelReplayCacheDownload() {
        switch client?.dispatch(.replayCache(action: .cancelDownload)) {
        case .applied?:
            refreshReplayCache()
            window?.showReplayCacheFeedback(replayCache.lastNotice ?? "Canceling replay download…")
        case .noOp?:
            refreshReplayCache()
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshReplayCache(problem: message)
        default:
            refreshReplayCache(problem: "Could not cancel replay download.")
        }
    }

    private func clearReplayCache() {
        switch client?.dispatch(.replayCache(action: .clear)) {
        case .applied?, .noOp?:
            refreshReplayCache()
            window?.showReplayCacheFeedback(replayCache.lastNotice ?? "Replay cache cleared")
        case .rejected(_, let message)?, .failed(_, let message)?:
            refreshReplayCache(problem: message)
        default:
            refreshReplayCache(problem: "Could not clear replay cache.")
        }
    }

    func setScreenshotFormat(_ format: ScreenshotFormat) {
        switch client?.dispatch(.screenshot(action: .setSettings(format: format, directory: nil, resetDirectory: false))) {
        case .screenshot(result: .done(let updated))?:
            screenshotSettings = updated
            window?.showScreenshots(updated, problem: nil)
            window?.showScreenshotsFeedback("Format set to \(updated.format.label)")
        case .screenshot(result: .unavailable(let message))?, .rejected(_, let message)?, .failed(_, let message)?:
            refreshScreenshots(problem: message)
        default:
            refreshScreenshots(problem: "Could not update screenshot format.")
        }
    }

    func setScreenshotDirectory(_ path: String) {
        switch client?.dispatch(.screenshot(action: .setSettings(format: nil, directory: path, resetDirectory: false))) {
        case .screenshot(result: .done(let updated))?:
            screenshotSettings = updated
            window?.showScreenshots(updated, problem: nil)
            window?.showScreenshotsFeedback("Screenshot folder updated")
        case .screenshot(result: .unavailable(let message))?, .rejected(_, let message)?, .failed(_, let message)?:
            refreshScreenshots(problem: message)
        default:
            refreshScreenshots(problem: "Could not update screenshot folder.")
        }
    }

    func resetScreenshotDirectory() {
        switch client?.dispatch(.screenshot(action: .setSettings(format: nil, directory: nil, resetDirectory: true))) {
        case .screenshot(result: .done(let updated))?:
            screenshotSettings = updated
            window?.showScreenshots(updated, problem: nil)
            window?.showScreenshotsFeedback("Using default screenshot folder")
        case .screenshot(result: .unavailable(let message))?, .rejected(_, let message)?, .failed(_, let message)?:
            refreshScreenshots(problem: message)
        default:
            refreshScreenshots(problem: "Could not reset screenshot folder.")
        }
    }

    private func pickScreenshotDirectory() {
        let initial = screenshotSettings.effectiveDirectory.isEmpty
            ? screenshotSettings.defaultDirectory
            : screenshotSettings.effectiveDirectory
        if let picker = chooseScreenshotFolder {
            if let chosen = picker(initial) {
                setScreenshotDirectory(chosen)
            }
            return
        }
        let panel = NSOpenPanel()
        panel.title = "Choose Screenshot Folder"
        panel.prompt = "Choose"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = true
        if !initial.isEmpty {
            panel.directoryURL = URL(fileURLWithPath: initial, isDirectory: true)
        }
        if let parent = window {
            panel.beginSheetModal(for: parent) { [weak self] response in
                guard response == .OK, let path = panel.url?.path else { return }
                self?.setScreenshotDirectory(path)
            }
        } else if panel.runModal() == .OK, let path = panel.url?.path {
            setScreenshotDirectory(path)
        }
    }
}

extension PlayerApp {
    func showSettings() {
        settings.show(rememberFrame: verification == nil && !smoke)
    }

    @objc func showAbout() {
        settings.show(page: .about, rememberFrame: verification == nil && !smoke)
    }

    @objc func showAudioSettings() {
        settings.show(page: .audio, rememberFrame: verification == nil && !smoke)
    }

    func makeSettingsContextMenu(in menu: NSMenu = NSMenu()) -> NSMenu {
        if menu.numberOfItems > 0 { menu.addItem(.separator()) }
        let item = NSMenuItem.playerCommand("open-settings", title: "Settings…", keyEquivalent: nil)
        item.target = self
        menu.addItem(item)
        return menu
    }
}
