import AppKit

extension SessionConfig {
    static let previewID = "uk.oklabs.ok-player.unified-preview"
    static var isPreview: Bool { Bundle.main.bundleIdentifier == previewID }

    /// The app's own session: per-user directories named after the bundle id, as
    /// the core's `AppIdentity::macos` does, the session's engine defaults, and the
    /// registry commands the shell carries out (`PlayerCommands.shellCommands`).
    static func forApp(shellCommands: [String] = []) -> SessionConfig {
        let files = FileManager.default
        let bundleID = isPreview ? previewID : "uk.oklabs.ok-player"
        let support = files.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent(bundleID)
        let caches = files.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent(bundleID)
        if !isPreview, let fixture = PlayerUpdates.restartedFixture {
            return SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos),
                                 dataDir: fixture.appendingPathComponent("data").path,
                                 configDir: fixture.appendingPathComponent("config").path,
                                 cacheDir: fixture.appendingPathComponent("cache").path, shellCommands: shellCommands)
        }
        return SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos),
                             dataDir: support.path, configDir: support.path, cacheDir: caches.path,
                             shellCommands: shellCommands)
    }
}

final class PlayerApp: NSObject, NSApplicationDelegate, NSWindowDelegate {
    var window: NSWindow!
    var windowBehaviour: PlayerWindowController?
    var video: VideoView?
    let status = NSTextField(labelWithString: "Open a video to begin")
    /// The Open button and the status line, centred over the video while nothing plays.
    let prompt = NSStackView()
    /// The floating transport controls over the video.
    let osc = TransportOverlay()
    let skipIntro = SkipIntroLayer()
    let miniPlayer = MiniPlayer()
    let music = CompactMusic()
    let youTubeChannel = YouTubeChannelLookup()
    /// Local sidecar lyrics view and session sync (Lyrics/).
    let lyrics = LyricsController()
    /// On-demand karaoke button, status strip and session sync (Karaoke/).
    let karaoke = KaraokeController()
    /// Loading, buffering and failure states over the video, and the toast.
    let statusLayer = StatusLayer()
    /// The Up Next side panel and its button on the controls.
    let upNext = UpNextController()
    /// Audio and subtitle popovers, the subtitle file panel, the delay and size keys.
    let tracks = TrackControls()
    /// Clean/subtitled screenshots and clipboard frame copy (Screenshots/).
    let screenshots = ScreenshotController()
    /// Asynchronous Save Video presenter (SaveVideo/).
    let saveVideo = SaveVideoController()
    /// The player's own YouTube web views for the bot-wall recovery (#1117).
    lazy var youTubeAccess = YouTubeAccessController(web: YouTubeWebAccess())
    var client: SessionClient?
    /// Where opened, dropped and Finder-opened files go (Open/).
    let openRouter = OpenRouter()
    var receivedOpenEvent = false
    var usesQueueResume = false
    /// Arrival-ordered `ok-player://` Launch Services and companion CLI handoff router.
    let handoffRouter = HandoffRouter()
    /// Validated Finder reveal helper (`File > Open File Location` and History reveal).
    var fileReveal = FileReveal()
    /// Live macOS platform integration probe for Settings → Integration.
    var integrationProbe = MacIntegrationProbe()
    /// Count of times a handoff requested bringing the player window forward.
    private(set) var windowPresentCount = 0
    let smoke = CommandLine.arguments.contains("--smoke-test")
    let snapshotDirectory = CommandLine.arguments.first { $0.hasPrefix("--snapshot-dir=") }
        .map { String($0.dropFirst("--snapshot-dir=".count)) }
    var smokeRun: SmokeRun?
    let verification = VerificationOptions.launch
    /// Now Playing, remote commands, display sleep, recent documents, Dock menu.
    lazy var system: SystemIntegration = SystemIntegration(
        session: { [weak self] command in
            self?.client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        },
        open: { [weak self] path in self?.play(path) })
    /// Next and previous item for the remote commands and the Dock menu.
    lazy var playlist: SessionPlaylist = SessionPlaylist { [weak self] command in
        self?.client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
    }
    let navigation = PlayerNavigation()
    let browser = BrowserLayout()
    /// The Continue and History pages remain mounted in the player window.
    lazy var history: HistoryIntegration = HistoryIntegration(app: self)
    var localCatalog: LocalCatalog?
    lazy var jellyfinLibrary = JellyfinLibrary()
    @MainActor lazy var jellyfinSubtitleFiles = JellyfinSubtitleFiles()
    @MainActor lazy var jellyfinSubtitlePreloader = JellyfinSubtitlePreloader()
    @MainActor lazy var jellyfinSubtitleListing = JellyfinSubtitleListing()
    @MainActor lazy var jellyfinSubtitleMemory = JellyfinSubtitleMemory()
    @MainActor lazy var jellyfinStoredSubtitles =
        JellyfinStoredSubtitles(store: JellyfinSubtitleMemory.store(of: jellyfinSubtitleMemory))
    @MainActor lazy var scribeJobs: ScribeJobs = {
        let directory = SessionConfig.forApp().configDir
        let jobs = ScribeJobs(directory: directory)
        jobs.route = { ScribeRoute.load(from: URL(fileURLWithPath: directory, isDirectory: true)) }
        jobs.privateSession = { [weak self] in self?.client?.store.privateSession ?? true }
        jobs.video = { [weak self] in
            guard let snapshot = self?.client?.store.snapshot,
                  snapshot.status == .playing || snapshot.status == .paused,
                  let source = snapshot.source, source.isYouTubeVideoPage else { return nil }
            return source.location
        }
        jobs.attach = { [weak self] url in
            guard case .accepted? = self?.tracks.addSubtitle(url) else { return false }
            return true
        }
        jobs.tell = { [weak self] in self?.statusLayer.show(toast: $0, dwell: Toast.sentenceDwell) }
        return jobs
    }()
    /// The commands now sent are the memory's own, not the viewer's.
    var restoringSubtitles = false
    @MainActor lazy var focus = FocusOverlay()
    @MainActor var focusLocation: String?
    @MainActor var focusButton: NSButton?
    @MainActor var focusDwell: HoverDwell?
    var powerWatch: PowerWatch?
    @MainActor var focusHovered: Date?
    @MainActor var checkedFocusSource: MediaSource?
    @MainActor var localFocusMovie: Data?
    var jellyfinHost: NSView?
    var validatePictureSearch: (() -> Void)?
    private var sceneSelection: SceneSelection?
    lazy var companionSpace = CompanionSpace(commands: commands)
    var companionSpaceMonitor: Any?
    /// The registry commands of the menu bar and the window keys (Menu/).
    let commands = PlayerCommands()
    /// The server for paired phones (Remote/). Off until Settings turns it on.
    let remote = RemoteControl()
    /// The picture Now Playing shows for the open item.
    var remoteItemArtwork: (source: MediaSource, image: CGImage)?
    /// What a phone chose, until it plays.
    var phoneStart: MediaSource?
    /// Off in tests, which never put a window on screen.
    var remotePresentsWindows = true
    lazy var settings = PlayerSettings(updateDefaults: verification == nil && !smoke ? .standard : nil)
    var feedback: FeedbackPanel?
    var openURLPanel: OpenURLPanel?
    var goToTimePanel: GoToTimePanel?
    var clipExportPanel: ClipExportPanel?
    var mediaInformationPanel: MediaInformationPanel?
    /// The presentation-cadence log, when `OKP_CADENCE_LOG` asks for one (#1000).
    var cadenceProbe: PlaybackCadenceProbe?
    lazy var commandPopover = CommandPopover(commands: commands)
    lazy var inputRouter = PlayerInputRouter(commands: commands, context: commandPopover)
    var menuBar: MenuBar?
    lazy var pinItem = windowMenuItem("Always on Top", action: #selector(togglePlayerPin), key: "")
    /// Key presses the window received; each one counts as activity for the transport controls.
    private(set) var keyPresses = 0
    var shuttingDown = false
    private(set) var quitReason = QuitReason()
    private var powerOffWatch: NSObjectProtocol?
    var closing = false
    private var waitingForViewing = false
    private var posterTurn = PosterTurn()
    private var posterFilm: String?

    /// Whether live macOS Now Playing / MPRemoteCommandCenter / display sleep integration is active.
    var shouldRunSystemIntegration: Bool {
        if SessionConfig.isPreview || verification?.control == "system_media_controls_disabled" { return false }
        guard let verification else { return true }
        return verification.scenarioID == "system-media-controls"
            || verification.scenarioID == "integration-browser-and-companion"
            || verification.scenarioID == "settings-integration"
            || verification.scenarioID == "system-repeat-shuffle"
    }

    func applicationWillFinishLaunching(_ notification: Notification) {
        NSAppleEventManager.shared().setEventHandler(
            self,
            andSelector: #selector(handleGetURLEvent(_:withReplyEvent:)),
            forEventClass: AppleEventCodes.internetEventClass,
            andEventID: AppleEventCodes.getURL
        )
    }

    @objc func handleGetURLEvent(_ event: NSAppleEventDescriptor, withReplyEvent replyEvent: NSAppleEventDescriptor) {
        receivedOpenEvent = true
        guard let raw = event.paramDescriptor(forKeyword: AppleEventCodes.directObject)?.stringValue else { return }
        if HandoffRouter.isOkPlayerURI(raw) {
            _ = handoffRouter.handleLink(raw, origin: .launchServices)
        } else if HandoffRouter.isWebURL(raw) {
            _ = handoffRouter.handleLaunchArgs([raw.trimmingCharacters(in: .whitespacesAndNewlines)],
                                               origin: .launchServices)
        } else if let url = URL(string: raw), url.isFileURL {
            open([url])
        }
    }

    func presentPlayerWindowForHandoff() {
        closeJellyfinLibrary()
        windowPresentCount += 1
        guard NSApp.isActive, !NSApp.isHidden else { return }
        window?.makeKeyAndOrderFront(nil)
    }

    private func showInitialWindowIfActive() {
        guard !closing, !shuttingDown, NSApp.isActive, !NSApp.isHidden, let window,
              !window.isVisible, !window.isMiniaturized else { return }
        window.makeKeyAndOrderFront(nil)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // One player window: no window tabs, so no tab items in View and Window.
        NSWindow.allowsAutomaticWindowTabbing = false
        let menuBar = MenuBar(commands: commands, openRecent: system.makeOpenRecentItem(),
                              history: history.makeMenuItem(), pinPlayer: pinItem,
                              playerTarget: self)
        self.menuBar = menuBar
        menuBar.install()
        let behaviour = PlayerWindowController(contentRect: NSRect(x: 0, y: 0, width: 960, height: 580))
        windowBehaviour = behaviour; window = behaviour.window
        if verification?.control == "title_misaligned" {
            browser.verificationOffset = 5
            osc.verificationTitleOffset = 5
        }
        behaviour.allowVideoFullscreen = verification?.control != "video_fullscreen_disabled"
        behaviour.applyInitialFit = verification?.control != "initial_fit_disabled"
        behaviour.applyFloatingLevel = verification?.control != "floating_level_disabled"
        window.title = "OK Player"; window.delegate = self; window.isReleasedWhenClosed = false
        // Keep the video and essential playback controls usable at the window floor.
        window.minSize = NSSize(width: 440, height: 280)
        window.backgroundColor = .windowBackgroundColor
        let root = PlayerCanvas(); window.contentView = makeDropTarget(content: root)
        // The video area keeps its place in the layout even when no renderer exists.
        let surface = GLSurface.make()
        let videoArea: NSView = surface.map { VideoView(surface: $0) as NSView } ?? NSView()
        video = videoArea as? VideoView
        video?.hidesInactiveVideo = verification?.control != "inactive_video_visible"
        history.install(in: root)
        var videoLayout: [NSLayoutConstraint] = []
        for view in [videoArea, osc] {
            view.translatesAutoresizingMaskIntoConstraints = false; root.addSubview(view)
            let constraints = [
                view.topAnchor.constraint(equalTo: root.topAnchor),
                view.bottomAnchor.constraint(equalTo: root.bottomAnchor),
                view.leadingAnchor.constraint(equalTo: root.leadingAnchor), view.trailingAnchor.constraint(equalTo: root.trailingAnchor)
            ]
            NSLayoutConstraint.activate(constraints)
            if view === videoArea { videoLayout = constraints }
        }
        let open = AccentButton(label: "Open…", target: self, action: #selector(openFile))
        status.textColor = .secondaryLabelColor
        prompt.addArrangedSubview(open); prompt.addArrangedSubview(status)
        prompt.orientation = .vertical; prompt.alignment = .centerX; prompt.spacing = 10
        prompt.translatesAutoresizingMaskIntoConstraints = false; root.addSubview(prompt)
        NSLayoutConstraint.activate([
            prompt.centerXAnchor.constraint(equalTo: root.centerXAnchor), prompt.centerYAnchor.constraint(equalTo: root.centerYAnchor),
            prompt.leadingAnchor.constraint(greaterThanOrEqualTo: root.leadingAnchor, constant: 12)
        ])
        behaviour.install(in: root, videoArea: videoArea)
        browser.install(in: root, video: videoArea, full: videoLayout)
        connectBrowser()
        history.firstRun.openButton.allowsKeyFocus = verification?.control != "welcome_focus_disabled"
        skipIntro.install(in: root, above: osc, controls: osc.panel)
        skipIntro.button.video = videoArea
        skipIntro.sidePanels = { [weak self] in
            guard let self else { return [] }
            return [upNext.panel, MainActor.assumeIsolated { self.focus.panel }].compactMap { $0 }
        }
        skipIntro.dispatch = { [weak self] command in _ = self?.client?.dispatch(command) }
        upNext.install(in: root, below: browser.tabs, above: osc.panel)
        lyrics.install(in: root, above: videoArea, below: osc)
        lyrics.syncsActiveLine = verification?.control != "lyrics_active_highlight_disabled"
        lyrics.allowsCancel = verification?.control != "lyrics_lookup_cancel_disabled"
        lyrics.onVisibilityChange = { [weak self] visible in
            guard let self else { return }
            if self.music.isActive {
                if visible { self.upNext.hide() }
                self.music.setLyricsShown(visible)
            } else {
                self.osc.setPinned(visible, by: .panel)
            }
            self.commands.invalidate()
        }
        upNext.onVisibilityChange = { [weak self] visible in
            guard let self, !["panel_pin_disabled", "queue_pin_disabled"].contains(self.verification?.control ?? "") else { return }
            self.statusLayer.overlay.queuePanel = visible && !self.music.isActive ? self.upNext.panel : nil
            self.osc.showPanel(visible ? self.upNext.panel.selectedTab : nil)
            self.skipIntro.update()
            if visible { MainActor.assumeIsolated { _ = self.dismissFocus() } }
            if self.music.isActive {
                if visible { self.lyrics.hide() }
                self.music.setQueueShown(visible)
            } else {
                self.osc.setPinned(visible, by: .panel)
            }
        }
        behaviour.onRestoreContent = { [weak self] in
            guard let self, !shuttingDown else { return }
            history.setWelcomeShown(history.showsWelcome)
            syncBrowserChrome()
            video?.reconcileVideoVisibility()
            video?.redraw()
        }
        behaviour.dismissTransient = { [weak self] in
            guard let self else { return false }
            if self.tracks.dismissPopover() || self.osc.dismissVolume() || self.upNext.panel.dismissRowMenu() { return true }
            if MainActor.assumeIsolated({ self.dismissFocus() }) { return true }
            guard self.upNext.isShown else { return false }
            self.upNext.hide()
            return true
        }
        behaviour.onPinChanged = { [weak self] pinned in
            self?.pinItem.state = pinned ? .on : .off
            self?.browser.chrome.pinned = pinned
        }
        behaviour.onLightsMoved = { [weak self] fullscreen in
            guard let chrome = self?.browser.chrome, chrome.fullscreen != fullscreen else { return }
            chrome.fullscreen = fullscreen
        }
        tracks.install(in: osc, over: root)
        osc.onChapters = { [weak self] in self?.upNext.toggle(.chapters) }
        osc.onQueue = { [weak self] in self?.upNext.toggle(.upNext) }
        upNext.panel.onTabChange = { [weak self] tab in
            guard let self, upNext.isShown else { return }
            osc.showPanel(tab)
        }
        osc.addTrailingControl(screenshots.button, id: "screenshot")
        osc.moreActions = { [weak self] in self?.oscMenuActions() ?? [] }
        osc.collapsesSlots = verification?.control != "slot_collapse_disabled"
        osc.acceptsVolumeWheel = verification?.control != "volume_wheel_disabled"
        osc.acceptsUnityReset = verification?.control != "volume_unity_reset_disabled"
        miniPlayer.install(in: root, video: videoArea, above: osc, status: statusLayer, controller: behaviour)
        miniPlayer.snapsToCorners = verification?.control != "compact_snap_disabled"
        miniPlayer.liftsSubtitles = verification?.control != "compact_clearance_disabled"
        miniPlayer.onModeChange = { [weak self] active in
            guard let self else { return }
            if active { MainActor.assumeIsolated { _ = self.dismissFocus() } }
            self.commandPopover.dismiss()
            self.tracks.dismissPopover()
            self.upNext.hide()
            self.osc.suspend(active)
            self.syncSkipIntro()
            self.commands.invalidate()
        }
        miniPlayer.showCommands = { [weak self] point in self?.commandPopover.show(at: point) }
        miniPlayer.toast = { [weak self] readout in self?.statusLayer.show(toast: readout) }
        music.install(in: root, video: videoArea, controller: behaviour)
        music.automaticallyEnters = verification?.control != "music_auto_entry_disabled"
        music.showCommands = { [weak self] point in self?.commandPopover.show(at: point) }
        music.leaveMiniPlayer = { [weak self] in self?.miniPlayer.restore() }
        music.onQueueToggle = { [weak self] in _ = self?.upNext.toggle() }
        music.onLyricsToggle = { [weak self] in _ = self?.lyrics.toggle() }
        music.view.karaokeStrip = karaoke.strip
        karaoke.button = music.view.karaoke
        karaoke.allowsCancel = verification?.control != "karaoke_cancel_disabled"
        karaoke.allowsBlend = verification?.control != "karaoke_blend_disabled"
        settings.allowsKaraokeServiceTest = verification?.control != "karaoke_service_test_disabled"
        karaoke.onStripVisibilityChange = { [weak self] in self?.music.view.needsLayout = true }
        karaoke.onReadyWithLyrics = { [weak self] in
            guard let self, !self.lyrics.isShown else { return }
            _ = self.lyrics.show()
        }
        behaviour.onExitCompactMusic = { [weak self] in self?.music.restoreStandard() }
        music.onModeChange = { [weak self] active in
            guard let self else { return }
            self.commandPopover.dismiss()
            self.tracks.dismissPopover()
            self.upNext.hide()
            self.music.setQueueShown(false)
            self.music.setLyricsShown(active && self.lyrics.isShown)
            self.upNext.useMusicLayout(active ? self.music.view.queueHost : nil)
            self.lyrics.useMusicLayout(active ? self.music.view.lyricsHost : nil)
            self.upNext.panel.focusReturn = active ? self.music.view : self.video
            self.commandPopover.focusReturn = active ? self.music.view : self.video
            self.osc.setPinned(!active && self.lyrics.isShown, by: .panel)
            self.osc.setPinned(false, by: .context)
            self.osc.suspend(active)
            self.syncSkipIntro()
            self.commands.invalidate()
        }
        tracks.window = window
        // The status layer's toast goes on top of everything installed so far.
        statusLayer.install(in: root, above: music.view, belowNavigation: browser.tabs)
        installCommandPopover(in: root, behaviour: behaviour)
        statusLayer.onRetry = { [weak self] source in self?.retryPlayback(source) }
        statusLayer.onOpenAnother = { [weak self] in self?.openFile() }
        statusLayer.overlay.onReveal = { [weak self] source in
            guard let self, self.client?.store.snapshot.source == source else {
                return "Playback changed. Finder was not opened."
            }
            if case .failure(let error) = fileReveal.reveal(source: source) { return error.userMessage }
            return nil
        }
        statusLayer.overlay.onClose = { [weak self] in self?.closeFailedSource($0, forget: false) }
        statusLayer.overlay.onForget = { [weak self] in self?.closeFailedSource($0, forget: true) }
        statusLayer.onSignInToYouTube = { [weak self] source in
            self?.youTubeAccess.signIn { signedIn in
                if signedIn { self?.retryPlayback(source) }
            }
        }
        statusLayer.onToast = { [weak self] text in self?.smokeRun?.toastShown(text) }
        statusLayer.onRevealSavedScreenshot = { [weak self] path in self?.revealSavedScreenshotInFinder(path) }
        // The track readouts (delay, size, a subtitle file that did not load) are toasts.
        tracks.toast = { [weak self] text in self?.statusLayer.show(toast: text) }
        // The title bar's traffic lights and title strip show and hide with the
        // transport controls, and a key press brings the controls back like a
        // pointer movement.
        osc.onRevealChange = { [weak self] revealed in self?.oscRevealChanged(revealed) }
        behaviour.oscVisibilityChanged(osc.isRevealed, animated: false)
        behaviour.window.acceptsMouseMovedEvents = true
        behaviour.window.onPlayerInput = { [weak self] event in
            guard let self, !self.commandPopover.isShown else { return false }
            if self.miniPlayer.isActive { return self.miniPlayer.handle(event) }
            if self.music.isActive { return self.music.handle(event) }
            let trackInput = event.type != .keyDown && self.tracks.handleWindowInput(event)
            return trackInput || self.skipIntro.button.takesRestOfClick(event)
                || self.skipIntro.button.handleKey(event, focus: self.window.firstResponder)
                || self.osc.handleWindowInput(event)
        }
        behaviour.window.onKeyDown = { [weak self] in self?.keyPressed() }
        behaviour.window.isQuietKey = { [weak self] event in
            guard let self else { return false }
            return self.skipIntro.button.wants(event, focus: self.window.firstResponder)
        }
        behaviour.window.onPasteURL = { [weak self] in self?.pasteURLFromClipboard() }
        let rememberWindow = !smoke && verification == nil && PlayerUpdates.restartedFixture == nil
        behaviour.placeWindow(using: rememberWindow ? .standard : nil)
        if smoke || verification != nil {
            // The hosted UI checks launch the executable directly.
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        } else {
            // Launch Services owns activation, including opens with -g or -j.
            showInitialWindowIfActive()
        }
        guard let video else { fail("No OpenGL pixel format is available for video"); return }
        let args = CommandLine.arguments.dropFirst().filter { !$0.hasPrefix("--") }
        // The smoke opens its fixture itself, once it has checked the idle state.
        let smokePath = smoke ? openRouter.takeHeld().first?.path ?? args.first : nil
        registerPlayerCommands()
        installCompanionSpace()
        let client: SessionClient
        let sessionConfig: SessionConfig
        do {
            // The smoke runs on a seeded history of its own (`SmokeHistory`).
            let config: SessionConfig
            if let verification {
                config = verification.config(shellCommands: commands.shellCommands)
                if verification.isHistoryScenario { try verification.prepareHistory() }
            } else if smoke {
                config = try SmokeHistory.config(fixture: smokePath, shellCommands: commands.shellCommands)
            } else {
                var appConfig = SessionConfig.forApp(shellCommands: commands.shellCommands)
                if CommandLine.arguments.contains(PlayerLauncher.startMutedArgument) {
                    appConfig.mpvOptions.append(MpvOption(name: "mute", value: "yes"))
                }
                config = appConfig
            }
            sessionConfig = config
            client = try SessionClient(config: config)
        } catch {
            fail("\(error)"); return
        }
        // Exercise the native launch path without registering a document handler.
        if let verification, verification.permitsUnifiedChecks, verification.scenarioID == "unified-finder" {
            application(NSApp, open: [verification.fixture])
        }
        self.client = client
        connectViewing(sessionConfig)
        if verification == nil && !smoke {
            MainActor.assumeIsolated { cadenceProbe = PlaybackCadenceProbe.startIfRequested(app: self) }
        }
        upNext.bookmarkThumbnails.setCacheDirectory(URL(fileURLWithPath: sessionConfig.cacheDir, isDirectory: true)
            .appendingPathComponent("bookmark-thumbs", isDirectory: true))
        miniPlayer.session = client
        music.session = client
        if case .openFormats(let formats)? = client.query(.openFormats) {
            music.artworkLoader = MusicArtworkLoader(posters: history.posters, audioExtensions: formats.audio)
        }
        settings.jellyfinLibrary = jellyfinLibrary
        settings.remoteControl = remote
        settings.onClearHistory = { [weak self] in
            self?.history.requestClearHistory(from: self?.settings.window)
        }
        settings.onAddSubtitleFile = { [weak self] in
            _ = self?.tracks.carryOut(TrackMenus.addSubtitle)
        }
        settings.onOpenSubtitleServices = { [weak self] in self?.tracks.openSubtitleServices?() }
        if verification?.control == "subtitle_style_apply_disabled" {
            settings.writeSubtitleSettings = { [weak self] patch in
                guard let self else { return .failure(SessionClientError(description: "No settings")) }
                if patch.style != nil || patch.scale != nil || patch.position != nil {
                    var fake = self.settings.subtitleSettings
                    if let scale = patch.scale { fake.scale = scale }
                    if let position = patch.position { fake.position = position }
                    if let style = patch.style {
                        fake.style = style
                        fake.styleLabel = style == "Contrast" ? "High contrast" : style
                    }
                    return .success(fake)
                }
                return self.settings.saveSubtitleSettings(patch)
            }
        }
        settings.probeIntegration = { [weak self] in
            guard let self else { return IntegrationProbe() }
            var probe = self.integrationProbe.collect(
                system: self.system,
                systemStarted: self.system.isStarted
            )
            if self.verification?.control == "integration_status_misreported" {
                probe.fileAssociations.defaultKeyTypes = max(1, probe.fileAssociations.checkedKeyTypes)
            }
            return probe
        }
        settings.playerScreenFrame = { [weak self] in
            guard let player = self?.window, player.isVisible, !player.isMiniaturized,
                  let screen = player.screen else { return NSScreen.main?.visibleFrame }
            return screen.visibleFrame
        }
        handoffRouter.onPresentWindow = { [weak self] in self?.presentPlayerWindowForHandoff() }
        handoffRouter.bypassValidationForVerification = verification?.control == "ok_player_link_validation_disabled"
        settings.videoGeometryCommands = { [weak self] in
            self?.commands.registry.filter { $0.menu == .video } ?? []
        }
        settings.onVideoGeometryCommand = { [weak self] id in _ = self?.commands.run(id) }
        if verification?.control == "mpv_config_live_apply_and_presentation_disabled" {
            settings.skipMpvConfigApply = { $0 == "deband=yes" }
            settings.useLegacyAdvancedPresentationForVerification = true
        }
        settings.onShortcutsChanged = { [weak self] rows in
            self?.refreshPlayerShortcuts(rows)
        }
        settings.connect(client)
        behaviour.connect(client)
        if verification?.control != "subtitle_secondary_guard_and_clearance_disabled" {
            behaviour.subtitleSession = client
        }
        client.onBatch = { [weak self] batch in self?.sessionChanged(batch) }
        followSubtitleCommands(of: client)
        client.onChoice = { [weak self] source in
            guard let self else { return }
            posterTurn.choose(source)
            updatePosterTurn([])
            guard source != nil else { return }
            DispatchQueue.main.asyncAfter(deadline: .now() + PosterTurn.patience + 1) { [weak self] in
                self?.updatePosterTurn([])
            }
        }
        playlist.state = client.store.playlist
        osc.playlist = playlist
        jellyfinLibrary.playbackThumbnailChanged = { [weak self] source, image in
            self?.osc.showArtwork(image, for: source)
            self?.upNext.panel.showArtwork(image, for: source)
            self?.browser.chrome.updateArtwork(image, for: source)
            if let self, self.shouldRunSystemIntegration { self.system.setStreamArtwork(image, for: source) }
        }
        osc.mediaTitle = { [weak behaviour] in behaviour?.titleChrome.title }
        if shouldRunSystemIntegration {
            // What was sent before the player was closed.
            MainActor.assumeIsolated { scribeJobs.follow() }
            system.acceptsRemotePlaylistModes = verification?.control != "remote_playlist_modes_disabled"
            system.playlist = playlist
            system.onArtwork = { [weak self] source, image in
                self?.upNext.panel.showArtwork(image, for: source)
                self?.osc.showArtwork(image, for: source)
                self?.browser.chrome.updateArtwork(image, for: source)
                self?.remoteItemArtwork = source.flatMap { source in image.map { (source, $0) } }
                self?.remote.publish()
            }
            system.artworkLoader = { [weak self] request in
                guard let posters = self?.history.posters else { return nil }
                return await request.load(posters: posters, music: self?.music.artworkLoader)
            }
            system.start()
            settings.refreshIntegration()
        }
        statusLayer.copyFailureDetails = verification?.control != "copy_details_disabled"
        statusLayer.query = { [weak client] in
            guard case .statusSurface(let surface)? = client?.query(.statusSurface) else { return nil }
            return surface
        }
        statusLayer.onCancelUrlOpen = { [weak client] requestId in
            _ = client?.dispatch(.cancelUrlOpen(requestId: requestId))
        }
        osc.dispatch = { [weak client] command in _ = client?.dispatch(command) }
        osc.playPauseEnabled = { [weak self] in self?.commands.row("play-pause")?.enabled == true }
        // The negative control leaves the real panel in place and disconnects only its subtitle feedback.
        osc.subtitleSession = verification?.controlDisablesClearance == true ? nil : client
        osc.query = { [weak client] at in
            guard case .transport(let view)? = client?.query(.transport(at: at)) else { return nil }
            return view
        }
        osc.querySeekDetails = { [weak client] in
            guard case .seekDetails(let view)? = client?.query(.seekDetails) else { return nil }
            return view
        }
        osc.querySeekPreview = { [weak client] fraction in
            guard case .seekPreview(let preview)? = client?.query(.seekPreview(fraction: fraction)) else {
                return nil
            }
            return preview
        }
        osc.copyPreviewFrame = { [weak client] key in
            client?.copyPreviewFrame(key: key)
        }
        osc.scrubber.toolTip = "Seek · Option-drag to export a clip · I to mark the start, O to finish"
        osc.scrubber.queryClip = { [weak client] in
            guard case .clipExport(let view)? = client?.query(.clipExport()) else { return nil }
            return view
        }
        osc.scrubber.onClipDrag = { [weak self] generation, range in
            MainActor.assumeIsolated {
                self?.finishClip(generation: generation, start: range.lowerBound, end: range.upperBound)
            }
        }
        inputRouter.clipKey = { [weak self] start in
            MainActor.assumeIsolated { self?.markClip(start: start) ?? false }
        }
        osc.onClearAbLoop = { [weak self] in self?.clearAbLoop() }
        osc.seekPreview.ignoreStaleGuardForVerification = verification?.control == "seek_preview_stale_guard_disabled"
        osc.queryLayout = { [weak client] width, slots in client?.oscLayout(width: width, slots: slots) }
        tracks.dispatch = { [weak client] command in
            client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        }
        tracks.query = { [weak client] in
            guard case .tracks(let view)? = client?.query(.tracks) else { return nil }
            return view
        }
        tracks.querySubtitles = { [weak client] in
            guard case .subtitleSettings(let view)? = client?.query(.subtitleSettings) else { return nil }
            return view
        }
        tracks.queryCaptions = { [weak client] in
            guard case .captions(let offers)? = client?.query(.captions) else { return [] }
            return offers
        }
        tracks.searchSubtitles = { [weak client] query in
            guard case .subtitleSearch(let view)? = client?.query(.subtitleSearch(query: query)) else { return nil }
            return view
        }
        tracks.openScenes = { [weak self] in
            guard let self else { return }
            MainActor.assumeIsolated { ScenesWindow.show(player: self) }
        }
        tracks.openSubtitleServices = { [weak self] in
            guard let self else { return }
            MainActor.assumeIsolated { SubtitleServicesWindow.show(player: self) }
        }
        tracks.openTranscription = { [weak self] in
            guard let self else { return }
            MainActor.assumeIsolated { SubtitleServicesWindow.show(player: self, transcribe: true) }
        }
        tracks.openSubtitleSettings = { [weak self] in
            guard let self else { return }
            self.settings.show(page: .subtitles, rememberFrame: self.verification == nil && !self.smoke)
        }
        tracks.verifySecondaryGuardDisabled = verification?.control == "subtitle_secondary_guard_and_clearance_disabled"
        tracks.holdControls = { [weak self] hold in
            guard let self, self.verification?.control != "track_pin_disabled" else { return }
            self.osc.setPinned(hold, by: .tracks)
        }
        screenshots.dispatch = { [weak client] command in
            client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        }
        screenshots.onCaptureDispatched = { [weak self] in self?.video?.renderForScreenshot() }
        screenshots.onSettingsChanged = { [weak self] in self?.settings.refreshScreenshots() }
        screenshots.showToast = { [weak self] message in self?.statusLayer.show(toast: message) }
        screenshots.showSavedToast = { [weak self] path, displayPath, thumbnail in
            self?.statusLayer.showSavedScreenshotToast(path: path, displayPath: displayPath, thumbnail: thumbnail)
        }
        screenshots.showClipboardToast = { [weak self] text, thumbnail in
            self?.statusLayer.show(toast: text, thumbnail: thumbnail)
        }
        screenshots.forceCleanModeForVerification = verification?.control == "screenshot_subtitles_omitted"
        saveVideo.dispatch = { [weak client] command in
            client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        }
        saveVideo.hostWindow = { [weak self] in self?.window }
        saveVideo.showToast = { [weak self] message in self?.statusLayer.show(toast: message) }
        saveVideo.showSavedToast = { [weak self] path, displayPath in
            self?.statusLayer.showSavedVideoToast(path: path, displayPath: displayPath)
        }
        youTubeAccess.dispatch = { [weak client] command in
            client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        }
        // Hosted checks run against a fake yt-dlp and no network: they keep the
        // web view, its Settings card and the managed yt-dlp copy off.
        if verification == nil && !smoke {
            settings.youTubeAccount = YouTubeAccountModel(access: youTubeAccess)
            youTubeAccess.start()
        }
        saveVideo.exposePreparedAsCompletedForVerification =
            verification?.control == "save_video_prepared_exposed_as_completed"
        history.page.onSaveVideo = { [weak self] entry in
            self?.saveVideo.saveVideo(url: entry.source.location, title: entry.title)
        }
        osc.onPrevious = { [weak self] in self?.upNext.stepChapter(.previous) }
        osc.onNext = { [weak self] in self?.upNext.stepChapter(.next) }
        osc.focusReturn = video
        upNext.dispatch = { [weak client] command in
            client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        }
        upNext.query = { [weak client] query in client?.query(query) }
        upNext.onChaptersChange = { [weak self] view in
            guard let self else { return }
            self.osc.chapterSteps = (previous: view.canPrevious, next: view.canNext)
            self.osc.scrubber.bookmarkTicks = view.bookmarkTicks
            self.osc.scrubber.markerTicks = view.markerTicks
        }
        lyrics.dispatch = { [weak client] command in
            client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        }
        lyrics.query = { [weak client] query in client?.query(query) }
        karaoke.dispatch = { [weak client] command in
            client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
        }
        karaoke.query = { [weak client] query in client?.query(query) }
        upNext.isFullscreen = { [weak behaviour] in behaviour?.window.isInFullscreen ?? false }
        upNext.panel.focusReturn = video
        upNext.onQueueError = { [weak self] message in self?.statusLayer.show(toast: message) }
        upNext.verifyMovesDisabled = verification?.control == "queue_move_disabled"
        upNext.verifyAddDisabled = verification?.control == "queue_add_disabled"
        upNext.verifyClearDisabled = verification?.control == "queue_clear_disabled"
        upNext.verifyAutoAdvanceDisabled = verification?.control == "auto_advance_toggle_disabled"
        upNext.verifyChapterArrowsDisabled = verification?.control == "chapter_arrows_disabled"
        upNext.verifyIntervalMarkersDisabled = verification?.control == "interval_markers_disabled"
        statusLayer.overlay.focusReturn = video
        video.videoLayer.onError = { [weak self] message, transient in self?.fail(message, clearsOnOpen: transient) }
        if let handle = client.handle { video.videoLayer.attach(session: handle) }
        connectPlayerCommands(client)
        updateWelcome(client.store.snapshot)
        connectRemoteControl(sessionConfig)
        if !SessionConfig.isPreview { PlayerUpdates.confirmStartup() }
        if let error = ProcessInfo.processInfo.environment["OKP_UPDATE_RESTART_ERROR"] {
            settings.updates.relaunchFailed(error)
            statusLayer.show(toast: error)
        }
        if let notice = settings.fileNotice { statusLayer.show(startNotice: notice) }
        if !SessionConfig.isPreview && verification == nil && !smoke && PlayerUpdates.restartedFixture == nil {
            settings.updates.notice = { [weak self] text in self?.statusLayer.show(toast: text) }
            settings.updates.start()
            powerOffWatch = NSWorkspace.shared.notificationCenter.addObserver(
                forName: NSWorkspace.willPowerOffNotification, object: nil, queue: .main) { [weak self] _ in
                self?.quitReason.powerOffAnnounced()
            }
        }
        if let verification {
            connectOpenRouter(client)
            handoffRouter.connect(client)
            Task { @MainActor in
                await VerifyRun(app: self, options: verification).run()
            }
        } else if smoke {
            connectOpenRouter(client)
            handoffRouter.connect(client)
            smokeRun = SmokeRun(app: self, path: smokePath)
            smokeRun?.start()
        } else {
            connectLaunch(client, arguments: Array(CommandLine.arguments.dropFirst()),
                          normalProfile: PlayerUpdates.restartedFixture == nil)
        }
    }
    private func oscMenuActions() -> [NSMenuItem] {
        let pin = NSMenuItem(title: "Always on Top", action: #selector(togglePlayerPin), keyEquivalent: "")
        pin.state = pinItem.state
        let close = NSMenuItem(title: "Close Media", action: #selector(closeMedia), keyEquivalent: "")
        for item in [pin, close] { item.target = self }
        guard client?.store.snapshot.source?.kind == .url else { return [pin, close] }
        // A watch page's whole title, description and facts (#1328).
        let about = NSMenuItem(title: "About This Video…", action: #selector(showVideoAbout), keyEquivalent: "")
        about.image = NSImage(systemSymbolName: "info.circle", accessibilityDescription: nil)
        about.target = self
        return [about, .separator(), pin, close]
    }

    @objc func showVideoAbout() {
        MainActor.assumeIsolated { showMediaInformation(selecting: .videoDescription) }
    }

    func play(_ path: String) {
        play(MediaSource(kind: .local, location: path))
    }

    func retryPlayback(_ source: MediaSource) {
        // Sign-in can outlive the failure card and the queue it belonged to.
        guard let client, case .failed(let card)? = statusLayer.query?(), card.source == source else { return }
        // An open would replace all of Up Next with this one.
        guard case .playlist(let queue)? = client.query(.playlist), let jump = queue.retry(source) else {
            play(source)
            return
        }
        let result = client.dispatch(jump)
        statusLayer.opened(result)
        if case .rejected = result { return }
        showOpening(OpenNotice.displayName(for: source))
    }

    /// Open `source`; `resumeFrom` `nil` leaves the start position to the session's
    /// resume rule. The status layer shows it loading, or the session's failure card.
    /// Returns the session's answer.
    @discardableResult
    func play(_ source: MediaSource, resumeFrom: Double? = nil) -> DispatchResult? {
        guard let client else { return nil }
        let single = source.kind == .local && navigation.section != nil
        let result = client.dispatch(single ? .playlist(action: .openTitle(source: source, resumeFrom: resumeFrom)) :
                                         .open(source: source, resumeFrom: resumeFrom))
        statusLayer.opened(result)
        if case .rejected = result { return result }
        showOpening(OpenNotice.displayName(for: source))
        return result
    }
    /// A History or Continue watching reopen: like `play`, except that the session
    /// plays a URL from its saved replay when one is valid (only this reopen does, as
    /// on Linux).
    func playFromHistory(_ source: MediaSource, resumeFrom: Double? = nil) {
        guard let client else { return }
        let result = client.dispatch(source.kind == .local ?
            .playlist(action: .openTitle(source: source, resumeFrom: resumeFrom)) :
            .history(action: .open(source: source, resumeFrom: resumeFrom)))
        statusLayer.opened(result)
        if case .rejected = result { return }
        showOpening(OpenNotice.displayName(for: source))
    }
    /// Start what waits: the YouTube video of the last launch where it was left, or a film of Play Next.
    func playWaiting() {
        guard let client, let waiting = client.store.playlist.waiting else { return }
        let result = client.dispatch(.setPaused(paused: false))
        statusLayer.opened(result)
        switch result {
        // Its server has to answer first. Home stays and says so (`WaitingBar`).
        case .rejected, .noOp: return
        default: showOpening(waiting.title)
        }
    }
    /// The button of Home's waiting row: Play, and once that was asked for, not to play after all.
    func pressWaiting() {
        if history.welcome.waiting?.asked == true { client?.dispatch(.setPaused(paused: true)) } else { playWaiting() }
    }
    /// What waits, on Home. Nobody is asked before a new sign-in, so nothing turns meanwhile.
    func showWaiting() {
        guard let client else { return }
        var waiting = client.store.privateSession ? nil : client.store.playlist.waiting
        if !jellyfinLibrary.mayAnswer { waiting?.asked = false }
        history.showWaiting(waiting)
    }
    /// History's Open in Karaoke: the session opens `source` and starts karaoke for it once
    /// it has loaded, from the cache when the file's result is there.
    func playInKaraoke(_ source: MediaSource, resumeFrom: Double? = nil) {
        guard let client else { return }
        let result = client.dispatch(.karaoke(action: .open(source: source, resumeFrom: resumeFrom)))
        statusLayer.opened(result)
        if case .rejected = result { return }
        showOpening(OpenNotice.displayName(for: source))
    }
    /// A file or folder named `name` is opening: the status layer shows it loading,
    /// in the Welcome view's and the Open prompt's place.
    func showOpening(_ name: String) {
        jellyfinLibrary.leaveFrontAlbum()
        MainActor.assumeIsolated { _ = dismissFocus() }
        navigation.opening()
        leaveBrowser(keepingSelection: false)
        // Retire the old shelf and frame before uncovering the canvas.
        history.setWelcomeShown(false)
        prompt.isHidden = true
        dropTarget?.usesInlineHighlight = false
        window.title = "\(name) — OK Player"
    }
    @objc func togglePause() {
        if jellyfinLibrary.musicTrack != nil { jellyfinLibrary.toggleMusic() }
        else { client?.dispatch(.togglePause) }
    }

    func stepFrame(forward: Bool) {
        _ = client?.dispatch(.seekDetails(action: .frameStep(forward: forward)))
    }

    func toggleAbLoop() {
        guard verification?.control != "ab_loop_disabled" else { return }
        _ = client?.dispatch(.seekDetails(action: .toggleAbLoop))
        osc.refreshSeekDetails()
        commands.invalidate()
    }

    func clearAbLoop() {
        _ = client?.dispatch(.seekDetails(action: .clearAbLoop))
        osc.refreshSeekDetails()
        commands.invalidate()
    }

    func copyCurrentTimeToPasteboard() {
        guard let client,
              case .seekDetails(result: .copiedTime(let text, _)) = client.dispatch(.seekDetails(action: .copyCurrentTime))
        else { return }
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
    }

    func revealSavedScreenshotInFinder(_ path: String) {
        let isSavedVideo = statusLayer.toast.content?.prefix == "Video saved to"
        switch fileReveal.reveal(path: path) {
        case .success:
            statusLayer.show(toast: "Opened file location")
        case .failure(.missingOnDisk):
            statusLayer.show(toast: isSavedVideo ? "Saved video no longer exists" : "Screenshot no longer exists")
        case .failure(let error):
            statusLayer.show(toast: error.userMessage)
        }
    }

    @MainActor
    func openGoToTimeSheet() {
        guard let client, let window else { return }
        guard case .seekDetails(let details)? = client.query(.seekDetails), details.hasMedia else {
            statusLayer.show(toast: "Open media first")
            return
        }
        if let existing = goToTimePanel, window.attachedSheet === existing.window {
            existing.window.makeFirstResponder(existing.timeField)
            return
        }
        let panel = GoToTimePanel(
            initialText: details.goToTimeInitial,
            hintText: details.goToTimeHint,
            hostWindow: window,
            onSubmit: { [weak self] text in
                guard let self, let client = self.client else {
                    return .unavailable(message: "No playback session")
                }
                if case .seekDetails(let result) = client.dispatch(.seekDetails(action: .goToTime(text: text))) {
                    return result
                }
                return .unavailable(message: "Could not seek")
            },
            onCancel: { [weak self] in
                self?.goToTimePanel = nil
            }
        )
        goToTimePanel = panel
        panel.present(on: window) { [weak self] in
            if self?.goToTimePanel === panel { self?.goToTimePanel = nil }
        }
    }

    @MainActor
    func openClipExportSheet(selection: ClosedRange<Double>? = nil) {
        guard let client, let window else { return }
        if let existing = clipExportPanel, window.attachedSheet === existing.window {
            existing.refreshFromSession()
            return
        }
        guard case .clipExport(let initial)? = client.query(.clipExport()) else {
            statusLayer.show(toast: "Clip export is unavailable")
            return
        }
        let panel = ClipExportPanel(
            initialView: initial,
            hostWindow: window,
            queryView: { [weak self] startText, endText, format in
                guard case .clipExport(let view)? = self?.client?.query(
                    .clipExport(startText: startText, endText: endText, format: format)
                ) else { return nil }
                return view
            },
            dispatchAction: { [weak self] action in
                guard let client = self?.client,
                      case .clipExport(let result) = client.dispatch(.clipExport(action: action)) else {
                    return .rejected(reason: "No playback session")
                }
                return result
            },
            onDismiss: { [weak self] in
                self?.clipExportPanel = nil
            }
        )
        if let selection { panel.selectRange(selection.lowerBound, selection.upperBound) }
        panel.blockSourceForVerification = verification?.control == "clip_export_stream_blocked" &&
            client.store.snapshot.source?.kind == .url
        clipExportPanel = panel
        panel.present(on: window) { [weak self] in
            if self?.clipExportPanel === panel { self?.clipExportPanel = nil }
        }
    }
    /// The transport controls showed or hid.
    func oscRevealChanged(_ revealed: Bool) {
        windowBehaviour?.oscVisibilityChanged(revealed, animated: true)
        syncBrowserChrome()
        MainActor.assumeIsolated { syncFocusButton() }
        smokeRun?.oscRevealChanged(revealed)
    }
    /// The button belongs to the film in the whole window.
    func syncSkipIntro() {
        skipIntro.allowed = navigation.section == nil && !miniPlayer.isActive && !music.isActive && !errorShown
    }
    func keyPressed() {
        keyPresses += 1
        notePlayerActivity()
    }

    func notePlayerActivity() {
        if miniPlayer.isActive { miniPlayer.noteActivity() }
        else if music.isActive { music.noteActivity() }
        else { osc.noteActivity() }
    }
    private func updatePosterTurn(_ events: [Event]) {
        guard let client else { return }
        let film = posterTurn.film(after: events, client.store.snapshot)
        guard film != posterFilm else { return }
        posterFilm = film
        let wait = history.posters.setFilm(film)
        if let localCatalog, localCatalog.picturesWait != wait { localCatalog.picturesWait = wait }
    }
    /// The session reported a batch; the store already holds the new state.
    func sessionChanged(_ batch: EventBatch) {
        guard !shuttingDown, let client else { return }
        // Phones are shut out at once and let in last: an album of the private session stops only on the way.
        if client.store.privateSession { remote.setPrivateSession(true) }
        defer {
            startPhoneChoice()
            remote.setPrivateSession(client.store.privateSession)
            remote.sessionChanged(batch)
        }
        jellyfinLibrary.musicSession.primaryChanged(client.store.snapshot)
        if jellyfinLibrary.musicTrack != nil, client.store.snapshot.status == .playing,
           batch.events.contains(where: { event in
               guard case .snapshotChanged(let changes) = event else { return false }
               return changes.contains { if case .status(.playing) = $0 { return true }; return false }
           }) {
            jellyfinLibrary.musicSession.stop()
        }
        if jellyfinLibrary.musicTrack != nil, batch.events.contains(where: { event in
            guard case .snapshotChanged(let changes) = event else { return false }
            return changes.contains { change in
                switch change {
                case .volume, .mute: return true
                default: return false
                }
            }
        }) {
            jellyfinLibrary.syncMusicVolume()
        }
        updatePosterTurn(batch.events)
        updateViewing(client.store, batch: batch)
        history.sessionChanged(batch)
        MainActor.assumeIsolated {
            jellyfinSubtitleFiles.clearUnlessPlaying(client.store.snapshot.source?.location)
            if client.store.privateSession || client.store.snapshot.source?.isJellyfinStream != true {
                jellyfinStoredSubtitles.close()
            }
            updateFocus()
        }
        validatePictureSearch?()
        let historyChanged = batch.events.contains { if case .history = $0 { return true } else { return false } }
        if historyChanged {
            if browser.chrome.local && (navigation.section == .library || client.store.snapshot.source == nil) {
                localCatalog?.refreshHistory()
            }
            settings.refreshPrivacy()
            if settings.window?.isVisible == true && settings.window?.selectedPage == .integration {
                settings.refreshIntegration()
                settings.refreshReplayCache()
            }
        }
        if batch.events.contains(.replayCacheChanged) {
            settings.refreshReplayCache()
        }
        if batch.events.contains(.karaokeChanged),
           settings.window?.isVisible == true && settings.window?.selectedPage == .integration {
            settings.refreshKaraokeService()
        }
        let subtitleSnapshotChanged = batch.events.contains { event in
            if case .subtitlesChanged = event { return true }
            guard case .snapshotChanged(let changes) = event else { return false }
            return changes.contains { change in
                switch change {
                case .tracks, .subtitleDelay, .source, .status: return true
                default: return false
                }
            }
        }
        if subtitleSnapshotChanged || historyChanged {
            MainActor.assumeIsolated {
                jellyfinSubtitlePreloader.observe(client, files: jellyfinSubtitleFiles)
                updateJellyfinSubtitles()
            }
        }
        if batch.events.contains(.captionsChanged) { tracks.captionsChanged() }
        if subtitleSnapshotChanged {
            if case .sceneSelection(let path?, let trackId?, let generation, _, _)? = client.query(.sceneSelection) {
                sceneSelection = SceneSelection(path: path, trackId: trackId, sourceGeneration: generation)
            } else {
                sceneSelection = nil
            }
            settings.refreshSubtitles()
            tracks.refreshPanel()
            MainActor.assumeIsolated {
                if mediaInformationPanel?.isVisible == true { mediaInformationPanel?.refresh() }
            }
        }
        MainActor.assumeIsolated { ScenesWindow.observe(player: self, selection: sceneSelection) }
        if settings.window?.isVisible == true && settings.window?.audioPane != nil,
           batch.events.contains(where: { event in
               if case .audioSettingsChanged = event { return true }
               guard case .snapshotChanged(let changes) = event else { return false }
               return changes.contains { change in
                   switch change {
                   case .status, .source, .volume, .tracks: return true
                   default: return false
                   }
               }
           }) {
            settings.refreshAudio()
        }
        commands.invalidate()
        if batch.events.contains(.videoSettingsChanged) {
            video?.redraw()
            if settings.window?.isVisible == true { settings.refreshVideoSettings() }
        }
        let before = playlist.state
        playlist.state = client.store.playlist
        if playlist.state.playAsked == true, before.playAsked != true { jellyfinLibrary.askNow() }
        if let title = playlist.state.opensAsAsked(before: before, playing: client.store.snapshot.source) { showOpening(title) }
        showWaiting()
        if browser.chrome.queueShown { browser.chrome.playlist = client.store.playlist }
        jellyfinLibrary.queueChanged(playing: client.store.snapshot.source, next: client.store.playlist.next)
        system.privateSession = client.store.privateSession
        if shouldRunSystemIntegration { MainActor.assumeIsolated { scribeJobs.playbackChanged() } }
        if shouldRunSystemIntegration {
            system.update(client.store.snapshot, guestQueue: client.store.playlist.guest == true)
        }
        // Up Next only renders the store, and its rows send playlist commands by
        // index into the session's playlist, so it follows every batch, also while
        // a failure card is up: a jump from it does not go through play().
        let playlistChanged = batch.events.contains { event in
            if case .playlistChanged = event { return true }
            return false
        }
        upNext.sessionChanged(playlist: client.store.playlist, snapshot: client.store.snapshot,
                              playlistChanged: playlistChanged,
                              framesChanged: batch.events.contains(.chapterFramesChanged))
        // An error against a track surface's own request (a subtitle file libmpv
        // cannot read) shows in the track readout, and an open that found nothing
        // leaves what plays alone and comes with the session's notice
        // (Open/PlayerOpen.swift): neither is toasted as the raw error.
        var shown = batch
        shown.events = batch.events.filter { event in
            guard case .error(let kind, _, let requestId) = event else { return true }
            if kind == .nothingPlayable { nothingPlayableFound(); return false }
            return !tracks.claimError(requestId: requestId)
        }
        smokeRun?.batchArrived(shown)
        if batch.events.contains(.shutdown) { fail("The playback engine stopped"); return }
        statusLayer.sessionChanged(shown)
        let snapshot = client.store.snapshot
        browser.chrome.youTube?.observe(snapshot, guestQueue: client.store.playlist.guest == true)
        if HistoryIntegration.shouldCloseAtEOF(snapshot, scanning: playlist.state.scanning, errorShown: errorShown) {
            jellyfinLibrary.offerNextEpisode(for: snapshot)
            video?.hasVideo = false
            // Drop the previous playback readout here. A later notice in
            // the batch that restores the browser belongs to the new page.
            if statusLayer.toast.content?.revealPath == nil { statusLayer.toast.dismiss() }
            let closeWindow = navigation.closesWindowAtEnd(unsavedEdit: settings.window?.hasUnsavedEdit == true)
            let result = client.dispatch(.close)
            if case .accepted = result {
                if closeWindow { window.close() }
                return
            }
        }
        music.sessionChanged(snapshot)
        lyrics.sessionChanged(snapshot: snapshot, audioMetadata: music.audioMetadata, batch: batch)
        karaoke.sessionChanged(snapshot: snapshot, batch: batch)
        var presented = snapshot
        if music.audioMetadata != nil { presented.video = nil }
        miniPlayer.sessionChanged(presented)
        windowBehaviour?.sessionChanged(presented, standardFrame: music.savedFrame,
                                        edition: jellyfinLibrary.playbackEdition(for: presented.source))
        browser.chrome.updatePlayback(snapshot, title: windowBehaviour?.titleChrome.title)
        video?.hasVideo = presented.showsVideoLayer(shownNow: video?.showsFrame == true)
        if snapshot.source == nil { upNext.hide() }
        refreshCommandPopover(batch)
        osc.sessionChanged(snapshot)
        jellyfinLibrary.updatePlaybackThumbnail(snapshot, guestQueue: client.store.playlist.guest == true)
        updateNowPlayingDetails(snapshot)
        for event in batch.events {
            switch event {
            case .seekDetailsChanged:
                osc.refreshSeekDetails()
            case .seekPreviewReady(let key, let sourceGeneration):
                osc.previewFrameReady(key: key, sourceGeneration: sourceGeneration)
            case .screenshot(let screenshotEvent):
                screenshots.handle(screenshotEvent)
            case .clipExportChanged:
                MainActor.assumeIsolated { clipExportPanel?.refreshFromSession() }
            case .saveVideo(let saveVideoEvent):
                saveVideo.handle(saveVideoEvent)
            case .youtubeAccess(let youTubeEvent):
                youTubeAccess.handle(youTubeEvent)
            default:
                break
            }
        }
        syncSkipIntro()
        skipIntro.sessionChanged(presented)
        screenshots.sessionChanged(presented)
        tracks.sessionChanged(snapshot)
        prompt.isHidden = snapshot.source != nil || !statusLayer.display.isClear
        updateWelcome(snapshot)
        smokeRun?.sessionChanged(snapshot)
    }
    /// A failure card covers the video: the session's for the current source, or
    /// the shell's own. The Welcome view stays away while one is up.
    var errorShown: Bool {
        switch statusLayer.display {
        case .failure, .shellFailure: return true
        case .clear, .progress, .urlOpening: return false
        }
    }
    /// The shell itself cannot play: no renderer, no session, the engine quit, or a
    /// failed smoke step. The status layer shows it as a card without actions; one
    /// that `clearsOnOpen` (a frame did not render) goes with the next open.
    func fail(_ message: String, clearsOnOpen: Bool = false) {
        guard !shuttingDown, statusLayer.showShellFailure(message, clearsOnOpen: clearsOnOpen) else { return }
        history.setWelcomeShown(false)
        dropTarget?.usesInlineHighlight = false
        prompt.isHidden = true
        fputs("OK Player: \(message)\n", stderr)
        if let verification { verification.finish(status: "blocked_environment", error: message) }
        if smoke { shutdown(); exit(1) }
    }
    /// Play Next starts at once only when it has nothing to follow, not even a video that waits.
    static func playNextStarts(_ store: SessionStore) -> Bool {
        store.snapshot.source == nil && store.playlist.waitingAt == nil
    }
    /// Close, then destroy the render context, then free the session.
    func shutdown() {
        guard !shuttingDown else { return }; shuttingDown = true
        MainActor.assumeIsolated { scribeJobs.stop() }
        remote.shutDown()
        statusLayer.query = nil
        statusLayer.refresh()
        windowBehaviour?.saveIdleWindowFrame(privateSession: client?.store.privateSession ?? true)
        // Save the independent album before its decoder stops, beside any paused video.
        if usesQueueResume {
            let saved = jellyfinLibrary.parkMusic()
            MusicAtQuit.note(playing: !saved && jellyfinLibrary.musicIsOpen, privateSession: client?.store.privateSession ?? true)
            client?.dispatch(.closeForQuit())
        } else {
            MainActor.assumeIsolated { jellyfinSubtitleMemory.settle { jellyfinPlaying(asksPlayer: true) } }
        }
        jellyfinLibrary.musicSession.stop()
        saveVideo.shutdown()
        MainActor.assumeIsolated {
            jellyfinSubtitlePreloader.stop()
            jellyfinStoredSubtitles.close()
            jellyfinSubtitleFiles.clearUnlessPlaying(nil)
            cadenceProbe?.stop()
            cadenceProbe = nil
            mediaInformationPanel?.close()
        }
        if verification?.control != "about_owner_cleanup_disabled" { settings.close() }
        smokeRun?.cancel()
        if shouldRunSystemIntegration { system.shutdown() }
        if let client {
            if !usesQueueResume { client.dispatch(.close) }
            video?.shutdown()
            leaveScreen()
            client.close()
        }
        client = nil
        SmokeHistory.cleanUp()
    }
    func windowWillResize(_ sender: NSWindow, to frameSize: NSSize) -> NSSize {
        windowBehaviour?.windowWillResize(to: frameSize) ?? frameSize
    }
    func windowDidEndLiveResize(_ notification: Notification) {
        windowBehaviour?.windowDidEndLiveResize(privateSession: client?.store.privateSession ?? true)
    }
    func windowDidFailToEnterFullScreen(_ window: NSWindow) { windowBehaviour?.fullscreenFailed() }
    func windowDidFailToExitFullScreen(_ window: NSWindow) { windowBehaviour?.fullscreenFailed() }

    private func windowMenuItem(_ title: String, action: Selector, key: String) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.target = self
        return item
    }

    private func closeFailedSource(_ source: MediaSource, forget: Bool) -> String? {
        guard let client, client.store.snapshot.source == source else {
            return "Playback changed. No action was taken."
        }
        if forget {
            guard source.kind == .local else { return "Only local files can be removed from this card." }
            let reply = client.dispatch(.history(action: .remove(source: source)))
            if let error = HistoryPageModel.failure(of: reply) { return error }
            history.page.onPosterEvict([source.location])
            history.page.refresh()
        }
        switch client.dispatch(.close) {
        case .accepted, .noOp: return nil
        case .failed(_, let message), .rejected(_, let message): return message
        default: return "Could not close this file."
        }
    }

    @objc func closeMedia() {
        jellyfinLibrary.leaveFrontAlbum()
        client?.dispatch(.close)
    }

    @objc func closeKeyWindow(_ sender: Any?) {
        guard let keyWindow = NSApp.keyWindow else { return }
        if keyWindow === window, window.attachedSheet != nil { return }
        if keyWindow === window, windowBehaviour?.window.isBrowsingLibrary == true {
            closeJellyfinLibrary()
            return
        }
        if keyWindow === window, client?.store.snapshot.source != nil {
            closeMedia()
        } else {
            keyWindow.performClose(sender)
        }
    }
    @objc func togglePlayerPin() {
        osc.noteActivity()
        windowBehaviour?.togglePin()
    }

    /// Closing the player quits the app.
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        verification != nil || !settings.stopsQuit({ [weak sender] in sender?.close() })
    }

    func windowWillClose(_ notification: Notification) {
        // Terminating closes the window again; the first close does the work.
        guard !closing else { return }
        closing = true
        if verification?.scenarioID == "unified-finder" || verification?.scenarioID == "about-geometry" {
            shutdown()
            return
        }
        if smokeRun?.finished == true {
            shutdown()
            if let problem = system.smokeCheckWithdrawn() { fputs("OK Player: \(problem)\n", stderr); exit(1) }
            print("OKP_SMOKE teardown=clean"); fflush(stdout)
        }
        NSApp.terminate(nil)
    }
    func applicationWillTerminate(_ notification: Notification) {
        shutdown()
        // Last, when the queue and the place are written and nothing can stop the quit.
        settings.updates.appEnds(ordinary: quitReason.isOrdinary())
    }
    func applicationDidBecomeActive(_ notification: Notification) {
        showInitialWindowIfActive()
        if !SessionConfig.isPreview && verification == nil { settings.updates.automaticallyCheck() }
    }
    func applicationDidUnhide(_ notification: Notification) { showInitialWindowIfActive() }
    /// The session may wait for a karaoke job to end, up to a second and a half on this thread. No
    /// window stands there meanwhile that answers nothing.
    private func leaveScreen() {
        // The player first: what is attached to it goes along. Then Settings and the panels of their own.
        let windows = [window].compactMap { $0 } + NSApplication.shared.windows
        for window in windows where window.isVisible { window.orderOut(nil) }
        CATransaction.flush() // nothing else is drawn before the wait
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        quitReason.asked(by: NSAppleEventManager.shared().currentAppleEvent, waits: waitingForViewing)
        // Keep the verification process alive to record the real close path.
        if verification?.scenarioID == "about-geometry" || verification?.scenarioID == "unified-finder" {
            return .terminateCancel
        }
        if verification == nil, settings.stopsQuit({ [weak sender] in sender?.terminate(nil) }) {
            return .terminateCancel
        }
        if waitingForViewing { return .terminateLater }
        let complete: () -> Void = { [weak self, weak sender] in
            guard let self, waitingForViewing else { return }
            waitingForViewing = false
            sender?.reply(toApplicationShouldTerminate: true)
        }
        settings.updates.quitIsAccepted()
        guard jellyfinLibrary.flushViewingBeforeQuit(complete) else { return .terminateNow }
        waitingForViewing = true
        _ = client?.dispatch(.setPaused(paused: true))
        // A stalled remote must never prevent quitting. The core commits the
        // profile before attempting the conditional report to the server.
        DispatchQueue.main.asyncAfter(deadline: .now() + 4, execute: complete)
        return .terminateLater
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
    func applicationDockMenu(_ sender: NSApplication) -> NSMenu? { system.makeDockMenu() }
}

/// The bounded smoke the macOS workflows run (`--smoke-test`). Each step is checked
/// against what the session reported and what the video layer counted:
///
/// 1. idle: no render calls before a file is open; the Welcome view shows the seeded
///    Continue watching shelf (`SmokeHistory`);
/// 1a. failed: opening a missing file shows the session's failure card with Retry
///    and Open another, and no alert; Retry opens the file again, which fails
///    again; the fixture is then opened as Finder opens a file
///    (`application(_:open:)`), which shows the loading indicator with its name,
///    and playing media shows no status state;
/// 2. playing: the position and the render calls advance; the open went through the
///    open router (`smokeOpenFailure`) and the Welcome view is gone; Now Playing shows the file
///    as playing video, the display-sleep assertion is held and the system offers the
///    remote commands; the menu bar has its nine menus, Play/Pause from the registry
///    validates enabled and a held Space's auto-repeat toggles nothing, on the
///    focused scrubber and on the video; the pause is sent through the handler the
///    system holds for its pause command;
/// 3. paused: the position holds and the render calls stay flat for two seconds; Now
///    Playing shows the pause and the assertion is released; the resume is sent
///    through the handler for the system's play command;
/// 4. resumed: both advance again;
/// 5. resized: after repeated window resizes Core Animation holds exactly one GL
///    context and has drawn into no context but the layer's own;
/// 6. presented: every frame drawn reported a swap that reached libmpv (the swap
///    count the session returns equals the frames drawn);
/// 7. fitted: once playing, the window has the size the fit gave it, the video
///    view has the video's aspect, and a resize keeps it (checked with step 2);
/// 8. transport controls: they stay up through the paused seconds, hide after the
///    session's idle timeout once playback resumes without activity, take the
///    title bar's traffic lights with them, hand the scrubber's keyboard focus
///    back to the video as they hide, come back on activity with the session's
///    time readout, and are in the snapshots;
/// 9. fullscreen: F and Escape, pressed on the video view, enter and leave
///    native fullscreen through the shortcut table's registry commands, and each
///    reaches the controls as activity;
/// 10. tracks: `]` steps the subtitle size through the shortcut table with the
///    session's readout as a toast, and an added subtitle file becomes the selected
///    external track (checked at the end);
/// 11. Up Next: the fixture plays from a folder holding two copies of it, and the
///    menu bar's Up Next command opens the panel with both, the first marked
///    current, before the snapshots;
/// 12. toast: a volume nudge shows the session's notice as a toast in the top half
///    of the window, clear of captions, and the snapshots show it;
/// 13. closed while playing: teardown runs in order, the system offers no remote
///    command any more, and the app exits.
///
/// The timed steps use one-shot timers; the session state itself arrives through
/// wakeup-driven drains, never through polling.
final class SmokeRun {
    enum Phase {
        case idle, failing, retrying, playing, pausing, holding, resuming, resizing, hiding, titlebar, fullscreen,
             toasting, finished
    }

    private weak var app: PlayerApp?
    private let path: String?
    private var phase = Phase.idle
    private var cancelled = false
    private var pausePosition = 0.0
    private var playingRenders = 0
    private var pausedRenders = 0
    private var resizeRenders = 0
    /// `load_failed` errors while the missing file was opened and retried.
    private var loadFailures = 0
    /// The summary of the status steps for the `OKP_SMOKE` line.
    private var statusSummary = ""
    /// The folder with the two copies of the fixture the smoke plays.
    private var folder: URL?
    /// The copy of the fixture the smoke opens.
    private var opened: String?

    init(app: PlayerApp, path: String?) {
        self.app = app
        self.path = path
    }

    private var renders: Int { app?.video?.videoLayer.counts.renders ?? 0 }

    /// Every step passed.
    var finished: Bool { phase == .finished }

    func cancel() {
        cancelled = true
        if let folder { try? FileManager.default.removeItem(at: folder) }
        folder = nil
    }

    func start() {
        guard let fixture = path else { fail("Smoke needs a media file argument"); return }
        // Two copies of the fixture in a folder of their own: the session lists the
        // folder as a two-item playlist for Up Next.
        let first: String
        do {
            first = try makeTwoItemFolder(from: fixture)
            opened = first
        } catch {
            fail("Could not copy the fixture into a folder of two: \(error)"); return
        }
        after(30) { [self] in
            if phase != .finished { fail("Smoke timed out in phase \(phase) after \(renders) render calls") }
        }
        // Idle: the render context exists, nothing is loaded, nothing may be drawn.
        after(0.6) { [self] in
            guard renders == 0 else { fail("\(renders) render calls while idle"); return }
            if let app, let directory = app.snapshotDirectory {
                guard SmokeSnapshots.captureIcons(in: directory) else {
                    fail("The relocated bundle did not provide its app icon and Welcome tile"); return
                }
            }
            // The Welcome view lists the seeded history while nothing plays.
            if let problem = app?.history.smokeWelcomeFailure(fixture: fixture, snapshotDirectory: app?.snapshotDirectory,
                                                              playerWindow: app?.window) {
                fail(problem); return
            }
            // A file in a folder that does not exist, so no folder listing follows.
            phase = .failing
            app?.play(NSTemporaryDirectory() + "okp-smoke-missing-\(getpid())/missing.mp4")
        }
    }

    /// The app hands over every drained batch. Errors other than the missing
    /// file's load failures fail the smoke.
    func batchArrived(_ batch: EventBatch) {
        guard !cancelled else { return }
        for case .error(let kind, let message, _) in batch.events {
            if kind == .loadFailed && (phase == .failing || phase == .retrying) {
                loadFailures += 1
            } else {
                fail("The session reported an error while \(phase): \(message)")
            }
        }
    }

    /// The failure card is up for the missing file, with its actions and no alert.
    private func failureCardProblem() -> String? {
        guard let app else { return "No app" }
        guard case .failure(let card) = app.statusLayer.display else {
            return "No failure card for the missing file (\(app.statusLayer.display))"
        }
        let overlay = app.statusLayer.overlay
        guard !overlay.cardPanel.isHidden, overlay.titleLabel.stringValue == card.title, !card.title.isEmpty else {
            return "The failure card is not shown"
        }
        guard overlay.button(for: .retry) != nil, overlay.button(for: .openAnother) != nil else {
            return "The failure card has no Retry or Open another"
        }
        guard app.window.attachedSheet == nil else { return "An alert sheet showed with the failure card" }
        guard app.prompt.isHidden else { return "The Open prompt showed over the failure card" }
        return nil
    }

    /// Retry reopened the missing file and it failed again: open the fixture, which
    /// shows the loading indicator with its name.
    private func playFixture() {
        guard let app, let opened else { return }
        if let directory = app.snapshotDirectory { SmokeSnapshots.capture(app.window, in: directory, as: "status") }
        phase = .playing
        // Opened the way Finder's Open With opens a file.
        app.application(NSApplication.shared, open: [URL(fileURLWithPath: opened)])
        let name = (opened as NSString).lastPathComponent
        guard case .progress(let line) = app.statusLayer.display, line.contains(name),
              !app.statusLayer.overlay.progressPanel.isHidden else {
            fail("No loading indicator naming \(name) (\(app.statusLayer.display))"); return
        }
        statusSummary = "status_card=shown_and_retried load_failures=\(loadFailures) loading=shown"
    }

    /// The status layer showed a toast.
    func toastShown(_ text: String) {
        guard phase == .toasting, let app, !cancelled else { return }
        let toast = app.statusLayer.toastView
        guard text.hasPrefix("Volume"), !toast.isHidden, toast.label.stringValue == text else {
            fail("The volume nudge toasted \"\(text)\""); return
        }
        // Captions sit at the bottom of the video; the toast stays in the top half.
        guard let root = app.window.contentView,
              toast.convert(toast.bounds, to: root).minY > root.bounds.midY else {
            fail("The toast is not in the top half of the window"); return
        }
        phase = .finished
        print("OKP_SMOKE \(statusSummary) toast=\(text.replacingOccurrences(of: " ", with: "_"))")
        if let directory = app.snapshotDirectory { SmokeSnapshots.capture(app.window, in: directory, as: "window") }
        // Closing the window during playback runs the real teardown path; the app
        // reports it once teardown has returned.
        app.window.close()
    }

    func sessionChanged(_ snapshot: SessionSnapshot) {
        guard !cancelled else { return }
        let position = snapshot.timePos ?? 0
        switch phase {
        case .failing where loadFailures >= 1:
            if let problem = failureCardProblem() { fail(problem); return }
            phase = .retrying
            app?.statusLayer.overlay.button(for: .retry)?.performClick(nil)
        case .retrying where loadFailures >= 2:
            if let problem = failureCardProblem() { fail(problem); return }
            playFixture()
        case .playing where snapshot.status == .playing && position > 0.7 && renders > 10:
            if let display = app?.statusLayer.display, !display.isClear {
                fail("The status layer shows \(display) during playback"); return
            }
            if let failure = app?.windowBehaviour?.smokeFitFailure(video: snapshot.video) { fail(failure); return }
            if app?.history.showsWelcome == true { fail("The Welcome view stayed up during playback"); return }
            if let opened, let failure = app?.smokeOpenFailure(fixture: opened) { fail(failure); return }
            if let failure = app?.smokeMenuFailure() { fail(failure); return }
            phase = .pausing
            playingRenders = renders
            // Now Playing and the display-sleep assertion, then pause as a media key would.
            if let problem = app?.system.smokeCheckPlayingThenPause() { fail(problem) }
        case .pausing where snapshot.status == .paused:
            phase = .holding
            // Wait for any in-flight render callback or display-link tick from before
            // pause to drain and stay quiet for 0.5 s, then measure two paused seconds.
            let now = ProcessInfo.processInfo.systemUptime
            waitForPauseSettle(startRenders: renders, lastCount: renders, quietSince: now, deadline: now + 3.0)
        case .resuming where snapshot.status == .playing && position > pausePosition + 0.5 && renders > pausedRenders + 5:
            phase = .resizing
            resize()
        default:
            break
        }
    }

    private func waitForPauseSettle(startRenders: Int, lastCount: Int, quietSince: TimeInterval,
                                    deadline: TimeInterval) {
        guard phase == .holding, !cancelled, let app else { return }
        let now = ProcessInfo.processInfo.systemUptime
        let current = renders
        let pacerIdle = app.video?.videoLayer.pacer.with {
            !$0.frameDue && !$0.drawInFlight && !$0.updateScheduled && !$0.linkRunning
        } ?? true
        if current != lastCount || !pacerIdle {
            if now >= deadline {
                fail("Pause rendering did not settle (\(current - startRenders) render calls during settle)")
                return
            }
            after(0.1) { [self] in
                waitForPauseSettle(startRenders: startRenders, lastCount: current, quietSince: now, deadline: deadline)
            }
            return
        }
        if now - quietSince >= 0.5 {
            pausePosition = app.client?.store.snapshot.timePos ?? 0
            pausedRenders = current
            after(2) { [self] in checkPause() }
            return
        }
        after(0.1) { [self] in
            waitForPauseSettle(startRenders: startRenders, lastCount: current, quietSince: quietSince,
                               deadline: deadline)
        }
    }

    private func checkPause() {
        guard let app, let client = app.client else { return }
        let snapshot = client.store.snapshot
        guard snapshot.status == .paused, abs((snapshot.timePos ?? 0) - pausePosition) < 0.12 else {
            fail("Pause did not hold playback position"); return
        }
        guard renders == pausedRenders else {
            fail("\(renders - pausedRenders) render calls in two paused seconds"); return
        }
        // Playing before the pause and paused since: longer than the idle timeout,
        // so controls that hid while paused would be gone by now.
        guard app.osc.isRevealed, !app.osc.panel.isHidden else {
            fail("The transport controls hid while paused"); return
        }
        phase = .resuming
        if let problem = app.system.smokeCheckPausedThenResume() { fail(problem) }
    }

    /// Copy `fixture` twice into a new temporary folder; returns the first copy.
    private func makeTwoItemFolder(from fixture: String) throws -> String {
        let files = FileManager.default
        let source = URL(fileURLWithPath: fixture)
        let folder = files.temporaryDirectory.appendingPathComponent("okp-smoke-\(UUID().uuidString)")
        try files.createDirectory(at: folder, withIntermediateDirectories: true)
        self.folder = folder
        let stem = source.deletingPathExtension().lastPathComponent, ext = source.pathExtension
        let copies = (1...2).map { folder.appendingPathComponent("\(stem) \($0)").appendingPathExtension(ext) }
        for copy in copies { try files.copyItem(at: source, to: copy) }
        return copies[0].path
    }

    private func resize() {
        guard let window = app?.window else { return }
        resizeRenders = renders
        let origin = window.frame.origin
        let sizes = [NSSize(width: 800, height: 500), NSSize(width: 1100, height: 660), NSSize(width: 640, height: 420),
                     NSSize(width: 1000, height: 600), NSSize(width: 720, height: 480), NSSize(width: 960, height: 580)]
        for (index, size) in sizes.enumerated() {
            after(0.1 * Double(index + 1)) { window.setFrame(NSRect(origin: origin, size: size), display: true) }
        }
        after(1.0) { [self] in finish() }
    }

    private func finish() {
        guard let app, app.client != nil, let layer = app.video?.videoLayer, !cancelled else { return }
        let surface = layer.surface
        let use = surface.contextUse
        guard use.held == 1, use.drawnInto == [surface.context] else {
            fail("Core Animation holds \(use.held) GL contexts (\(use.copies) copied, \(use.releases) released) "
                 + "and drew into \(use.drawnInto.count) after resizing"); return
        }
        guard renders > resizeRenders else { fail("No render calls while resizing during playback"); return }
        let counts = layer.counts
        guard counts.swaps == counts.renders else {
            fail("\(counts.swaps) swaps reached libmpv for \(counts.renders) frames drawn"); return
        }
        if let problem = app.tracks.smokeStart(window: app.window) { fail(problem); return }
        phase = .hiding
        // Playing without pointer activity: the controls hide once the idle timeout
        // has passed. The scrubber holds keyboard focus first, as after a click;
        // hidden, it has to give it back to the video.
        app.osc.noteActivity()
        guard app.window.makeFirstResponder(app.osc.scrubber) else {
            fail("The scrubber did not take keyboard focus during playback"); return
        }
        let hideAfter = app.osc.transport?.osc.hideAfter ?? 2.5
        after(hideAfter + 1.5) { [self] in
            if phase == .hiding { fail("The transport controls did not hide during playback") }
        }
    }

    /// The app forwards every show and hide of the transport controls.
    func oscRevealChanged(_ revealed: Bool) {
        guard !revealed, phase == .hiding, !cancelled, let app else { return }
        phase = .titlebar
        guard app.window.firstResponder === app.video else {
            fail("The hidden scrubber kept keyboard focus"); return
        }
        // The title bar's traffic lights fade out with the controls and are hidden
        // once the fade has finished.
        after(0.6) { [self] in controlsHid() }
    }

    private func controlsHid() {
        guard phase == .titlebar, let app, let behaviour = app.windowBehaviour, !cancelled else { return }
        let lights = [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton]
            .compactMap { app.window.standardWindowButton($0) }
        guard !lights.isEmpty, lights.allSatisfy(\.isHidden) else {
            fail("The traffic lights did not hide with the transport controls"); return
        }
        app.osc.noteActivity()
        guard lights.allSatisfy({ !$0.isHidden }) else {
            fail("The traffic lights did not come back with the transport controls"); return
        }
        let elapsed = app.osc.elapsedLabel.stringValue, trailing = app.osc.trailingLabel.title
        guard app.osc.isRevealed, !app.osc.panel.isHidden, elapsed.contains(":"), elapsed != "00:00" else {
            fail("The transport controls did not come back with the time (\(elapsed))"); return
        }
        // Previous and next follow chapters; the chapterless smoke fixture keeps them disabled
        // while the two-item folder playlist remains steppable via PageUp/PageDown and Up Next.
        let items = app.playlist.state.items.count
        let chapterSteps = app.osc.previousButton.isEnabled || app.osc.nextButton.isEnabled
        guard items >= 2, app.playlist.canStep(.next), !chapterSteps else {
            fail("Chapter arrows are \(chapterSteps ? "enabled" : "disabled") on a chapterless clip with \(items) playlist items"); return
        }
        let steps = app.playlist.canStep(.next)
        phase = .fullscreen
        let pressesBefore = app.keyPresses
        let performedBefore = app.commands.performedCounts
        behaviour.smokeFullscreenRoundTrip(timeout: 8) { [weak self] failure in
            guard let self, let app = self.app, let client = app.client, let layer = app.video?.videoLayer,
                  !self.cancelled else { return }
            if let failure { self.fail(failure); return }
            if let problem = app.tracks.smokeFinish() { self.fail(problem); return }
            // F and Escape ran the registry's fullscreen commands through the
            // shortcut table, and the window reported each key press to the
            // transport controls as activity.
            if let failure = app.commands.smokeFullscreenKeysFailure(since: performedBefore) {
                self.fail(failure); return
            }
            let presses = app.keyPresses - pressesBefore
            guard presses >= 2 else {
                self.fail("\(presses) of the F and Escape presses reached the transport controls"); return
            }
            if let directory = app.snapshotDirectory {
                SmokeSnapshots.capture(app.window, in: directory, as: "playing")
            }
            // Up Next, opened through the menu bar's registry command, lists the
            // folder's two copies.
            guard app.commands.run(UpNextController.commandID) == .performed, app.upNext.isShown else {
                self.fail("The menu bar's Up Next command did not open the panel"); return
            }
            if let failure = app.upNext.smokeShowFailure(playlist: app.playlist.state) {
                self.fail(failure); return
            }
            let counts = layer.counts, use = layer.surface.contextUse
            let snapshot = client.store.snapshot
            let pixelFormat = layer.surface.floatColor ? "float16" : "rgba8"
            print("OKP_SMOKE loaded=true progressed=true pause=true resume=true idle_render_calls=0 paused_render_calls=0 "
                  + "render_calls=\(counts.renders) swaps=\(counts.swaps) before_pause=\(self.playingRenders) "
                  + "before_resize=\(self.resizeRenders) ca_contexts_held=\(use.held) ca_context_copies=\(use.copies) "
                  + "draw_contexts=\(use.drawnInto.count) pixel_format=\(pixelFormat) "
                  + "volume=\(Int(snapshot.volume ?? -1)) tracks=\(snapshot.tracks.count) \(behaviour.smokeFitSummary) "
                  + "fullscreen=entered_and_left osc_paused_shown=true osc_auto_hidden=true osc_focus_returned=true "
                  + "osc_titlebar_faded=true osc_key_activity=\(presses) osc_elapsed=\(elapsed) osc_trailing=\(trailing) "
                  + "playlist_items=\(items) osc_steps=\(steps ? "enabled" : "disabled") \(app.tracks.smokeSummary) "
                  + "\(app.upNext.smokeSummary)")
            // One toast before the snapshots: the session confirms a volume nudge.
            self.phase = .toasting
            _ = client.dispatch(.nudgeVolume(delta: -5))
            self.after(3) { [weak self] in
                guard let self, self.phase == .toasting else { return }
                self.fail("The volume nudge showed no toast")
            }
        }
    }

    private func fail(_ message: String) {
        guard !cancelled else { return }
        app?.fail(message)
    }

    private func after(_ seconds: Double, _ body: @escaping () -> Void) {
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { [weak self] in
            guard let self, !self.cancelled else { return }
            body()
        }
    }
}

/// Starts the app. The `ok-player` executable target only calls this.
public enum PlayerLauncher {
    static let startMutedArgument = "--start-muted"
    /// Followed by the time at which the viewer agreed to an update while the film was playing, in
    /// seconds since 1970. The rule for it is in the core (`okp_core::play_on`).
    static let playOnArgument = "--play-on="
    /// Defaults key that turns on the presentation log, for acceptance runs:
    /// `defaults write <bundle id> PresentationLog -bool YES`. The engine then
    /// writes one line a second of presented video frames to
    /// `~/Library/Logs/OK Player/presentation.log`. An `OKP_PRESENTATION_LOG`
    /// set in the environment names the file instead.
    static let presentationLogDefault = "PresentationLog"

    /// Point the engine at the presentation log file when the defaults key asks
    /// for it. Runs before the session, which reads the variable at start.
    static func enablePresentationLogIfRequested(defaults: UserDefaults = .standard) {
        guard defaults.bool(forKey: presentationLogDefault),
              ProcessInfo.processInfo.environment["OKP_PRESENTATION_LOG"] == nil else { return }
        let logs = FileManager.default.urls(for: .libraryDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Logs/OK Player", isDirectory: true)
        try? FileManager.default.createDirectory(at: logs, withIntermediateDirectories: true)
        setenv("OKP_PRESENTATION_LOG", logs.appendingPathComponent("presentation.log").path, 1)
    }

    @MainActor
    public static func run() {
        if let status = UpdateStartProof.runIfRequested(CommandLine.arguments) { exit(status) }
        if let status = DocumentTypeCheck.runIfRequested(CommandLine.arguments) { exit(status) }
        UpdateFirstStart().begin()
        // A malformed verification invocation must never start an ordinary session.
        if CommandLine.arguments.contains(where: { $0.hasPrefix("--verify-") }),
           VerificationOptions.launch == nil {
            fputs("Invalid or incomplete verification arguments.\n", stderr)
            exit(64)
        }
        if !SessionConfig.isPreview { enablePresentationLogIfRequested() }
        Riviera.registerDefaults(in: .standard)
        let application = NSApplication.shared
        // The app bundle is already registered as a regular application by
        // Launch Services. Promote only a bare executable run from the CLI.
        if Bundle.main.bundleURL.pathExtension != "app" {
            application.setActivationPolicy(.regular)
        }
        let delegate = PlayerApp()
        application.delegate = delegate
        withExtendedLifetime(delegate) { application.run() }
    }
}
