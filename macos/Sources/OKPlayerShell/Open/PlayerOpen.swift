import AppKit

/// The app's ways in for files: File > Open and File > Open Folder, a drop onto the
/// window, and the system's open events. Each goes through the open router.
extension PlayerApp {
    /// Finder's Open With, a double click on a file the app is the default for, a
    /// drop on the Dock icon and files the app is launched with. Events from the
    /// launch arrive before the session exists; the router holds them until then.
    @objc func application(_ application: NSApplication, open urls: [URL]) {
        if !urls.isEmpty {
            receivedOpenEvent = true
        }
        if verification?.scenarioID == "open-files-folders" {
            print("OKP_VERIFY received native Open Documents with \(urls.count) URL(s)")
        }
        var fileURLs: [URL] = []
        for url in urls {
            if HandoffRouter.isOkPlayerURI(url.absoluteString) {
                _ = handoffRouter.handleLink(url.absoluteString, origin: .launchServices)
            } else if HandoffRouter.isWebURL(url.absoluteString) {
                // `open -a "OK Player" https://…` and a browser handoff: the session
                // opens it afresh, replacing whatever card the last attempt left.
                _ = handoffRouter.handleLaunchArgs([url.absoluteString], origin: .launchServices)
            } else {
                fileURLs.append(url)
            }
        }
        if !fileURLs.isEmpty {
            navigation.finderLaunchPending = client == nil && fileURLs.count == 1 && fileURLs[0].isFileURL
            if !open(fileURLs) { navigation.finderLaunchPending = false }
        }
    }

    /// Open `urls` through the router and show the outcome; returns whether
    /// anything was opened (or held for the launch). A choice that opens nothing says nothing to
    /// the session, so the queue of the last launch goes on waiting for its disk. An open that
    /// plays something replaces that queue there.
    @discardableResult
    func open(_ urls: [URL]) -> Bool {
        showOpenOutcome(openRouter.open(urls))
    }

    /// File > Open: several media, subtitle or playlist files.
    @objc func openFile() {
        var formats: OpenFormats?
        if case .openFormats(let answer)? = client?.query(.openFormats) { formats = answer }
        OpenPanelConfiguration.files(formats).present(on: window) { [weak self] urls in self?.open(urls) }
    }

    /// File > Open Folder: one or more folders, played as one playlist.
    @objc func openFolder() {
        var configuration = OpenPanelConfiguration.folders
        if verification?.control == "folder_picker_files_enabled" { configuration.canChooseFiles = true }
        configuration.present(on: window) { [weak self] urls in self?.open(urls) }
    }

    /// File > Open URL… (`⇧⌘O`) and Welcome > Open URL….
    @MainActor
    @objc func openURLSheet() {
        guard let window, window.attachedSheet == nil else { return }
        let state = queryOpenUrlState()
        let panel = OpenURLPanel(
            state: state,
            hostWindow: window,
            planURL: { [weak self] text in self?.planOpenURL(text) ?? .invalid(message: "Enter a valid stream URL") },
            onCandidateChanged: { [weak self] url in _ = self?.client?.dispatch(.prefetchUrl(url: url)) },
            onOpen: { [weak self] url in self?.openURL(url) },
            onOpenLink: { [weak self] uri in _ = self?.handoffRouter.handleLink(uri, origin: .openUrl) }
        )
        panel.invalidReplacesPlaybackForVerification = verification?.control == "open_url_invalid_replaces_playback"
        panel.ignoresToolingMissingForVerification = verification?.control == "youtube_missing_tooling_unhandled"
        openURLPanel = panel
        panel.present(on: window) { [weak self] in self?.openURLPanel = nil }
    }

    /// Open a canonical direct or extractor URL through the shared session.
    func openURL(_ url: String) {
        play(MediaSource(kind: .url, location: url))
        osc.noteActivity()
        window?.makeKeyAndOrderFront(nil)
    }

    /// Validate and open URL text from paste or drag-and-drop without touching
    /// current playback when the input is invalid or `yt-dlp` is unavailable.
    @discardableResult
    func openURLText(_ raw: String) -> Bool {
        if HandoffRouter.isOkPlayerURI(raw) {
            _ = handoffRouter.handleLink(raw, origin: .openUrl)
            return true
        }
        switch planOpenURL(raw) {
        case .playDirect(let url), .playResolved(let url):
            openURL(url)
            return true
        case .toolingMissing(_, let message), .invalid(let message):
            statusLayer.show(toast: message)
            return false
        }
    }

    /// File > Open File Location: validate local file and reveal it in Finder.
    func revealCurrentFileInFinder() {
        switch fileReveal.reveal(source: client?.store.snapshot.source) {
        case .success:
            break
        case .failure(let error):
            statusLayer.show(toast: error.userMessage)
        }
    }

    /// Paste a URL directly onto the player window (`⌘V` when no text input is active).
    func pasteURLFromClipboard() {
        guard let text = NSPasteboard.general.string(forType: .string) else { return }
        _ = openURLText(text)
    }

    func queryOpenUrlState() -> OpenUrlStateView {
        if case .openUrlState(let state)? = client?.query(.openUrlState) {
            return state
        }
        return OpenUrlStateView(
            ytDlpAvailable: false,
            ytDlpHint: "Web page links (YouTube, X and others) need yt-dlp, which isn't installed.",
            placeholder: "https://example.com/video.mkv"
        )
    }

    func planOpenURL(_ text: String) -> OpenUrlPlan {
        if case .openUrlPlan(let plan)? = client?.query(.planOpenUrl(text: text)) {
            return plan
        }
        return .invalid(message: "Enter a valid stream URL")
    }

    private func acceptsDraggedURLText(_ text: String) -> Bool {
        switch planOpenURL(text) {
        case .playDirect, .playResolved, .toolingMissing: return true
        case .invalid: return false
        }
    }

    /// The window's content inside the drop target, which asks the router.
    func makeDropTarget(content: NSView) -> FileDropView {
        let drop = FileDropView(content: content)
        drop.accepts = { [weak self] urls in self?.openRouter.accepts(urls) ?? false }
        drop.perform = { [weak self] urls in self?.dropped(urls) ?? false }
        drop.acceptsURLText = { [weak self] text in self?.acceptsDraggedURLText(text) ?? false }
        drop.performURLText = { [weak self] text in self?.openURLText(text) ?? false }
        drop.onRejection = { [weak self] in self?.showNotice(.nothingToOpen) }
        if verification?.control != "welcome_drop_highlight_disabled" {
            drop.onInlineHighlight = { [weak self] active in self?.history.setDropActive(active) }
        }
        return drop
    }

    /// Files dropped on the window: open them, and bring the transport controls back
    /// like a key press when that opened anything.
    func dropped(_ urls: [URL]) -> Bool {
        let opened = open(urls)
        if opened { osc.noteActivity() }
        return opened
    }

    /// The window's drop target.
    var dropTarget: FileDropView? { window?.contentView as? FileDropView }

    /// Snapshot launch intent before either router consumes its held events.
    /// Even a rejected file or handoff is an explicit launch.
    func connectLaunch(_ session: OpenSession & HandoffSession, arguments: [String], normalProfile: Bool) {
        let lifecycle: OpenSession = session
        let held = receivedOpenEvent || !openRouter.held.isEmpty || handoffRouter.pendingCount > 0
        let args = HandoffRouter.extractLaunchArgs(from: arguments)
        usesQueueResume = normalProfile
        let musicWasOpen = normalProfile && MusicAtQuit.take()
        if normalProfile && (held || !args.isEmpty) {
            _ = lifecycle.dispatch(.discardQueueResume)
        }
        handoffRouter.connect(session)
        connectOpenRouter(session)
        guard !held else { return }
        if let path = args.first {
            if args.contains(where: {
                HandoffRouter.isOkPlayerURI($0) || HandoffRouter.isWebURL($0) || $0.hasPrefix("-")
            }) {
                _ = handoffRouter.handleLaunchArgs(args, origin: .commandLine)
            } else {
                open([URL(fileURLWithPath: path)])
            }
        } else if normalProfile {
            if let argument = arguments.first(where: { $0.hasPrefix(PlayerLauncher.playOnArgument) }) {
                _ = lifecycle.dispatch(.playOn(pressed: String(argument.dropFirst(PlayerLauncher.playOnArgument.count))))
            }
            _ = lifecycle.dispatch(.restoreQueue)
            // A failed update or damaged settings, said just now, are more important.
            if musicWasOpen, statusLayer.toast.text == nil {
                statusLayer.show(toast: MusicAtQuit.text, dwell: Toast.sentenceDwell)
            }
        }
    }

    /// Give the router the session and open what arrived while the app launched;
    /// returns whether anything was.
    @discardableResult
    func connectOpenRouter(_ session: OpenSession) -> Bool {
        let single = navigation.finderLaunchPending && openRouter.held.count == 1
        guard let outcome = openRouter.connect(session, singleTitle: single) else { return false }
        if case .opened(.playlist(action: .openTitle), _, _) = outcome {
            navigation.finderLaunchPending = single
        } else {
            navigation.finderLaunchPending = false
        }
        defer { navigation.finderLaunchPending = false }
        return showOpenOutcome(outcome)
    }

    /// The session's read of an open's folders or playlist files found nothing to
    /// play (its `nothing_playable` error). That open never replaced what was
    /// loaded, which goes on: the window takes back its title, the session's notice
    /// in the same batch says why (a toast), and the session's state keeps reaching
    /// the window and the controls.
    func nothingPlayableFound() {
        window.title = OpenNotice.windowTitle(loaded: client?.store.snapshot.source)
    }

    /// Say why an open played nothing, as a toast (Status/), over playing media and
    /// over the Welcome view alike.
    func showNotice(_ notice: OpenNotice) {
        statusLayer.show(toast: notice.text)
    }

    @discardableResult
    private func showOpenOutcome(_ outcome: OpenOutcome) -> Bool {
        if let notice = OpenNotice(outcome) { showNotice(notice) }
        switch outcome {
        case .opened(_, let result, let title):
            // A refusal is toasted, and a failure the engine reported at once is the
            // session's failure card, as for any open (Status/).
            statusLayer.opened(result)
            switch result {
            case .rejected, .failed, .noOp, .subtitles:
                return false
            case .accepted, .applied, .perform, .history, .chapters, .seekDetails, .screenshot, .clipExport, .saveVideo:
                showOpening(title)
                return true
            }
        case .subtitlesAdded(let results):
            for case .rejected(_, let message) in results { statusLayer.show(toast: message) }
            for case .failed(_, let message) in results { statusLayer.show(toast: message) }
            return results.contains { if case .accepted = $0 { return true } else { return false } }
        case .held:
            return true
        case .nothing:
            return false
        }
    }
}
