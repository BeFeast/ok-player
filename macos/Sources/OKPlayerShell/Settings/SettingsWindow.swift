import AppKit

final class SettingsWindow: NSWindow, NSSearchFieldDelegate {
    let searchField = NSSearchField()
    let themeControl = NSSegmentedControl(labels: ["Light", "Auto"], trackingMode: .selectOne, target: nil, action: nil)
    let privateSessionSwitch = NSSwitch()
    let retentionPopUp = NSPopUpButton(frame: .zero, pullsDown: false)
    let clearHistoryButton = NSButton(title: "Clear Watch History…", target: nil, action: nil)
    let content = SettingsScrollView()
    private let rail = SettingsScrollView()
    private let problem = NSTextField(wrappingLabelWithString: "")
    private let themeNote = NSTextField(wrappingLabelWithString: "")
    private let historyCountNote = NSTextField(wrappingLabelWithString: "")
    private let privacyProblemLabel = NSTextField(wrappingLabelWithString: "")
    private let destinations: [SettingsDestination]
    private(set) var railButtons: [SettingsRailButton] = []
    private(set) var aboutButton: SettingsRailButton!
    private(set) var resultButtons: [SettingsRailButton] = []
    private(set) var selectedPage: SettingsPage = .appearance
    private(set) var shownTheme: AppearanceTheme
    private(set) var shownPrivateSession = false
    private(set) var shownRetention: HistoryRetention = .forever
    private(set) var shownRetentionOptions: [HistoryRetentionOption] = HistoryRetention.defaultOptions
    private(set) var shownHistoryEntryCount: UInt64 = 0
    private(set) var playbackState: PlaybackSettingsState
    private(set) var playbackPane: PlaybackSettingsPane?
    private(set) var subtitleSettings: SubtitleSettingsView = .default
    private(set) var subtitlesPane: SubtitlesSettingsPane?
    private(set) var audioPane: AudioSettingsPane?
    private(set) var shortcutsPane: ShortcutsSettingsPane?
    private var shortcutRows: [ShortcutRow] = []
    private(set) var screenshotSettings: ScreenshotSettingsView = .default
    private var pictureSettings: VideoSettingsView?
    private var advancedSettings: AdvancedSettingsView?
    private(set) var advancedPane: AdvancedSettingsPane?
    private(set) var picturePane: PictureSettingsPane?
    private(set) var videoPane: VideoSettingsPane?
    private(set) var integrationStatus: IntegrationStatusView = .empty
    private(set) var integrationPane: IntegrationSettingsPane?
    /// The YouTube sign-in card under Integration; `nil` without a model.
    var youTubeAccount: YouTubeAccountModel?
    private(set) var youTubeAccountPane: YouTubeAccountPane?
    private(set) var replayCacheView: ReplayCacheView = .empty
    private(set) var replayCachePane: ReplayCacheSettingsPane?
    private(set) var karaokeServiceView: KaraokeServiceSnapshot = .empty
    private(set) var karaokeServicePane: KaraokeServiceSettingsPane?
    private(set) var aboutPane: AboutPane?
    private var saveProblem: String?
    private var privacyProblem: String?
    private var playbackProblem: String?
    private var subtitleProblem: String?
    private var pictureProblem: String?
    private var screenshotProblem: String?
    private var integrationProblem: String?
    private var replayCacheProblem: String?
    private var karaokeServiceProblem: String?
    var search: (String) -> [SettingsSearchHit] = { _ in [] }
    var onSelectTheme: ((AppearanceSelection) -> Void)?
    var onTogglePrivateSession: ((Bool) -> Void)?
    var onSelectRetention: ((HistoryRetention) -> Void)?
    var onClearHistory: (() -> Void)?
    var onUpdatePlayback: ((PlaybackSettingsPatch) -> Void)?
    var onUpdateSubtitles: ((SubtitleSettingsPatch) -> Void)?
    var onSelectPrimarySubtitle: ((Int64?) -> Void)?
    var onSelectSecondarySubtitle: ((Int64?) -> Void)?
    var onStepSubtitleDelay: ((Bool) -> Void)?
    var onResetSubtitleDelay: (() -> Void)?
    var onAddSubtitleFile: (() -> Void)?
    var onAttemptScribe: (() -> Void)?
    var onAttemptOnlineSearch: (() -> Void)?
    var onShowAudio: (() -> Void)?
    var onAudioCommand: ((Command) -> Void)?
    var onEditShortcuts: ((ShortcutEdit) -> Void)?
    var onApplyMpvConfig: ((String) -> Void)?
    var useLegacyAdvancedPresentationForVerification = false
    var onEditVideo: ((VideoSettingsEdit) -> Void)?
    var videoGeometryCommands: () -> [RegistryCommand] = { [] }
    var onVideoGeometryCommand: ((String) -> Void)?
    var onSelectScreenshotFormat: ((ScreenshotFormat) -> Void)?
    var onChooseScreenshotDirectory: (() -> Void)?
    var onResetScreenshotDirectory: (() -> Void)?
    var onToggleUriScheme: ((Bool) -> Void)?
    var onRefreshIntegration: (() -> Void)?
    var onCopyIntegrationDiagnostics: (() -> Void)?
    var onToggleReplayCache: ((Bool) -> Void)?
    var onSelectReplayCacheLimit: ((UInt64) -> Void)?
    var onCancelReplayCacheDownload: (() -> Void)?
    var onClearReplayCache: (() -> Void)?
    var onSaveKaraokeService: ((String, KaraokeTokenEdit) -> Void)?
    var onTestKaraokeService: ((String, KaraokeTokenEdit) -> Void)?
    var aboutDiagnostics: () -> AboutDiagnostics = { AboutDiagnostics(runtime: nil) }
    var updates: PlayerUpdates?
    var openUpdateURL: (URL) -> Void = { NSWorkspace.shared.open($0) }

    init(state: SettingsState, playback: PlaybackSettingsState = .default) {
        shownTheme = state.theme
        playbackState = playback
        destinations = state.sections + [state.about]
        super.init(contentRect: NSRect(x: 0, y: 0, width: 940, height: 698),
                   styleMask: [.titled, .closable, .miniaturizable, .resizable],
                   backing: .buffered, defer: false)
        title = "Settings"
        isReleasedWhenClosed = false
        // Opened over a fullscreen player, Settings joins the player's Space
        // instead of switching the display back to the desktop (#1011).
        collectionBehavior.formUnion([.moveToActiveSpace, .fullScreenAuxiliary])
        contentMinSize = NSSize(width: 620, height: 450)
        backgroundColor = PaletteRole.canvas.color
        build(sections: state.sections, about: state.about)
        navigate(to: .appearance)
    }

    required init?(coder: NSCoder) { fatalError("Use init(state:)") }

    override func close() {
        shortcutsPane?.cancelRecording()
        super.close()
    }

    override func resignKey() {
        shortcutsPane?.cancelRecording()
        super.resignKey()
    }

    override func sendEvent(_ event: NSEvent) {
        if shortcutsPane?.capture(event) == true { return }
        super.sendEvent(event)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        shortcutsPane?.capture(event) == true || super.performKeyEquivalent(with: event)
    }

    private func build(sections: [SettingsDestination], about: SettingsDestination) {
        let root = SettingsBackdrop(.canvas)
        contentView = root
        let sidebar = SettingsBackdrop(.canvas, shaded: true)
        let divider = SettingsBackdrop(.borderSubtle)
        let footerLine = SettingsBackdrop(.borderSubtle)
        aboutButton = makeButton(about)
        searchField.placeholderString = "Search settings"
        searchField.setAccessibilityLabel("Search settings")
        searchField.sendsWholeSearchString = true
        searchField.target = self
        searchField.action = #selector(openFirstSearchResult)
        searchField.delegate = self
        initialFirstResponder = searchField
        themeControl.setAccessibilityLabel("App theme")
        themeControl.target = self
        themeControl.action = #selector(selectTheme)
        themeControl.setWidth(90, forSegment: 0)
        themeControl.setWidth(90, forSegment: 1)
        privateSessionSwitch.setAccessibilityLabel("Private session")
        privateSessionSwitch.target = self
        privateSessionSwitch.action = #selector(togglePrivateSession)
        retentionPopUp.setAccessibilityLabel("Keep history for")
        retentionPopUp.target = self
        retentionPopUp.action = #selector(selectRetention)
        clearHistoryButton.setAccessibilityLabel("Clear watch history")
        clearHistoryButton.target = self
        clearHistoryButton.action = #selector(clearWatchHistory)
        clearHistoryButton.hasDestructiveAction = true

        rail.list.spacing = 2
        railButtons = sections.map { makeButton($0) }
        rail.setRows(railButtons)
        content.list.spacing = 16
        content.list.edgeInsets = NSEdgeInsets(top: 28, left: 24, bottom: 28, right: 44)

        for view in [sidebar, divider, content] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(view)
        }
        for view in [searchField, rail, footerLine, aboutButton!] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            sidebar.addSubview(view)
        }
        let width = sidebar.widthAnchor.constraint(equalTo: root.widthAnchor, multiplier: 0.30)
        width.priority = .defaultHigh
        NSLayoutConstraint.activate([
            width, sidebar.widthAnchor.constraint(lessThanOrEqualToConstant: 282),
            sidebar.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            sidebar.topAnchor.constraint(equalTo: root.topAnchor),
            sidebar.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            divider.leadingAnchor.constraint(equalTo: sidebar.trailingAnchor),
            divider.topAnchor.constraint(equalTo: root.topAnchor),
            divider.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            divider.widthAnchor.constraint(equalToConstant: 1),
            content.leadingAnchor.constraint(equalTo: divider.trailingAnchor),
            content.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            content.topAnchor.constraint(equalTo: root.topAnchor),
            content.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            searchField.leadingAnchor.constraint(equalTo: sidebar.leadingAnchor, constant: 10),
            searchField.trailingAnchor.constraint(equalTo: sidebar.trailingAnchor, constant: -10),
            searchField.topAnchor.constraint(equalTo: sidebar.topAnchor, constant: 12),
            searchField.heightAnchor.constraint(equalToConstant: 30),
            rail.leadingAnchor.constraint(equalTo: searchField.leadingAnchor),
            rail.trailingAnchor.constraint(equalTo: searchField.trailingAnchor),
            rail.topAnchor.constraint(equalTo: searchField.bottomAnchor, constant: 8),
            rail.bottomAnchor.constraint(equalTo: footerLine.topAnchor, constant: -8),
            footerLine.leadingAnchor.constraint(equalTo: sidebar.leadingAnchor, constant: 19),
            footerLine.trailingAnchor.constraint(equalTo: sidebar.trailingAnchor, constant: -19),
            footerLine.bottomAnchor.constraint(equalTo: aboutButton.topAnchor, constant: -10),
            footerLine.heightAnchor.constraint(equalToConstant: 1),
            aboutButton.leadingAnchor.constraint(equalTo: searchField.leadingAnchor),
            aboutButton.trailingAnchor.constraint(equalTo: searchField.trailingAnchor),
            aboutButton.bottomAnchor.constraint(equalTo: sidebar.bottomAnchor, constant: -11)
        ])
    }

    func controlTextDidChange(_ notification: Notification) {
        guard notification.object as? NSSearchField === searchField else { return }
        updateSearch()
    }

    private func updateSearch() {
        let text = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { showPage(); return }
        let hits = search(text)
        aboutPane = nil
        playbackPane = nil
        subtitlesPane = nil
        audioPane = nil
        shortcutsPane = nil
        advancedPane = nil
        picturePane = nil
        videoPane = nil
        integrationPane = nil
        replayCachePane = nil
        karaokeServicePane = nil
        resultButtons = hits.map { hit in
            let label = hit.label == hit.destination.title ? hit.label : "\(hit.label) — \(hit.destination.title)"
            return makeButton(hit.destination, label: label)
        }
        let heading = label(hits.isEmpty ? "No matching settings" : "Search results", weight: .semibold)
        content.setRows([card([heading] + resultButtons.map { $0 as NSView })])
    }

    @objc private func openFirstSearchResult() {
        guard !searchField.stringValue.isEmpty else { showPage(); return }
        if let button = resultButtons.first { navigate(to: button.page) }
    }

    private func makeButton(_ destination: SettingsDestination, label: String? = nil) -> SettingsRailButton {
        let button = SettingsRailButton(destination: destination, label: label ?? destination.title)
        button.target = self
        button.action = #selector(openPage(_:))
        return button
    }

    @objc private func openPage(_ sender: SettingsRailButton) {
        navigate(to: sender.page)
    }

    func navigate(to page: SettingsPage) {
        selectedPage = page
        if searchField.currentEditor() != nil, !searchField.stringValue.isEmpty {
            _ = makeFirstResponder(nil)
        }
        searchField.stringValue = ""
        showPage()
    }

    private func showPage() {
        resultButtons = []
        for button in railButtons + [aboutButton!] {
            button.state = button.page == selectedPage ? .on : .off
            button.needsDisplay = true
        }
        guard let destination = destinations.first(where: { $0.id == selectedPage }) else { return }
        aboutPane = nil
        playbackPane = nil
        subtitlesPane = nil
        audioPane = nil
        shortcutsPane = nil
        picturePane = nil
        videoPane = nil
        integrationPane = nil
        replayCachePane = nil
        karaokeServicePane = nil
        if destination.available && selectedPage == .appearance {
            content.setRows([appearanceCard()])
        } else if destination.available && selectedPage == .playback {
            let pane = PlaybackSettingsPane(state: playbackState)
            pane.show(playbackState, problem: playbackProblem)
            pane.onUpdate = { [weak self] patch in self?.onUpdatePlayback?(patch) }
            playbackPane = pane
            content.setRows([pane])
        } else if destination.available && selectedPage == .subtitles {
            let pane = SubtitlesSettingsPane(view: subtitleSettings)
            pane.show(subtitleSettings, problem: subtitleProblem)
            pane.onUpdate = { [weak self] patch in self?.onUpdateSubtitles?(patch) }
            pane.onSelectPrimary = { [weak self] id in self?.onSelectPrimarySubtitle?(id) }
            pane.onSelectSecondary = { [weak self] id in self?.onSelectSecondarySubtitle?(id) }
            pane.onStepDelay = { [weak self] later in self?.onStepSubtitleDelay?(later) }
            pane.onResetDelay = { [weak self] in self?.onResetSubtitleDelay?() }
            pane.onAddSubtitle = { [weak self] in self?.onAddSubtitleFile?() }
            pane.onAttemptScribe = { [weak self] in self?.onAttemptScribe?() }
            pane.onAttemptOnlineSearch = { [weak self] in self?.onAttemptOnlineSearch?() }
            subtitlesPane = pane
            content.setRows([pane])
        } else if destination.available && selectedPage == .audio {
            let pane = AudioSettingsPane(view: .empty)
            pane.onCommand = { [weak self] command in self?.onAudioCommand?(command) }
            audioPane = pane
            content.setRows([pane])
            onShowAudio?()
        } else if destination.available && selectedPage == .shortcuts {
            let pane = ShortcutsSettingsPane(rows: shortcutRows)
            pane.onEdit = { [weak self] edit in self?.onEditShortcuts?(edit) }
            shortcutsPane = pane
            content.setRows([pane])
        } else if destination.available && selectedPage == .advanced {
            // A newly opened editor starts at the last saved text.
            let pane = AdvancedSettingsPane(settings: advancedSettings, problem: nil,
                                            useLegacyPresentationForVerification: useLegacyAdvancedPresentationForVerification)
            pane.onApply = { [weak self] text in self?.onApplyMpvConfig?(text) }
            advancedPane = pane
            content.setRows([pane])
        } else if destination.available && selectedPage == .video {
            let pane = VideoSettingsPane(view: screenshotSettings)
            pane.show(screenshotSettings, problem: screenshotProblem)
            pane.onSelectFormat = { [weak self] format in self?.onSelectScreenshotFormat?(format) }
            pane.onChooseDirectory = { [weak self] in self?.onChooseScreenshotDirectory?() }
            pane.onResetDirectory = { [weak self] in self?.onResetScreenshotDirectory?() }
            let picture = PictureSettingsPane()
            picture.show(pictureSettings, problem: pictureProblem)
            picture.onEdit = { [weak self] edit in self?.onEditVideo?(edit) }
            picture.geometryCommands = { [weak self] in self?.videoGeometryCommands() ?? [] }
            picture.onGeometryCommand = { [weak self] id in self?.onVideoGeometryCommand?(id) }
            picturePane = picture
            videoPane = pane
            content.setRows([picture, pane])
        } else if destination.available && selectedPage == .integration {
            let pane = IntegrationSettingsPane(status: integrationStatus)
            pane.show(integrationStatus, problem: integrationProblem)
            pane.onToggleUriScheme = { [weak self] enabled in self?.onToggleUriScheme?(enabled) }
            pane.onRefresh = { [weak self] in self?.onRefreshIntegration?() }
            pane.onCopyDiagnostics = { [weak self] in self?.onCopyIntegrationDiagnostics?() }
            integrationPane = pane

            let replayPane = ReplayCacheSettingsPane(view: replayCacheView)
            replayPane.show(replayCacheView, problem: replayCacheProblem)
            replayPane.onToggleEnabled = { [weak self] enabled in self?.onToggleReplayCache?(enabled) }
            replayPane.onSelectLimit = { [weak self] bytes in self?.onSelectReplayCacheLimit?(bytes) }
            replayPane.onCancelDownload = { [weak self] in self?.onCancelReplayCacheDownload?() }
            replayPane.onClearCache = { [weak self] in self?.onClearReplayCache?() }
            replayCachePane = replayPane

            let karaokePane = KaraokeServiceSettingsPane(view: karaokeServiceView)
            karaokePane.show(karaokeServiceView, problem: karaokeServiceProblem)
            karaokePane.onSave = { [weak self] url, token in self?.onSaveKaraokeService?(url, token) }
            karaokePane.onTest = { [weak self] url, token in self?.onTestKaraokeService?(url, token) }
            karaokeServicePane = karaokePane

            var rows: [NSView] = [pane]
            if let youTubeAccount {
                let youTubePane = YouTubeAccountPane(model: youTubeAccount)
                youTubeAccountPane = youTubePane
                rows.append(youTubePane)
            }
            rows += [replayPane, karaokePane, integrationCard()]
            content.setRows(rows)
        } else if destination.available && selectedPage == .updates, let updates {
            content.setRows([updatesCard(updates.view)])
        } else if destination.available && selectedPage == .about {
            let pane = AboutPane(diagnostics: aboutDiagnostics())
            aboutPane = pane
            content.setRows([pane])
        } else {
            content.setRows([card([
                label(destination.title, weight: .semibold),
                label("This section is unavailable in this version of OK Player.", muted: true)
            ])])
        }
    }

    func refreshUpdates() {
        if selectedPage == .updates && searchField.stringValue.isEmpty { showPage() }
    }

    func showShortcuts(_ rows: [ShortcutRow]) {
        shortcutRows = rows
        shortcutsPane?.show(rows)
    }

    private func updatesCard(_ updates: ZipUpdateView) -> NSView {
        let channel = NSSegmentedControl(labels: ["Beta", "Stable"], trackingMode: .selectOne,
                                         target: self, action: #selector(selectUpdateChannel(_:)))
        channel.setAccessibilityLabel("Update channel")
        channel.selectedSegment = updates.preferences.channel == .beta ? 0 : 1
        channel.isEnabled = updates.canCheck
        let check = NSButton(title: "Check for Updates", target: self, action: #selector(checkForUpdates))
        check.isEnabled = updates.canCheck
        let modes = ZipUpdateMode.allCases
        let mode = NSSegmentedControl(labels: modes.map(\.title), trackingMode: .selectOne,
                                      target: self, action: #selector(selectUpdateMode(_:)))
        mode.setAccessibilityLabel("Automatic updates")
        mode.selectedSegment = modes.firstIndex(of: updates.preferences.mode ?? .background) ?? 0
        mode.isEnabled = updates.canConfigure

        let identities = NSStackView(views: [
            updateRow("Current version", label("\(updates.version) · Build \(updates.build)")),
            updateRow("Install", label(updates.installKind)),
            updateRow("Update channel", NSStackView(views: [channel, NSView()])),
            updateRow("Automatic updates", NSStackView(views: [mode, NSView()])),
            updateRow("Update feed", label(updates.feedUrl?.absoluteString ?? "Unavailable", muted: true)),
            updateRow("Last checked", label(
                updates.lastCheck?.formatted(date: .abbreviated, time: .shortened) ?? "Never")),
        ])
        identities.orientation = .vertical
        identities.alignment = .leading
        identities.spacing = 8
        for row in identities.arrangedSubviews {
            row.widthAnchor.constraint(equalTo: identities.widthAnchor).isActive = true
        }

        var views: [NSView] = [
            label("Updates", weight: .semibold), identities,
            label(updates.modeDescription, muted: true),
            label(updates.message, weight: .medium),
        ]
        if let offer = updates.offer {
            views.append(label("Available version \(offer.version) · Build \(offer.build)"))
        }
        if let guidance = updates.installGuidance, !updates.canDownload, !updates.canRestart {
            views.append(label(guidance, muted: true))
        }

        let releases = NSButton(title: "Open Releases", target: self, action: #selector(openUpdateReleases))
        releases.isEnabled = updates.releasesUrl != nil
        let checkActions = NSStackView(views: [check, releases, NSView()])
        checkActions.spacing = 8
        views.append(checkActions)
        if updates.canRestart {
            let restart = NSButton(title: "Restart Now", target: self, action: #selector(restartIntoUpdate))
            let restartActions = NSStackView(views: [restart, NSView()])
            restartActions.spacing = 8
            views.append(restartActions)
        } else if updates.downloadUrl != nil {
            var actions = [NSButton(title: "Open Download", target: self, action: #selector(openUpdateDownload))]
            if updates.canSkip {
                actions.append(NSButton(title: "Skip This Build", target: self, action: #selector(skipUpdate)))
            }
            if updates.canDownload {
                actions.insert(NSButton(title: updates.skipped ? "Download Anyway" : "Download Update",
                                        target: self, action: #selector(downloadUpdate)), at: 0)
            }
            let offerActions = NSStackView(views: actions.map { $0 as NSView } + [NSView()])
            offerActions.spacing = 8
            views.append(offerActions)
        }
        return card(views)
    }

    private func updateRow(_ title: String, _ value: NSView) -> NSStackView {
        let name = label(title, muted: true)
        name.widthAnchor.constraint(equalToConstant: 108).isActive = true
        let row = NSStackView(views: [name, value])
        row.alignment = .top
        row.spacing = 10
        return row
    }

    @objc private func selectUpdateChannel(_ sender: NSSegmentedControl) {
        updates?.choose(sender.selectedSegment == 0 ? .beta : .stable)
    }

    @objc private func checkForUpdates() { updates?.check() }
    @objc private func selectUpdateMode(_ sender: NSSegmentedControl) {
        let modes = ZipUpdateMode.allCases
        if modes.indices.contains(sender.selectedSegment) { updates?.setMode(modes[sender.selectedSegment]) }
    }
    @objc private func downloadUpdate() { updates?.download() }
    @objc private func restartIntoUpdate() { updates?.restart() }
    @objc private func skipUpdate() { updates?.skip() }

    @objc private func openUpdateDownload() {
        if let url = updates?.view.downloadUrl { openUpdateURL(url) }
    }

    @objc private func openUpdateReleases() {
        if let url = updates?.view.releasesUrl { openUpdateURL(url) }
    }

    func showTheme(_ theme: AppearanceTheme, problem: String?) {
        shownTheme = theme
        saveProblem = problem
        updateThemeControls()
    }

    func showPlayback(_ state: PlaybackSettingsState, problem: String?) {
        playbackState = state
        playbackProblem = problem
        playbackPane?.show(state, problem: problem)
    }

    func showSubtitles(_ view: SubtitleSettingsView, problem: String?) {
        subtitleSettings = view
        subtitleProblem = problem
        subtitlesPane?.show(view, problem: problem)
    }

    func showSubtitlesFeedback(_ message: String?) {
        subtitlesPane?.showFeedback(message)
    }

    func showAdvancedSettings(_ view: AdvancedSettingsView?, problem: String?) {
        advancedSettings = view
        advancedPane?.show(view, problem: problem)
    }

    func showVideoSettings(_ view: VideoSettingsView?, problem: String?) {
        pictureSettings = view
        pictureProblem = problem
        picturePane?.show(view, problem: problem)
    }

    func showScreenshots(_ view: ScreenshotSettingsView, problem: String?) {
        screenshotSettings = view
        screenshotProblem = problem
        videoPane?.show(view, problem: problem)
    }

    func showScreenshotsFeedback(_ message: String?) {
        videoPane?.showFeedback(message)
    }

    func showIntegration(_ status: IntegrationStatusView, problem: String?) {
        integrationStatus = status
        integrationProblem = problem
        integrationPane?.show(status, problem: problem)
    }

    func showIntegrationFeedback(_ message: String?) {
        integrationPane?.showFeedback(message)
    }

    func showReplayCache(_ view: ReplayCacheView, problem: String?) {
        replayCacheView = view
        replayCacheProblem = problem
        replayCachePane?.show(view, problem: problem)
    }

    func showReplayCacheFeedback(_ message: String?) {
        replayCachePane?.showFeedback(message)
    }

    func showKaraokeService(_ view: KaraokeServiceSnapshot, problem: String?) {
        karaokeServiceView = view
        karaokeServiceProblem = problem
        karaokeServicePane?.show(view, problem: problem)
    }

    private func updateThemeControls() {
        switch shownTheme {
        case .light: themeControl.selectedSegment = 0
        case .auto: themeControl.selectedSegment = 1
        case .dark: themeControl.selectedSegment = -1
        }
        themeNote.stringValue = shownTheme == .dark
            ? "Dark is set in your existing profile. Auto follows macOS appearance."
            : "Auto follows macOS appearance."
        problem.stringValue = saveProblem ?? ""
        problem.isHidden = saveProblem == nil
    }

    @objc private func selectTheme() {
        guard themeControl.selectedSegment >= 0 else { return }
        onSelectTheme?(themeControl.selectedSegment == 0 ? .light : .auto)
    }

    func showPrivacy(privateSession: Bool, retention: HistoryRetention, options: [HistoryRetentionOption],
                     entryCount: UInt64, problem: String?) {
        shownPrivateSession = privateSession
        shownRetention = retention
        shownRetentionOptions = options.isEmpty ? HistoryRetention.defaultOptions : options
        shownHistoryEntryCount = entryCount
        privacyProblem = problem
        updatePrivacyControls()
    }

    private func updatePrivacyControls() {
        privateSessionSwitch.state = shownPrivateSession ? .on : .off
        retentionPopUp.removeAllItems()
        for option in shownRetentionOptions {
            retentionPopUp.addItem(withTitle: option.label)
            retentionPopUp.lastItem?.representedObject = option.retention.rawValue
        }
        if let index = shownRetentionOptions.firstIndex(where: { $0.retention == shownRetention }) {
            retentionPopUp.selectItem(at: index)
        }
        let countText = switch shownHistoryEntryCount {
        case 0: "No saved items. Removes resume positions, Continue Watching entries, bookmarks and added chapters."
        case 1: "1 saved item. Removes resume positions, Continue Watching entries, bookmarks and added chapters."
        default: "\(shownHistoryEntryCount) saved items. Removes resume positions, Continue Watching entries, bookmarks and added chapters."
        }
        historyCountNote.stringValue = countText
        privacyProblemLabel.stringValue = privacyProblem ?? ""
        privacyProblemLabel.isHidden = privacyProblem == nil
    }

    @objc private func togglePrivateSession() {
        onTogglePrivateSession?(privateSessionSwitch.state == .on)
    }

    @objc private func selectRetention() {
        guard let raw = retentionPopUp.selectedItem?.representedObject as? String,
              let choice = HistoryRetention(rawValue: raw) else { return }
        onSelectRetention?(choice)
    }

    @objc private func clearWatchHistory() {
        onClearHistory?()
    }

    private func integrationCard() -> NSView {
        let title = label("Privacy", size: 11, weight: .semibold, muted: true)
        let intro = label("Keep track of what you’ve watched and where you left off. Turn on Private session when you don’t want anything saved.",
                          muted: true)
        let privateTitle = label("Private session")
        let privateNote = label("Pause recording for this session only. Turns off automatically when OK Player restarts.",
                                muted: true)
        let privateText = NSStackView(views: [privateTitle, privateNote])
        privateText.orientation = .vertical
        privateText.alignment = .leading
        privateText.spacing = 2
        privateText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let privateRow = NSStackView(views: [privateText, NSView(), privateSessionSwitch])
        privateRow.alignment = .centerY

        let retentionTitle = label("Keep history for")
        let retentionNote = label("Older entries are removed automatically when you lower this limit or reopen OK Player.",
                                  muted: true)
        let retentionText = NSStackView(views: [retentionTitle, retentionNote])
        retentionText.orientation = .vertical
        retentionText.alignment = .leading
        retentionText.spacing = 2
        retentionText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        retentionPopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 124).isActive = true
        let retentionRow = NSStackView(views: [retentionText, NSView(), retentionPopUp])
        retentionRow.alignment = .centerY

        let clearTitle = label("Watch history")
        historyCountNote.font = .systemFont(ofSize: 12)
        historyCountNote.textColor = PaletteRole.textMuted.color
        let clearText = NSStackView(views: [clearTitle, historyCountNote])
        clearText.orientation = .vertical
        clearText.alignment = .leading
        clearText.spacing = 2
        clearText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let clearRow = NSStackView(views: [clearText, NSView(), clearHistoryButton])
        clearRow.alignment = .centerY

        privacyProblemLabel.font = .systemFont(ofSize: 12)
        privacyProblemLabel.textColor = PaletteRole.danger.color
        updatePrivacyControls()
        return card([title, intro, privateRow, retentionRow, clearRow, privacyProblemLabel])
    }

    private func appearanceCard() -> NSView {
        let title = label("Appearance", size: 11, weight: .semibold, muted: true)
        let themeTitle = label("App theme", muted: true)
        themeNote.font = .systemFont(ofSize: 12)
        themeNote.textColor = PaletteRole.textMuted.color
        problem.font = .systemFont(ofSize: 12)
        problem.textColor = PaletteRole.danger.color
        let notes = NSStackView(views: [themeTitle, themeNote, problem])
        notes.orientation = .vertical
        notes.alignment = .leading
        notes.spacing = 2
        notes.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let theme = NSStackView(views: [notes, NSView(), themeControl])
        theme.alignment = .centerY
        let details = [
            ("Player surface", "Dark video plane"),
            ("Window chrome", "Native window controls"),
            ("Fullscreen caption", "Hidden"),
            ("Accent", "BeFeast blue"),
        ].map { name, value -> NSView in
            let name = label(name, muted: true)
            name.widthAnchor.constraint(equalToConstant: 112).isActive = true
            let value = label(value)
            value.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
            let row = NSStackView(views: [name, value, NSView()])
            row.spacing = 0
            row.heightAnchor.constraint(greaterThanOrEqualToConstant: 26).isActive = true
            return row
        }
        updateThemeControls()
        return card([title, theme] + details)
    }

    private func label(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                       muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: size, weight: weight)
        label.textColor = (muted ? PaletteRole.textMuted : .text).color
        return label
    }

    private func card(_ rows: [NSView]) -> NSView {
        let panel = PalettePanel(radius: 8)
        let stack = NSStackView(views: rows)
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 18
        stack.edgeInsets = NSEdgeInsets(top: 14, left: 17, bottom: 18, right: 17)
        panel.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: panel.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: panel.trailingAnchor),
            stack.topAnchor.constraint(equalTo: panel.topAnchor),
            stack.bottomAnchor.constraint(equalTo: panel.bottomAnchor)
        ])
        for row in rows {
            row.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -34).isActive = true
        }
        return panel
    }
}
