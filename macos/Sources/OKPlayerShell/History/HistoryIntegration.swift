import AppKit
import SwiftUI

/// The idle Welcome and History surfaces, both bound to
/// the session's history (docs/session-abi.md, "Watch history"). The app tells it
/// when the welcome view is due and hands it every drained batch; the session's
/// `history.changed` and `history.private_session` events refresh whichever of the
/// two is on screen.
final class HistoryIntegration: NSObject, NSWindowDelegate {
    let welcome: ContinueWatchingModel
    let page: HistoryPageModel
    /// The Welcome view's hosting view, hidden until `setWelcomeShown(true)`.
    let welcomeView = NSView()
    let firstRun = WelcomeFirstRun()
    let shelfView: NSView
    let historyPane: NSView
    let posters: HistoryPosters
    private(set) var showsWelcome = false
    private(set) var showsHistory = false
    private(set) var showsInlineHistory = false
    private(set) var shelfBounds: [String: HistoryControl] = [:]
    private(set) var pageBounds: [String: HistoryControl] = [:]
    var onInlineHistoryChanged: (Bool) -> Void = { _ in }
    var onHistoryCleared: () -> Void = {}
    var onToast: (String) -> Void = { _ in }
    private(set) var activeAlert: NSAlert?
    private var historyWindow: NSWindow?
    /// The History window, once made.
    var window: NSWindow? { historyWindow }

    /// `open` opens a source with that `resume_from`, `openFile` runs the Open panel,
    /// and `reveal` shows a local file in Finder.
    init(session: HistorySessionLink, open: @escaping (MediaSource, Double?) -> Void,
         openFile: @escaping () -> Void,
         openURL: @escaping () -> Void = {},
         openSettings: @escaping () -> Void = {},
         posters: HistoryPosters = HistoryPosters(),
         pageSize: UInt32 = 24,
         reveal: @escaping (URL) -> Void = { NSWorkspace.shared.activateFileViewerSelecting([$0]) }) {
        let welcome = ContinueWatchingModel(session: session, open: open)
        self.welcome = welcome
        self.posters = posters
        let page = HistoryPageModel(session: session, open: open, reveal: reveal, pageSize: pageSize)
        self.page = page
        let hosts = MainActor.assumeIsolated {
            let shelf = FirstClickHostingView(rootView: WelcomeView(model: welcome, posters: posters))
            let history = FirstClickHostingView(rootView: HistoryView(model: page, posters: posters))
            shelf.sizingOptions = []
            history.sizingOptions = []
            return (shelf, history)
        }
        shelfView = hosts.0
        historyPane = hosts.1
        super.init()
        MainActor.assumeIsolated {
            hosts.0.rootView.onBounds = { [weak self] in self?.shelfBounds = $0 }
            hosts.1.rootView.onBounds = { [weak self] in self?.pageBounds = $0 }
        }
        welcomeView.isHidden = true
        historyPane.isHidden = true
        for view in [firstRun, shelfView, historyPane] {
            view.translatesAutoresizingMaskIntoConstraints = false
            welcomeView.addSubview(view)
            NSLayoutConstraint.activate([
                view.leadingAnchor.constraint(equalTo: welcomeView.leadingAnchor),
                view.trailingAnchor.constraint(equalTo: welcomeView.trailingAnchor),
                view.topAnchor.constraint(equalTo: welcomeView.topAnchor),
                view.bottomAnchor.constraint(equalTo: welcomeView.bottomAnchor),
            ])
        }
        welcome.onOpenFile = openFile
        welcome.onOpenURL = openURL
        firstRun.openButton.onOpen = { [weak welcome] in welcome?.openFile() }
        firstRun.urlButton.onOpen = { [weak welcome] in welcome?.openURL() }
        welcome.onShowHistory = { [weak self] in self?.showHistory() }
        welcome.onShowSettings = openSettings
        welcome.onPrivacyChanged = posters.setPrivate
        page.onPrivacyChanged = posters.setPrivate
        page.onPosterEvict = { [weak posters] path in posters?.evict(path: path) }
        page.onHistoryCleared = { [weak self] in
            self?.posters.clear()
            self?.onHistoryCleared()
        }
        page.onToast = { [weak self] text in self?.onToast(text) }
        page.confirmTrash = { [weak self] entry, confirm in
            self?.confirmMoveToTrash(entry: entry, confirmed: confirm)
        }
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
        NSLayoutConstraint.activate([
            host.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            host.topAnchor.constraint(equalTo: root.safeAreaLayoutGuide.topAnchor),
            host.bottomAnchor.constraint(equalTo: root.bottomAnchor),
        ])
    }

    /// Show or hide the Welcome view; a shelf that comes into view is read again.
    func setWelcomeShown(_ shown: Bool) {
        guard shown != showsWelcome else { return }
        showsWelcome = shown
        welcomeView.isHidden = !shown
        if shown { refreshWelcome() }
        else if showsInlineHistory { hideHistory() }
    }

    func setDropActive(_ active: Bool) {
        firstRun.openButton.dragActive = active
        welcome.dragActive = active
    }

    private func refreshWelcome() {
        welcome.refresh()
        displayWelcome()
    }

    private func displayWelcome() {
        firstRun.isHidden = showsInlineHistory || !welcome.isFirstRun
        firstRun.showProblem(welcome.problem)
        shelfView.isHidden = showsInlineHistory || welcome.isFirstRun
        historyPane.isHidden = !showsInlineHistory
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
        if showsWelcome { refreshWelcome() }
        if showsHistory {
            page.refresh()
            page.refreshPrivacy()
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
        if let historyWindow, historyWindow.isVisible { return historyWindow }
        return welcomeView.window
    }

    private func confirmMoveToTrash(entry: HistoryEntry, confirmed: @escaping () -> Void) {
        let filename = URL(fileURLWithPath: entry.source.location).lastPathComponent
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

    private func confirmClearHistory(from window: NSWindow?, confirmed: @escaping () -> Void) {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Clear watch history?"
        alert.informativeText = "This removes all resume positions, Continue Watching entries, bookmarks and your added chapters. This can’t be undone."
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

    // MARK: History window

    /// File > History…
    func makeMenuItem() -> NSMenuItem {
        let item = NSMenuItem(title: "History…", action: #selector(showHistoryFromMenu(_:)), keyEquivalent: "y")
        item.target = self
        return item
    }

    @objc func showHistoryFromMenu(_ sender: Any?) {
        showHistory()
    }

    /// Replace the idle shelf in place. While playing, File > History leaves
    /// playback visible and opens a separate window.
    func showHistory() {
        if showsWelcome {
            if historyWindow?.isVisible == true { historyWindow?.close() }
            historyShown()
            showsInlineHistory = true
            displayWelcome()
            onInlineHistoryChanged(true)
            welcomeView.window?.makeKeyAndOrderFront(nil)
            return
        }
        let window = historyWindow ?? makeHistoryWindow()
        historyWindow = window
        historyShown()
        window.makeKeyAndOrderFront(nil)
    }

    func hideHistory() {
        if showsInlineHistory {
            showsInlineHistory = false
            showsHistory = false
            _ = welcomeView.window?.makeFirstResponder(nil)
            displayWelcome()
            onInlineHistoryChanged(false)
        } else if historyWindow?.isVisible == true {
            historyWindow?.close()
        }
    }

    /// The History window opened: it lists the session's page from now on.
    func historyShown() {
        showsHistory = true
        page.refresh()
        page.refreshPrivacy()
    }

    func windowWillClose(_ notification: Notification) {
        guard (notification.object as? NSWindow) === historyWindow else { return }
        showsHistory = false
    }

    private func makeHistoryWindow(rememberFrame: Bool = true) -> NSWindow {
        var made: NSWindow?
        let model = page
        MainActor.assumeIsolated {
            let hosting = NSHostingController(rootView: HistoryView(model: model, posters: posters)
                .background(Color(nsColor: .windowBackgroundColor)))
            hosting.sizingOptions = [.minSize]
            made = NSWindow(contentViewController: hosting)
        }
        let window = made ?? NSWindow()
        window.title = "History"
        window.backgroundColor = .windowBackgroundColor
        window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
        window.isReleasedWhenClosed = false
        window.setContentSize(NSSize(width: 640, height: 560))
        window.contentMinSize = NSSize(width: 380, height: 340)
        window.delegate = self
        if rememberFrame { _ = window.setFrameAutosaveName("OKPlayerHistory") }
        return window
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
        guard entries.count == SmokeHistory.seededCount, let card = entries.first,
              card.source == MediaSource(kind: .local, location: fixture) else {
            return "Continue watching lists \(entries.map(\.title)) instead of the seeded history"
                + (welcome.problem.map { " (\($0))" } ?? "")
        }
        if let snapshotDirectory {
            guard let playerWindow else { return "No player window to capture" }
            playerWindow.contentView?.layoutSubtreeIfNeeded()
            guard !welcomeView.bounds.isEmpty else { return "The live Welcome view has no bounds" }
            SmokeSnapshots.capture(playerWindow, in: snapshotDirectory, as: "welcome")
            smokeCaptureFirstRun(playerWindow, directory: snapshotDirectory)
            let window = makeHistoryWindow(rememberFrame: false)
            page.refresh()
            window.center()
            window.orderFront(nil)
            SmokeSnapshots.capture(window, in: snapshotDirectory, as: "history")
            window.close()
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
                                              dispatch: { [weak app] command in app?.client?.dispatch(command) ?? noSession }),
                  open: { [weak app] source, resumeFrom in
                      app?.history.hideHistory()
                      app?.playFromHistory(source, resumeFrom: resumeFrom)
                      app?.window?.makeKeyAndOrderFront(nil)
                  },
                  openFile: { [weak app] in app?.openFile() },
                  openURL: { [weak app] in MainActor.assumeIsolated { app?.openURLSheet() } },
                  openSettings: { [weak app] in app?.showSettings() },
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
            app?.history.hideHistory()
            app?.playInKaraoke(source, resumeFrom: resumeFrom)
            app?.window?.makeKeyAndOrderFront(nil)
        }
        welcome.onOpenInKaraoke = openInKaraoke
        welcome.showsKaraokeBadge = app.verification?.control != "karaoke_history_badge_hidden"
        page.onOpenInKaraoke = openInKaraoke
        page.allowsPagination = app.verification?.control != "history_pagination_disabled"
        page.trashFailureRemovesRowForVerification = app.verification?.control == "history_trash_failure_removes_row"
        onHistoryCleared = { [weak app] in app?.system.clearRecentDocuments() }
        onToast = { [weak app] text in app?.statusLayer.show(toast: text) }
        onInlineHistoryChanged = { [weak app] history in
            app?.dropTarget?.usesInlineHighlight = !history && app?.history.showsWelcome == true
        }
    }
}

extension PlayerApp {
    /// The Welcome view takes the open prompt's place while nothing is loaded.
    func updateWelcome(_ snapshot: SessionSnapshot) {
        let scanning = client?.store.playlist.scanning ?? false
        history.setWelcomeShown(HistoryIntegration.welcomeDue(snapshot, scanning: scanning, errorShown: errorShown))
        dropTarget?.usesInlineHighlight = history.showsWelcome && !history.showsInlineHistory
        if history.showsWelcome { prompt.isHidden = true }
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
