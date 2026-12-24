import AppKit

final class SettingsWindow: NSWindow, NSSearchFieldDelegate, NSWindowDelegate {
    let searchField = NSSearchField()
    let themeControl = SettingsThemePicker(namedThemes: Riviera.enabled)
    let privateSessionSwitch = NSSwitch()
    let retentionPopUp = NSPopUpButton(frame: .zero, pullsDown: false)
    let clearHistoryButton = NSButton(title: "Clear Watch History…", target: nil, action: nil)
    let content = SettingsScrollView()
    private let rail = SettingsScrollView()
    private let pageTitle = SettingsStyle.heading("", size: 23)
    private(set) lazy var sectionsButton = SettingsSections(scroll: content)
    private let problem = NSTextField(wrappingLabelWithString: "")
    private let themeNote = NSTextField(wrappingLabelWithString: "")
    private weak var appearancePreview: SettingsScene?
    private let appearanceDefaults: UserDefaults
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
    /// The mpv.conf editor. With an unsaved edit it lives on behind the search results.
    private(set) var advancedPane: AdvancedSettingsPane?
    var hasUnsavedEdit: Bool { advancedPane?.hasUnsavedEdit == true }
    /// The question about an unsaved edit, while it is open.
    private(set) var unsavedAlert: NSAlert?
    /// What the viewer asked for last and gets after the question.
    private var leaving: (() -> Void)?
    /// A test can answer the question in place of the sheet.
    var answerUnsaved: ((NSAlert, @escaping (NSApplication.ModalResponse) -> Void) -> Void)?
    private(set) var picturePane: PictureSettingsPane?
    private(set) var videoPane: VideoSettingsPane?
    private(set) var integrationStatus: IntegrationStatusView = .empty
    private(set) var integrationPane: IntegrationSettingsPane?
    /// The YouTube sign-in card under Integration; `nil` without a model.
    var youTubeAccount: YouTubeAccountModel?
    private(set) var youTubeAccountPane: YouTubeAccountPane?
    var jellyfinLibrary: JellyfinLibrary?
    private(set) var jellyfinPane: JellyfinSettingsPane?
    var remoteControl: RemoteControl?
    private(set) var remotePane: RemoteSettingsPane?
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
    var onOpenSubtitleServices: (() -> Void)?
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
    var testBuild = TestBuild()
    var openUpdateURL: (URL) -> Void = { NSWorkspace.shared.open($0) }

    init(state: SettingsState, playback: PlaybackSettingsState = .default, appearanceDefaults: UserDefaults = .standard) {
        self.appearanceDefaults = appearanceDefaults
        shownTheme = state.theme
        playbackState = playback
        destinations = state.sections + [state.about]
        super.init(contentRect: NSRect(x: 0, y: 0, width: 840, height: 570),
                   styleMask: [.titled, .closable, .miniaturizable, .resizable],
                   backing: .buffered, defer: false)
        title = "Settings"
        isReleasedWhenClosed = false
        // Opened over a fullscreen player, Settings joins the player's Space
        // instead of switching the display back to the desktop (#1011).
        collectionBehavior.formUnion([.moveToActiveSpace, .fullScreenAuxiliary])
        contentMinSize = NSSize(width: 620, height: 450)
        backgroundColor = SettingsStyle.canvas
        titlebarAppearsTransparent = true
        titlebarSeparatorStyle = .none
        delegate = self
        build(sections: state.sections, about: state.about)
        navigate(to: .appearance)
    }

    required init?(coder: NSCoder) { fatalError("Use init(state:)") }

    override func close() {
        shortcutsPane?.cancelRecording()
        super.close()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard hasUnsavedEdit else { return true }
        leaveEditor { [weak self] in self?.close() }
        return false
    }

    /// Do what would lose an unsaved mpv.conf edit, after the viewer decided about the
    /// edit. Cancel, or a configuration that is refused, keeps the edit and does nothing.
    func leaveEditor(_ leave: @escaping () -> Void) {
        guard hasUnsavedEdit else { leave(); return }
        // The click on another page has already lit its button.
        showSelection()
        // Quit works while the question of another page is open.
        leaving = leave
        guard unsavedAlert == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Save changes to mpv.conf?"
        alert.addButton(withTitle: "Save")
        alert.addButton(withTitle: "Don't Save").hasDestructiveAction = true
        alert.addButton(withTitle: "Cancel")
        unsavedAlert = alert
        if let answerUnsaved {
            answerUnsaved(alert) { [weak self] response in self?.finishLeaving(response) }
        } else {
            alert.beginSheetModal(for: self) { [weak self] response in self?.finishLeaving(response) }
        }
    }

    private func finishLeaving(_ response: NSApplication.ModalResponse) {
        let leave = leaving
        leaving = nil
        unsavedAlert = nil
        switch response {
        case .alertFirstButtonReturn:
            guard advancedPane?.save() == true else {
                // The editor says what is wrong. The search may cover it.
                if advancedPane?.window == nil { turn(to: .advanced) }
                return
            }
        case .alertSecondButtonReturn:
            advancedPane?.discardEdit()
        default:
            return
        }
        leave?()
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
        let root = PalettePanel(fill: SettingsStyle.canvas, border: .clear, radius: 0)
        contentView = root
        let sidebar = NSVisualEffectView()
        sidebar.material = .sidebar
        sidebar.blendingMode = .behindWindow
        sidebar.state = .followsWindowActiveState
        sidebar.wantsLayer = true
        sidebar.layer?.cornerRadius = 17
        sidebar.layer?.cornerCurve = .continuous
        sidebar.layer?.masksToBounds = true
        let footerLine = SettingsStyle.divider()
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
        for button in railButtons where button.page == .audio || button.page == .integration {
            rail.list.setCustomSpacing(10, after: button)
        }
        content.list.spacing = 16
        content.list.edgeInsets = NSEdgeInsets(top: 8, left: 22, bottom: 22, right: 22)

        for view in [sidebar, pageTitle, sectionsButton, content] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(view)
        }
        for view in [searchField, rail, footerLine, aboutButton!] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            sidebar.addSubview(view)
        }
        // A proportional sidebar with a lower bound can make AppKit enlarge
        // the window when the user asks for its minimum content size.
        NSLayoutConstraint.activate([
            sidebar.widthAnchor.constraint(equalToConstant: 180),
            sidebar.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 8),
            sidebar.topAnchor.constraint(equalTo: root.topAnchor, constant: 4),
            sidebar.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -5),
            content.leadingAnchor.constraint(equalTo: sidebar.trailingAnchor),
            content.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            pageTitle.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 22),
            pageTitle.topAnchor.constraint(equalTo: root.topAnchor, constant: 13),
            sectionsButton.centerYAnchor.constraint(equalTo: pageTitle.centerYAnchor),
            sectionsButton.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -22),
            content.topAnchor.constraint(equalTo: pageTitle.bottomAnchor, constant: 10),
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
            aboutButton.leadingAnchor.constraint(equalTo: searchField.leadingAnchor),
            aboutButton.trailingAnchor.constraint(equalTo: searchField.trailingAnchor),
            aboutButton.bottomAnchor.constraint(equalTo: sidebar.bottomAnchor, constant: -6)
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
        sectionsButton.show([])
        aboutPane = nil
        playbackPane = nil
        subtitlesPane = nil
        audioPane = nil
        shortcutsPane = nil
        if !hasUnsavedEdit { advancedPane = nil }
        picturePane = nil
        videoPane = nil
        integrationPane = nil
        jellyfinPane = nil
        remotePane = nil
        replayCachePane = nil
        karaokeServicePane = nil
        resultButtons = hits.map { hit in
            let label = hit.label == hit.destination.title ? hit.label : "\(hit.label) — \(hit.destination.title)"
            return makeButton(hit.destination, label: label)
        }
        pageTitle.stringValue = hits.isEmpty ? "No matching settings" : "Search results"
        if hits.isEmpty {
            let hint = label("Try a setting such as volume, language or history.", muted: true)
            content.setRows([hint])
        } else {
            content.setRows([SettingsStyle.form(resultButtons, spacing: 4)])
        }
    }

    @objc private func openFirstSearchResult() {
        guard !searchField.stringValue.isEmpty else { showPage(); return }
        if let button = resultButtons.first { openPage(button) }
    }

    private func makeButton(_ destination: SettingsDestination, label: String? = nil) -> SettingsRailButton {
        let button = SettingsRailButton(destination: destination, label: label ?? destination.title)
        button.target = self
        button.action = #selector(openPage(_:))
        return button
    }

    @objc private func openPage(_ sender: SettingsRailButton) {
        let label = sender.page == .integration ? sender.title : ""
        navigate(to: sender.page) { [weak self] in
            guard let self else { return }
            let card: NSView? = label.hasPrefix("Jellyfin · ") ? jellyfinPane
                : label.hasPrefix("Remote control · ") ? remotePane : nil
            if let card {
                contentView?.layoutSubtreeIfNeeded()
                sectionsButton.reveal(card)
            }
        }
    }

    func navigate(to page: SettingsPage) { navigate(to: page) {} }

    /// Advanced shows the editor with its edit again; any other page takes its place.
    private func navigate(to page: SettingsPage, then shown: @escaping () -> Void) {
        let leave: () -> Void = { [weak self] in
            self?.turn(to: page)
            shown()
        }
        if page == .advanced { leave() } else { leaveEditor(leave) }
    }

    private func turn(to page: SettingsPage) {
        selectedPage = page
        if searchField.currentEditor() != nil, !searchField.stringValue.isEmpty {
            _ = makeFirstResponder(nil)
        }
        searchField.stringValue = ""
        showPage()
    }

    private func showSelection() {
        for button in railButtons + [aboutButton!] {
            button.state = button.page == selectedPage ? .on : .off
            button.needsDisplay = true
        }
        for button in resultButtons { button.state = .off }
    }

    private func showPage() {
        resultButtons = []
        sectionsButton.show([])
        showSelection()
        guard let destination = destinations.first(where: { $0.id == selectedPage }) else { return }
        pageTitle.stringValue = destination.title
        let edited = hasUnsavedEdit ? advancedPane : nil
        aboutPane = nil
        playbackPane = nil
        subtitlesPane = nil
        audioPane = nil
        shortcutsPane = nil
        advancedPane = nil
        picturePane = nil
        videoPane = nil
        integrationPane = nil
        jellyfinPane = nil
        remotePane = nil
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
            pane.onOpenSubtitleServices = { [weak self] in self?.onOpenSubtitleServices?() }
            subtitlesPane = pane
            content.setRows([pane])
            sectionsButton.show(pane.sections)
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
            // An unsaved edit comes back as it was left. A newly opened editor
            // starts at the last saved text.
            let pane = edited
                ?? AdvancedSettingsPane(settings: advancedSettings, problem: nil,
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
            sectionsButton.show([("Picture", picture), ("Screenshots", pane)])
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

            var sections: [(String, NSView)] = [("System", pane)]
            if let jellyfinLibrary {
                let card = JellyfinSettingsPane(library: jellyfinLibrary)
                jellyfinPane = card
                sections.append(("Jellyfin", card))
            }
            if let youTubeAccount {
                let youTubePane = YouTubeAccountPane(model: youTubeAccount)
                youTubeAccountPane = youTubePane
                sections.append(("YouTube", youTubePane))
            }
            if let remoteControl {
                let card = RemoteSettingsPane(remote: remoteControl)
                remotePane = card
                sections.append(("Remote Control", card))
            }
            sections += [("Replay Cache", replayPane), ("Karaoke", karaokePane), ("Privacy", integrationCard())]
            content.setRows(sections.map { $0.1 })
            sectionsButton.show(sections)
        } else if destination.available && selectedPage == .updates, let updates {
            content.setRows(updateSections(updates.view))
        } else if destination.available && selectedPage == .about {
            let pane = AboutPane(diagnostics: aboutDiagnostics())
            aboutPane = pane
            content.setRows([pane])
            sectionsButton.show([("App", pane), ("Engine", pane.cards[1]), ("Host", pane.cards[2])])
        } else {
            content.setRows([SettingsStyle.form([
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

    private func updateSections(_ updates: ZipUpdateView) -> [NSView] {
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

        let current = label("\(updates.version) · Build \(updates.build)", weight: .medium)
        let install = label(updates.installKind, muted: true)
        let policy = SettingsStyle.form([
            SettingsStyle.row([label("Update channel")], control: channel),
            SettingsStyle.row([label("Automatic updates"), label(updates.modeDescription, muted: true)], control: mode),
        ])
        let details = SettingsStyle.form([
            updateRow("Last checked", label(
                updates.lastCheck?.formatted(date: .abbreviated, time: .shortened) ?? "Never")),
            updateRow("Update feed", label(updates.feedUrl?.absoluteString ?? "Unavailable", muted: true)),
        ])
        let status = label(updates.message, size: 15, weight: .semibold)
        if updates.problem != nil { status.textColor = .systemRed }
        let identity = SettingsStyle.row([current, install], control: check)
        let test = testBuild.map { [TestBuildMark($0, centered: false)] } ?? []
        var views: [NSView] = [identity] + test + [SettingsStyle.divider(), status]
        if let offer = updates.offer {
            views.append(label("Available version \(offer.version) · Build \(offer.build)"))
        }
        if let guidance = updates.installGuidance, !updates.canDownload, !updates.canRestart {
            views.append(label(guidance, muted: true))
        }

        let releases = NSButton(title: "Open Releases", target: self, action: #selector(openUpdateReleases))
        releases.isEnabled = updates.releasesUrl != nil
        releases.bezelStyle = .inline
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
            if updates.canDownload, let first = actions.first {
                views.append(NSStackView(views: [first, NSView()]))
                actions.removeFirst()
            }
            let offerActions = NSStackView(views: actions.map { $0 as NSView } + [NSView()])
            offerActions.spacing = 8
            views.append(offerActions)
        }
        return [SettingsStyle.form(views, spacing: 11), policy, details, NSStackView(views: [releases, NSView()])]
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
        themeControl.show(shownTheme, azure: appearanceDefaults.bool(forKey: Riviera.azureKey))
        appearancePreview?.azure = themeControl.azure
        let light = AppearanceTheme.light.paletteName(azure: themeControl.azure)
        themeNote.stringValue = themeControl.namedThemes
            ? "Auto follows your Mac with \(light) in light mode and Scope in dark mode."
            : "Auto follows your Mac. Playback controls stay dark over video."
        problem.stringValue = saveProblem ?? ""
        problem.isHidden = saveProblem == nil
    }

    @objc private func selectTheme() {
        onSelectTheme?(themeControl.selection)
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
        case 0: "No saved items. Removes resume positions, Continue Watching entries, bookmarks, added chapters and YouTube viewed marks."
        case 1: "1 saved item. Removes resume positions, Continue Watching entries, bookmarks, added chapters and YouTube viewed marks."
        default: "\(shownHistoryEntryCount) saved items. Removes resume positions, Continue Watching entries, bookmarks, added chapters and YouTube viewed marks."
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
        let title = SettingsStyle.heading("Privacy")
        let privateRow = SettingsStyle.row([
            label("Private session"),
            label("Pause history until you quit OK Player.", muted: true)
        ], control: privateSessionSwitch)

        retentionPopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 124).isActive = true
        let retentionRow = SettingsStyle.row([
            label("Keep history for"),
            label("Older entries are removed when you shorten the period or reopen OK Player.", muted: true)
        ], control: retentionPopUp)

        historyCountNote.font = .systemFont(ofSize: 12)
        historyCountNote.textColor = .secondaryLabelColor
        let clearRow = SettingsStyle.row([label("Watch history"), historyCountNote], control: clearHistoryButton)

        privacyProblemLabel.font = .systemFont(ofSize: 12)
        privacyProblemLabel.textColor = PaletteRole.danger.color
        updatePrivacyControls()
        return SettingsStyle.form([title, privateRow, retentionRow, clearRow, privacyProblemLabel])
    }

    private func appearanceCard() -> NSView {
        themeNote.font = .systemFont(ofSize: 12)
        themeNote.textColor = .secondaryLabelColor
        problem.font = .systemFont(ofSize: 12)
        problem.textColor = PaletteRole.danger.color
        let theme: NSStackView
        if themeControl.namedThemes {
            theme = NSStackView(views: [themeControl, themeNote])
            theme.orientation = .vertical
            theme.alignment = .centerX
            theme.spacing = 8
            themeNote.alignment = .center
            themeNote.widthAnchor.constraint(equalTo: theme.widthAnchor).isActive = true
        } else {
            theme = SettingsStyle.row([SettingsStyle.heading("App theme"), themeNote], control: themeControl)
        }
        let scene = SettingsScene()
        scene.setAccessibilityElement(true)
        scene.setAccessibilityRole(.image)
        scene.setAccessibilityLabel("Player appearance preview")
        scene.showsPalette = themeControl.namedThemes
        appearancePreview = scene
        updateThemeControls()
        let preferred = scene.heightAnchor.constraint(equalTo: scene.widthAnchor, multiplier: 0.46)
        preferred.priority = .defaultHigh
        NSLayoutConstraint.activate([preferred, scene.heightAnchor.constraint(lessThanOrEqualToConstant: 268)])
        return SettingsStyle.form([scene, theme, problem], spacing: 18)
    }

    private func label(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                       muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: muted ? size : max(13, size), weight: weight)
        label.textColor = muted ? .secondaryLabelColor : .labelColor
        return label
    }

}
