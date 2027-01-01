import AppKit
import SwiftUI

/// The in-window Continue and History surfaces, both bound to
/// the session's history (docs/session-abi.md, "Watch history"). The app tells it
/// when the welcome view is due and hands it every drained batch; the session's
/// `history.changed` and `history.private_session` events refresh whichever of the
/// two is on screen.
final class HistoryIntegration: NSObject {
    let welcome: ContinueWatchingModel
    let page: HistoryPageModel
    /// The Welcome view's hosting view, hidden until `setWelcomeShown(true)`.
    let welcomeView = NSView()
    private var bottom: NSLayoutConstraint?
    private var episodeHeight: CGFloat = 0
    private var musicHeight: CGFloat = 0
    let firstRun = WelcomeFirstRun()
    let shelfView: NSView
    let historyPane: NSView
    let posters: HistoryPosters
    private(set) var showsWelcome = false
    private(set) var showsHistory = false
    private(set) var showsInlineHistory = false
    private(set) var shelfBounds: [String: HistoryControl] = [:]
    private(set) var pageBounds: [String: HistoryControl] = [:]
    var onNavigate: ((PlayerSection) -> Void)?
    var onHistoryCleared: () -> Void = {}
    var onToast: (String) -> Void = { _ in }
    private(set) var activeAlert: NSAlert?
    /// `open` opens a source with that `resume_from`, `openFile` runs the Open panel,
    /// and `reveal` shows a local file in Finder.
    init(session: HistorySessionLink, open: @escaping (MediaSource, Double?) -> Void,
         openFile: @escaping () -> Void,
         openURL: @escaping () -> Void = {},
         openSettings: @escaping () -> Void = {},
         chrome: BrowserChrome? = nil,
         posters: HistoryPosters = HistoryPosters(),
         pageSize: UInt32 = 24,
         mounts: NotificationCenter = NSWorkspace.shared.notificationCenter,
         reveal: @escaping (URL) -> Void = { NSWorkspace.shared.activateFileViewerSelecting([$0]) }) {
        let welcome = ContinueWatchingModel(session: session, open: open)
        chrome?.welcome = welcome
        self.welcome = welcome
        self.posters = posters
        let page = HistoryPageModel(session: session, open: open, reveal: reveal, pageSize: pageSize)
        self.page = page
        let hosts = MainActor.assumeIsolated {
            let shelf = FirstClickHostingView(rootView: WelcomeView(model: welcome, posters: posters, chrome: chrome))
            let history = FirstClickHostingView(rootView: HistoryView(model: page, posters: posters, chrome: chrome))
            shelf.sizingOptions = []
            shelf.safeAreaRegions = []
            history.sizingOptions = []
            return (shelf, history)
        }
        shelfView = hosts.0
        historyPane = hosts.1
        super.init()
        // The entries of its films say Offline until the session is asked about them again.
        mounts.addObserver(self, selector: #selector(volumeMounted), name: NSWorkspace.didMountNotification, object: nil)
        MainActor.assumeIsolated {
            hosts.0.rootView.onBounds = { [weak self] in self?.shelfBounds = $0 }
            hosts.1.rootView.onBounds = { [weak self] in self?.pageBounds = $0 }
        }
        welcomeView.isHidden = true
        firstRun.isHidden = true
        shelfView.isHidden = true
        welcome.shelfVisible = false
        historyPane.isHidden = true
        for view in [firstRun, shelfView, historyPane] {
            view.translatesAutoresizingMaskIntoConstraints = false
            welcomeView.addSubview(view)
            NSLayoutConstraint.activate([
                view.leadingAnchor.constraint(equalTo: welcomeView.leadingAnchor),
                view.trailingAnchor.constraint(equalTo: welcomeView.trailingAnchor),
                // Home runs its artwork behind the top row and reserves the row itself.
                view.topAnchor.constraint(equalTo: welcomeView.topAnchor,
                                          constant: view === shelfView ? 0 : BrowserToolbar.height),
                view.bottomAnchor.constraint(equalTo: welcomeView.bottomAnchor),
            ])
        }
        welcome.onOpenFile = openFile
        welcome.onOpenURL = openURL
        firstRun.openButton.onOpen = { [weak welcome] in welcome?.openFile() }
        firstRun.urlButton.onOpen = { [weak welcome] in welcome?.openURL() }
        firstRun.libraryButton.onOpen = { [weak welcome] in welcome?.onOpenLibrary?() }
        welcome.onShowHistory = { [weak self] in self?.showHistory() }
        welcome.onShowSettings = openSettings
        welcome.onPrivacyChanged = posters.setPrivate
        page.onPrivacyChanged = posters.setPrivate
        page.onPosterEvict = { [weak posters] paths in posters?.evict(paths: paths) }
        page.onHistoryCleared = { [weak self] in
            self?.posters.clear()
            self?.onHistoryCleared()
        }
        page.onToast = { [weak self] text in self?.onToast(text) }
        page.confirmTrash = { [weak self] entry, confirm in
            self?.confirmMoveToTrash(entry: entry, confirmed: confirm)
        }
        page.confirmRemoveMissing = { [weak self] count, confirm in
            self?.confirmRemoveMissing(count: count, confirmed: confirm)
        }
        page.chooseFile = { [weak self] entry, chosen in self?.chooseFile(for: entry, chosen: chosen) }
        page.confirmClear = { [weak self] confirm in
            self?.confirmClearHistory(from: nil, confirmed: confirm)
        }
        page.onBack = { [weak self] in self?.hideHistory() }
        page.onShowSettings = openSettings
    }

    /// Whether the player window shows the Welcome view: nothing is loaded or being
    /// read, and no error is up.
    static func welcomeDue(_ snapshot: SessionSnapshot, scanning: Bool, errorShown: Bool) -> Bool {
        snapshot.source == nil && !scanning && !errorShown
    }

    /// The session attempts playlist advance before publishing its settled
    /// snapshot. An unfinished scan can still find a successor, and an engine
    /// can report EOF with a playback failure that needs the error card.
    static func shouldCloseAtEOF(_ snapshot: SessionSnapshot, scanning: Bool, errorShown: Bool) -> Bool {
        snapshot.status == .ended && snapshot.endReason == .eof && !scanning && !errorShown
    }

    /// The first-run view is centred and the populated shelf is top-aligned.
    func install(in root: NSView) {
        let host = welcomeView
        host.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(host)
        let edge = host.bottomAnchor.constraint(equalTo: root.bottomAnchor)
        bottom = edge
        NSLayoutConstraint.activate([
            host.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            host.topAnchor.constraint(equalTo: root.topAnchor),
            edge,
        ])
    }

    func reserveEpisodeRow(_ visible: Bool) {
        episodeHeight = visible ? 122 : 0
        bottom?.constant = -(episodeHeight + musicHeight)
    }

    func reserveMusicBar(_ height: CGFloat) {
        musicHeight = height
        bottom?.constant = -(episodeHeight + musicHeight)
    }

    /// Show or hide the Welcome view; a shelf that comes into view is read again.
    func setWelcomeShown(_ shown: Bool) {
        let changed = shown != showsWelcome
        showsWelcome = shown
        if !shown {
            if !welcomeView.isHidden { welcomeView.isHidden = true }
            showsInlineHistory = false
            showsHistory = false
            // AppKit restores ancestor visibility during native fullscreen
            // transitions. Keep every hosted surface independently hidden.
            for view in [shelfView, historyPane, firstRun] where !view.isHidden { view.isHidden = true }
            welcome.shelfVisible = false
        } else {
            if changed { refreshWelcome() }
            if welcomeView.isHidden { welcomeView.isHidden = false }
        }
    }

    func setDropActive(_ active: Bool) {
        firstRun.openButton.dragActive = active
        welcome.dragActive = active
    }

    /// Home names the video that waits for Play, on the shelf and on the first-run card.
    func showWaiting(_ waiting: WaitingVideo?) {
        guard welcome.waiting != waiting else { return }
        welcome.waiting = waiting
        firstRun.showWaiting(waiting) { [weak welcome] in welcome?.onPlayWaiting() }
    }

    func refreshWelcome() {
        welcome.refresh()
        displayWelcome()
    }

    private func displayWelcome() {
        firstRun.isHidden = !showsWelcome || showsInlineHistory || !welcome.isFirstRun
        firstRun.setPrivate(welcome.privateSession)
        firstRun.showProblem(welcome.problem)
        let shelfVisible = showsWelcome && !showsInlineHistory && !welcome.isFirstRun
        shelfView.isHidden = !shelfVisible
        welcome.shelfVisible = shelfVisible
        historyPane.isHidden = !showsWelcome || !showsInlineHistory
    }

    /// A drained batch: a history change refreshes what is on screen.
    func sessionChanged(_ batch: EventBatch) {
        let changed = batch.events.contains { event in
            switch event {
            case .history(.changed), .history(.privateSession): return true
            default: return false
            }
        }
        guard changed else { return }
        for case .history(.privateSession(let enabled)) in batch.events {
            posters.setPrivate(enabled)
        }
        refreshShown()
    }

    @objc private func volumeMounted() {
        DispatchQueue.main.async { [weak self] in self?.refreshShown() }
    }

    private func refreshShown() {
        if showsWelcome { refreshWelcome() }
        if showsHistory {
            page.refresh()
            page.refreshPrivacy()
            page.refreshMissing()
        }
    }

    /// Ask for native confirmation before clearing watch history, optionally
    /// attached to a specific window (such as Settings).
    func requestClearHistory(from window: NSWindow? = nil) {
        confirmClearHistory(from: window) { [weak self] in
            self?.page.clearHistory()
        }
    }

    private func confirmationWindow(preferred: NSWindow?) -> NSWindow? {
        if let preferred, preferred.isVisible { return preferred }
        return welcomeView.window
    }

    private func confirmMoveToTrash(entry: HistoryEntry, confirmed: @escaping () -> Void) {
        let filename = (entry.source.location as NSString).lastPathComponent
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Move “\(filename)” to Trash?"
        alert.informativeText = "The file can be recovered from your Trash. Sidecars and other media stay in place."
        let cancel = alert.addButton(withTitle: "Cancel")
        cancel.keyEquivalent = "\r"
        let trash = alert.addButton(withTitle: "Move to Trash")
        trash.keyEquivalent = ""
        trash.hasDestructiveAction = true
        presentConfirmation(alert, preferredWindow: nil, confirmed: confirmed)
    }

    private func confirmRemoveMissing(count: Int, confirmed: @escaping () -> Void) {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = count == 1 ? "Remove 1 missing file from history?"
            : "Remove \(count) missing files from history?"
        alert.informativeText = """
            Their saved positions and bookmarks are removed too. This can’t be undone.

            Nothing on your disk is deleted. Files on drives that aren’t connected stay in history.
            """
        let cancel = alert.addButton(withTitle: "Cancel")
        cancel.keyEquivalent = "\r"
        let remove = alert.addButton(withTitle: "Remove")
        remove.keyEquivalent = ""
        remove.hasDestructiveAction = true
        presentConfirmation(alert, preferredWindow: nil, confirmed: confirmed)
    }

    /// The Find panel opens in the closest folder that is still there. A network disk can take its
    /// time to tell, or for ever: then the panel opens in the home folder.
    private func chooseFile(for entry: HistoryEntry, chosen: @escaping (URL) -> Void) {
        let old = URL(fileURLWithPath: entry.source.location, isDirectory: false)
        ClosestFolder.find(for: old) { [weak self] folder in
            // Without one macOS would choose, perhaps the last one on that very disk.
            self?.chooseFile(replacing: old, in: folder ?? FileManager.default.homeDirectoryForCurrentUser, chosen: chosen)
        }
    }

    private func chooseFile(replacing old: URL, in folder: URL, chosen: @escaping (URL) -> Void) {
        guard showsHistory, let window = confirmationWindow(preferred: nil), window.attachedSheet == nil else { return }
        let panel = NSOpenPanel()
        panel.message = "Where is “\(old.lastPathComponent)” now?"
        panel.prompt = "Choose"
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.directoryURL = folder
        panel.beginSheetModal(for: window) { response in
            guard response == .OK, let url = panel.url else { return }
            chosen(url)
        }
    }

    private func confirmClearHistory(from window: NSWindow?, confirmed: @escaping () -> Void) {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Clear watch history?"
        alert.informativeText = """
            This removes local history, resume positions, bookmarks, your added chapters, what you watched or marked as viewed on the YouTube page, and the list and transcripts of the videos you sent to Scribe. This can’t be undone.

            What Scribe has stays there. Jellyfin keeps its history and progress. Server views may reappear after a refresh. Jellyfin items you hid in OK Player stay hidden until you watch them again or the retention period ends.
            """
        let cancel = alert.addButton(withTitle: "Cancel")
        cancel.keyEquivalent = "\r"
        let clear = alert.addButton(withTitle: "Clear History")
        clear.keyEquivalent = ""
        clear.hasDestructiveAction = true
        presentConfirmation(alert, preferredWindow: window, confirmed: confirmed)
    }

    private func presentConfirmation(_ alert: NSAlert, preferredWindow: NSWindow?, confirmed: @escaping () -> Void) {
        guard let host = confirmationWindow(preferred: preferredWindow) else {
            activeAlert = alert
            let response = alert.runModal()
            activeAlert = nil
            if response == .alertSecondButtonReturn { confirmed() }
            return
        }
        guard host.attachedSheet == nil else { return }
        activeAlert = alert
        alert.beginSheetModal(for: host) { [weak self] response in
            self?.activeAlert = nil
            if response == .alertSecondButtonReturn { confirmed() }
        }
    }

    // MARK: History navigation

    /// File > History…
    func makeMenuItem() -> NSMenuItem {
        let item = NSMenuItem(title: "History…", action: #selector(showHistoryFromMenu(_:)), keyEquivalent: "y")
        item.target = self
        return item
    }

    @objc func showHistoryFromMenu(_ sender: Any?) {
        showHistory()
    }

    func showHistory() {
        if let onNavigate { onNavigate(.history) }
        else { present(.history) }
    }

    func hideHistory() {
        guard showsInlineHistory else { return }
        if let onNavigate { onNavigate(.home) }
        else { present(.home) }
    }

    func present(_ section: PlayerSection) {
        setWelcomeShown(section != .library)
        guard showsWelcome else { return }
        // Inline History keeps the welcome host mounted. Requery on return
        // even when navigation did not go through the window controller.
        if section == .home && showsInlineHistory { welcome.refresh() }
        if section == .history && !showsInlineHistory { page.reopened() }
        showsInlineHistory = section == .history
        showsHistory = showsInlineHistory
        if showsHistory { historyShown(); page.restoreSelection() }
        displayWelcome()
    }

    func historyShown() {
        showsHistory = true
        page.refresh()
        page.refreshPrivacy()
        page.refreshMissing()
    }

    // MARK: Smoke

    /// Smoke, while idle: the Welcome view shows the seeded Continue watching shelf
    /// (`SmokeHistory`) with the fixture's card first, and its baseline snapshots are
    /// written. The smoke then opens the fixture through the open router (Open/), so
    /// the card itself is not activated here; `HistoryModelTests` covers a card's
    /// open. Returns what failed.
    func smokeWelcomeFailure(fixture: String, snapshotDirectory: String?, playerWindow: NSWindow?) -> String? {
        guard showsWelcome, !welcomeView.isHidden else { return "The Welcome view is not shown while nothing plays" }
        let entries = welcome.entries
        guard entries.count == SmokeHistory.seededCount, let card = entries.first, card.state == .finished,
              card.source == MediaSource(kind: .local, location: fixture),
              entries.last?.source == MediaSource(kind: .url, location: SmokeHistory.seededStream) else {
            return "Continue watching lists \(entries.map(\.title)) instead of the seeded history"
                + (welcome.problem.map { " (\($0))" } ?? "")
        }
        if let snapshotDirectory {
            guard let playerWindow else { return "No player window to capture" }
            playerWindow.contentView?.layoutSubtreeIfNeeded()
            guard !welcomeView.bounds.isEmpty else { return "The live Welcome view has no bounds" }
            SmokeSnapshots.capture(playerWindow, in: snapshotDirectory, as: "welcome")
            smokeCaptureFirstRun(playerWindow, directory: snapshotDirectory)
            showHistory()
            playerWindow.contentView?.layoutSubtreeIfNeeded()
            SmokeSnapshots.capture(playerWindow, in: snapshotDirectory, as: "history")
            hideHistory()
            playerWindow.makeKeyAndOrderFront(nil)
        }
        print("OKP_SMOKE welcome=shown continue_watching=\(entries.count) first_card=\(card.state.rawValue)")
        fflush(stdout)
        return nil
    }

    private func smokeCaptureFirstRun(_ window: NSWindow, directory: String) {
        firstRun.isHidden = false
        shelfView.isHidden = true
        defer { displayWelcome() }
        SmokeSnapshots.capture(window, in: directory, as: "first-run")
    }
}

extension HistoryIntegration {
    /// The app's islands: the session behind `app.client`, and opens that go through
    /// `app.playFromHistory` and bring the player window forward.
    convenience init(app: PlayerApp) {
        let noSession = DispatchResult.rejected(reason: .noActiveMedia, message: "There is no playback session.")
        let config = app.verification?.config(shellCommands: []) ?? SessionConfig.forApp()
        let cacheDirectory = app.smoke ? nil : URL(fileURLWithPath: config.cacheDir, isDirectory: true)
        let posterDirectory = cacheDirectory?.appendingPathComponent("history-posters-v1", isDirectory: true)
        self.init(session: HistorySessionLink(query: { [weak app] query in app?.client?.query(query) },
                                              dispatch: { [weak app] command in app?.client?.dispatch(command) ?? noSession },
                                              candidates: { [weak app] in app?.jellyfinLibrary.historyCandidates ?? [] },
                                              playRemote: { [weak app] id, opening, preview in
                                                  MainActor.assumeIsolated { app?.playViewing(id, opening, preview) }
                                              }, enqueue: { [weak app] entry in app?.queueViewing(entry) }),
                  open: { [weak app] source, resumeFrom in
                      app?.playFromHistory(source, resumeFrom: resumeFrom)
                      app?.window?.makeKeyAndOrderFront(nil)
                  },
                  openFile: { [weak app] in app?.openFile() },
                  openURL: { [weak app] in MainActor.assumeIsolated { app?.openURLSheet() } },
                  openSettings: { [weak app] in app?.showSettings() },
                  chrome: app.browser.chrome,
                  posters: HistoryPosters(directory: posterDirectory, urlPosterRoot: cacheDirectory,
                                          canDecode: app.verification?.control != "history_poster_disabled"),
                  pageSize: app.verification?.scenarioID == "history-page" ? VerificationOptions.historyPageSize : 24,
                  reveal: { [weak app] url in
                      guard let app else { return }
                      if case .failure(let error) = app.fileReveal.reveal(fileURL: url) {
                          app.statusLayer.show(toast: error.userMessage)
                      }
                  })
        let openInKaraoke: (MediaSource, Double?) -> Void = { [weak app] source, resumeFrom in
            app?.playInKaraoke(source, resumeFrom: resumeFrom)
            app?.window?.makeKeyAndOrderFront(nil)
        }
        welcome.onOpenInKaraoke = openInKaraoke
        welcome.onOpenLibrary = { [weak app] in MainActor.assumeIsolated { app?.openJellyfinLibrary() } }
        welcome.showsKaraokeBadge = app.verification?.control != "karaoke_history_badge_hidden"
        page.onOpenInKaraoke = openInKaraoke
        page.allowsPagination = app.verification?.control != "history_pagination_disabled"
        page.trashFailureRemovesRowForVerification = app.verification?.control == "history_trash_failure_removes_row"
        posters.library = app.jellyfinLibrary
        page.onRetentionChanged = { [weak app] days in app?.jellyfinLibrary.setViewingRetention(days) }
        onHistoryCleared = { [weak app] in
            app?.jellyfinLibrary.clearViewingHistory()
            if MainActor.assumeIsolated({ app?.jellyfinSubtitleMemory.clear() }) == false {
                app?.jellyfinLibrary.subtitleChoicesRemain()
            }
            MainActor.assumeIsolated { app?.jellyfinStoredSubtitles.forget() }
            app?.system.clearRecentDocuments()
            app?.browser.chrome.youTube?.historyCleared()
            // What is being sent would come back into the list.
            MainActor.assumeIsolated { SubtitleServicesWindow.stopSending() }
            Task { @MainActor in
                if await app?.scribeJobs.clear() == false {
                    app?.statusLayer.show(toast: "History cleared, but not the videos you sent to Scribe")
                }
            }
        }
        onToast = { [weak app] text in app?.statusLayer.show(toast: text) }
        onNavigate = { [weak app] section in
            MainActor.assumeIsolated { app?.browse(section) }
        }
    }
}

/// The smoke's watch history. The bounded smoke (`--smoke-test`) runs its session on
/// a history of its own, in a new temporary directory, so it starts from a known
/// shelf and never touches the user's: a `history.json` in the core's document
/// format (`okp_core::history::History`) holding the fixture, finished so that it
/// opens from the start, and a stream left halfway a day earlier.
enum SmokeHistory {
    static let seededCount = 2
    static let seededStream = "https://example.com/okp-smoke/seeded-talk.mp4"
    /// The directory `config(fixture:)` made, removed by `cleanUp()`.
    private static var directory: URL?

    /// The app's session config, with `shellCommands`, and the history in a seeded
    /// temporary directory.
    static func config(fixture: String?, shellCommands: [String] = []) throws -> SessionConfig {
        var config = SessionConfig.forApp(shellCommands: shellCommands)
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("okp-smoke-history-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        self.directory = directory
        try seed(directory: directory, fixture: fixture, now: Date())
        config.dataDir = directory.path
        config.configDir = directory.appendingPathComponent("config").path
        config.cacheDir = directory.appendingPathComponent("cache").path
        return config
    }

    /// Write the seeded `history.json` into `directory`.
    static func seed(directory: URL, fixture: String?, now: Date) throws {
        let unix = Int64(now.timeIntervalSince1970)
        var files: [String: Any] = [
            seededStream: ["position": 1325.5, "duration": 3120.0, "finished": false,
                           "updated_at_unix": unix - 26 * 3600, "title": "Seeded talk"] as [String: Any],
        ]
        if let fixture {
            files[fixture] = ["position": 0.0, "duration": 12.0, "finished": true,
                              "updated_at_unix": unix - 60] as [String: Any]
        }
        let document: [String: Any] = ["version": 2, "files": files]
        let data = try JSONSerialization.data(withJSONObject: document, options: [.sortedKeys])
        try data.write(to: directory.appendingPathComponent("history.json"), options: .atomic)
    }

    /// Remove the smoke's history once the session is freed.
    static func cleanUp() {
        guard let directory else { return }
        self.directory = nil
        try? FileManager.default.removeItem(at: directory)
    }
}

/// The Welcome and History surfaces act on the click that also activates the
/// window: without this, a click on the gear or a poster while another window
/// or app is key only brings the player forward and the user clicks again.
final class FirstClickHostingView<Content: View>: NSHostingView<Content> {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func hitTest(_ point: NSPoint) -> NSView? {
        // NSHostingView can claim hits while hidden. Welcome and inline History
        // occupy the same bounds, so only the visible host may route the click.
        guard !isHiddenOrHasHiddenAncestor else { return nil }
        return super.hitTest(point)
    }
}
