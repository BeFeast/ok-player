import AppKit

/// The application owns one Settings window and applies only themes acknowledged
/// by the session. The Settings window has its own responder chain and key loop.
final class PlayerSettings {
    private(set) var window: SettingsWindow?
    private weak var client: SessionClient?
    private var theme: AppearanceTheme = .auto
    private(set) var privateSession = false
    private(set) var retention: HistoryRetention = .forever
    private(set) var retentionOptions: [HistoryRetentionOption] = HistoryRetention.defaultOptions
    private(set) var historyEntryCount: UInt64 = 0
    private(set) var playback: PlaybackSettingsState = .default
    private(set) var integrationStatus: IntegrationStatusView = .empty
    private(set) var replayCache: ReplayCacheView = .empty
    var autoAppearance: NSAppearance? { didSet { applyAppearance() } }
    var writeTheme: ((AppearanceSelection) -> Result<AppearanceTheme, SessionClientError>)?
    var writeRetention: ((HistoryRetention) -> Result<HistoryRetention, SessionClientError>)?
    var writePlayback: ((PlaybackSettingsPatch) -> Result<PlaybackSettingsState, SessionClientError>)?
    var writeReplayCacheLimit: ((UInt64) -> Result<ReplayCacheView, SessionClientError>)?
    var probeIntegration: () -> IntegrationProbe = { IntegrationProbe() }
    var onClearHistory: (() -> Void)?
    let updates = PlayerUpdates()

    func connect(_ client: SessionClient) {
        self.client = client
        if case .settings(let state)? = client.query(.settings) { theme = state.theme }
        if case .playbackSettings(let state)? = client.query(.playbackSettings) { playback = state }
        applyAppearance()
        window?.showTheme(theme, problem: nil)
        window?.showPlayback(playback, problem: nil)
        refreshPrivacy()
        refreshIntegration()
        refreshReplayCache()
    }

    func refreshIntegration(problem: String? = nil) {
        let probe = probeIntegration()
        if case .integrationStatus(let status)? = client?.query(.integrationStatus(probe: probe)) {
            integrationStatus = status
        }
        window?.showIntegration(integrationStatus, problem: problem)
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
        guard let client, case .settings(let state)? = client.query(.settings) else { return }
        if case .playbackSettings(let current)? = client.query(.playbackSettings) { playback = current }
        if window == nil {
            let made = SettingsWindow(state: state, playback: playback)
            made.updates = updates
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
            made.aboutDiagnostics = { [weak self] in
                let runtime: EngineDiagnostics?
                if case .engineDiagnostics(let diagnostics)? = self?.client?.query(.engineDiagnostics) {
                    runtime = diagnostics
                } else {
                    runtime = nil
                }
                return AboutDiagnostics(runtime: runtime)
            }
            made.center()
            if rememberFrame { _ = made.setFrameAutosaveName("OKPlayerSettings") }
            window = made
        } else {
            window?.showTheme(state.theme, problem: nil)
            window?.showPlayback(playback, problem: nil)
        }
        refreshPrivacy()
        refreshIntegration()
        refreshReplayCache()
        if window?.isMiniaturized == true { window?.deminiaturize(nil) }
        if let page { window?.navigate(to: page) }
        window?.makeKeyAndOrderFront(nil)
    }

    func close() {
        window?.close()
        window = nil
    }

    private func applyAppearance() {
        NSApp.appearance = theme.appearanceOverride ?? autoAppearance
    }

    private func selectTheme(_ selection: AppearanceSelection) {
        let result = writeTheme?(selection) ?? saveTheme(selection)
        switch result {
        case .success(let confirmed):
            theme = confirmed
            applyAppearance()
            window?.showTheme(confirmed, problem: nil)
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
}

extension PlayerApp {
    func showSettings() {
        settings.show(rememberFrame: verification == nil && !smoke)
    }

    @objc func showAbout() {
        settings.show(page: .about, rememberFrame: verification == nil && !smoke)
    }

    func makeSettingsContextMenu(in menu: NSMenu = NSMenu()) -> NSMenu {
        if menu.numberOfItems > 0 { menu.addItem(.separator()) }
        let item = NSMenuItem.playerCommand("open-settings", title: "Settings…", keyEquivalent: nil)
        item.target = self
        menu.addItem(item)
        return menu
    }
}
