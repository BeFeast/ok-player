import AppKit

@MainActor
extension VerifyRun {
    /// Enqueue through the real browser, advance after the last frame and
    /// return to the section that launched the original film.
    func verifyUnifiedQueue(_ window: NSWindow) async throws {
        guard options.permitsUnifiedChecks, let client = app.client, !client.store.privateSession,
              app.history.showsWelcome, app.history.welcome.entries.isEmpty else {
            throw VerifyError("A fresh preview profile is required")
        }
        let copy = options.profile.appendingPathComponent("Second.2024.mov")
        try FileManager.default.copyItem(at: options.fixture, to: copy)
        defer { try? FileManager.default.removeItem(at: copy) }
        let second = MediaSource(kind: .local, location: copy.path)
        app.browse(.history)
        app.play(MediaSource(kind: .local, location: options.fixture.path))
        try await wait("the first movie plays") {
            self.snapshot.status == .playing && (self.snapshot.duration ?? 0) > 60 && self.swaps > 2
        }
        app.browse(.library)
        app.queueNext(second)
        try await wait("the browser queued a second file without replacing the first") {
            self.app.navigation.inCorner && self.snapshot.source?.location == self.options.fixture.path &&
                client.store.playlist.items.last?.source == second
        }
        let chrome = app.browser.chrome
        chrome.queue()
        try await wait("the queue stays inside the browser") {
            chrome.queueShown && chrome.playlist.items.count == 2 && self.app.navigation.inCorner
        }
        guard let target = chrome.playlist.items.last, target.source == second else {
            throw VerifyError("The queued movie changed before removal")
        }
        chrome.removeQueued(1, target)
        try await wait("removing a queued item leaves the playing movie alone") {
            chrome.playlist.items.count == 1 && self.snapshot.status == .playing
        }
        chrome.queueShown = false
        app.queueNext(second)
        try await wait("the second file was queued again") { client.store.playlist.items.count == 2 }
        let start = swaps
        try seekToLastSecond(client)
        try await wait("EOF advances the playlist while browsing") {
            self.snapshot.source == second && self.snapshot.status == .playing && self.swaps > start + 2 &&
                self.app.navigation.inCorner && (self.snapshot.duration ?? 0) > 60
        }
        try await captureMovieSurface(window, "queued-movie")
        try seekToLastSecond(client)
        try await wait("the final frame returns to History") {
            self.snapshot.source == nil && self.app.history.showsInlineHistory && !self.app.navigation.inCorner
        }
        interactionChecks.append(["name": "play-next", "edited_while_browsing": true,
                                  "advanced_once": true, "returned_to_history": true])
    }

    func verifyUnifiedFinder(_ window: NSWindow) async throws {
        guard options.permitsUnifiedChecks, let client = app.client else { throw VerifyError("A preview is required") }
        // Cold launch delivers the file through the delegate before the session
        // exists. Check the held event was drained as a single title, even if
        // the directory contains no other movies.
        guard app.receivedOpenEvent, app.openRouter.held.isEmpty,
              case .opened(.playlist(action: .openTitle(let source, _)), _, _)? = app.openRouter.lastOutcome,
              source.matchesFinderFixture(options.fixture) else {
            throw VerifyError("Finder did not route the held movie as a single title")
        }
        do {
            try await wait("the launch-time open event started the isolated movie") {
                self.app.navigation.externalLaunch && self.snapshot.source == source &&
                    self.snapshot.status == .playing && (self.snapshot.duration ?? 0) > 60 && self.swaps > 2
            }
        } catch {
            throw VerifyError("Finder playback: external=\(app.navigation.externalLaunch) " +
                              "sameSource=\(snapshot.source == source) status=\(snapshot.status.rawValue) " +
                              "duration=\(snapshot.duration ?? 0) swaps=\(swaps) errorCard=\(app.errorShown)")
        }
        guard !client.store.playlist.scanning, client.store.playlist.items.count == 1,
              client.store.playlist.items.first?.source == source else {
            throw VerifyError("The external movie was not the sole queue item")
        }
        try seekToLastSecond(client)
        try await wait("the external single-file window closed after its last frame") {
            self.app.closing && self.app.shuttingDown && !window.isVisible && self.app.client == nil
        }
        interactionChecks.append(["name": "native-open-event", "window_closed_at_eof": true,
                                  "path_alias": source.location != options.fixture.path])
    }

    private func seekToLastSecond(_ client: SessionClient) throws {
        guard let duration = snapshot.duration else { throw VerifyError("No duration") }
        _ = client.dispatch(.seek(seconds: duration - 1.1, mode: .absolute, precision: .exact))
    }
}

extension MediaSource {
    /// The router standardizes local file URLs. The hosted fixture can use
    /// a different system path alias for the very same temporary directory.
    func matchesFinderFixture(_ fixture: URL) -> Bool {
        guard kind == .local, fixture.isFileURL, (location as NSString).isAbsolutePath else { return false }
        return URL(fileURLWithPath: location).resolvingSymlinksInPath().path == fixture.resolvingSymlinksInPath().path
    }
}
