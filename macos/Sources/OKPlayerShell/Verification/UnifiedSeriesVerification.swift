import AppKit

@MainActor
extension VerifyRun {
    func verifyUnifiedSeries(_ window: NSWindow) async throws {
        let library = app.jellyfinLibrary
        let welcome = app.history.welcome
        let history = options.profile.appendingPathComponent("data/history.json")
        guard options.permitsUnifiedChecks, options.scenarioID == "unified-series",
              options.fixture.lastPathComponent == "Midnight.mp4",
              let raw = ProcessInfo.processInfo.environment["OKP_VERIFY_JELLYFIN_PORT"],
              let port = UInt16(raw), port > 0, let client = app.client, !client.store.privateSession,
              welcome.entries.isEmpty, library.user == nil, snapshot.source == nil,
              !FileManager.default.fileExists(atPath: history.path) else {
            throw VerifyError("Requires an isolated preview, a fresh profile and the synthetic loopback fixture")
        }
        func capture(_ name: String) async throws {
            try await Task.sleep(for: .milliseconds(350))
            window.contentView?.layoutSubtreeIfNeeded()
            let mode = try await captureUtilityImage(window, name: name)
            observations.append(["name": name, "capture": mode])
        }
        func checkHistory(_ expected: Set<String>) throws {
            let query = HistoryQuery.timeline(search: "", utcOffsetSeconds: 0, limit: 20, remote: library.historyCandidates)
            guard case .history(.page(false, false, _, _, _, let sections))? = client.query(.history(query: query)) else {
                throw VerifyError("Could not read the isolated episode timeline")
            }
            let rows = sections.flatMap(\.entries)
            guard rows.count == expected.count, Set(rows.compactMap(\.remoteId)) == expected,
                  rows.allSatisfy({ $0.nextEpisode != true && $0.state == .finished }) else {
                throw VerifyError("A recommendation became a viewing or a completed episode was lost")
            }
        }
        func finish(_ number: Int, returningTo section: PlayerSection) async throws {
            guard let duration = snapshot.duration, duration >= 24, library.nextEpisode == nil,
                  library.queued.isEmpty, !library.syncEnabled else {
                throw VerifyError("Unexpected episode duration, pre-existing offer, queue or sync setting")
            }
            let opens = app.navigation.openCount
            _ = client.dispatch(.seek(seconds: duration - 1.2, mode: .absolute, precision: .exact))
            try await wait("episode \(number) reached EOF and its Mac point was saved") {
                self.snapshot.source == nil && self.app.navigation.section == section &&
                    library.viewingHistory.contains {
                        $0.episode == number && $0.played == true && $0.device == "Mac"
                    }
            }
            if number == 4 {
                try await wait("the visible offer is for the next unwatched episode") {
                    guard let next = library.nextEpisode, let prompt = self.app.browser.episodePrompt else { return false }
                    return next.episode == 5 && next.season == 1 && next.title == "The Tunnel" &&
                        next.series == "Midnight Line" && next.nextEpisode == true && next.position == 0 &&
                        prompt.window === window && !prompt.isHiddenOrHasHiddenAncestor && !prompt.visibleRect.isEmpty
                }
            }
            try await Task.sleep(for: .milliseconds(750))
            guard snapshot.source == nil, app.navigation.openCount == opens, client.store.playlist.items.isEmpty,
                  library.queued.isEmpty, !library.busy, (number == 4) == (library.nextEpisode != nil) else {
                throw VerifyError("An episode opened or entered the queue without an explicit choice")
            }
        }

        window.setContentSize(CGSize(width: 990, height: 660))
        app.browse(.library)
        library.server = "http://127.0.0.1:\(port)"
        library.username = "Viewer"
        library.connect(password: "fixture")
        try await wait("only episode four has a dated server viewing") {
            library.viewingWritable && !library.loading && library.viewingHistory.count == 1 &&
                library.viewingHistory.first?.episode == 4 && library.viewingHistory.first?.position == 8
        }
        app.browse(.home)
        try await wait("the episode is resumable in Continue") {
            welcome.entries.first?.category == .series && welcome.entries.first?.remoteId != nil &&
                welcome.entries.first?.resumeFrom == 8
        }
        let before = swaps
        welcome.resume(welcome.entries[0])
        try await wait("episode four resumes from the remote point") {
            self.snapshot.source?.isJellyfinStream == true && self.snapshot.status == .playing &&
                (self.snapshot.timePos ?? 0) > 8.5 && self.swaps > before + 2
        }
        try await finish(4, returningTo: .home)
        try await wait("the unwatched next episode is the first Continue card") {
            welcome.entries.first?.nextEpisode == true && welcome.entries.first?.remoteId == library.nextEpisode?.remoteID
        }
        guard let fourthID = library.viewingHistory.first(where: { $0.episode == 4 })?.remoteID,
              let fifthID = library.nextEpisode?.remoteID, fourthID != fifthID else {
            throw VerifyError("The two episodes have no distinct profile identities")
        }
        try checkHistory([fourthID])
        try await capture("series-offer")
        let home = app.history.welcomeView
        guard let prompt = app.browser.episodePrompt,
              !prompt.convert(prompt.bounds, to: nil).intersects(home.convert(home.bounds, to: nil)) else {
            throw VerifyError("The episode choice covers Continue controls")
        }
        try clickEpisodeChoice(window, watch: false)
        try await wait("Back to series opens both episodes without starting either") {
            self.app.navigation.section == .library && !self.app.browser.chrome.local && self.snapshot.source == nil &&
                library.nextEpisode == nil && !library.loading && library.searchTerm == "Midnight Line" &&
                library.items.compactMap(\.episode) == [4, 5] && library.items.first?.played == true &&
                library.items.last?.played == false
        }
        try await capture("series-back")

        guard let fourth = library.items.first, fourth.episode == 4 else { throw VerifyError("Lost episode four") }
        let replay = swaps
        library.selection = fourth
        library.play(fourth, fromStart: true) { [weak self] source, start in self?.app.play(source, resumeFrom: start) }
        try await wait("episode four reopens from the series list") {
            self.snapshot.status == .playing && self.snapshot.source?.isJellyfinStream == true &&
                self.swaps > replay + 2 && (self.snapshot.timePos ?? 9) < 3 && (self.snapshot.duration ?? 0) >= 24
        }
        try await finish(4, returningTo: .library)
        try await capture("series-watch-next")
        let play = swaps
        try clickEpisodeChoice(window, watch: true)
        try await wait("only the Watch episode 5 click starts a new reader from zero") {
            self.snapshot.status == .playing && self.snapshot.source?.isJellyfinStream == true &&
                library.nextEpisode == nil && self.swaps > play + 2 && (self.snapshot.duration ?? 0) >= 24 &&
                (0.2..<3).contains(self.snapshot.timePos ?? -1)
        }
        try await captureMovieSurface(window, "series-episode-five")
        try await finish(5, returningTo: .library)
        try checkHistory([fourthID, fifthID])
        try await wait("both completed episodes show watched badges in the original search") {
            library.items.compactMap(\.episode) == [4, 5] && library.items.allSatisfy { $0.played == true }
        }
        guard library.searchTerm == "Midnight Line", library.nextEpisode == nil,
              !library.viewingHistory.contains(where: { $0.nextEpisode == true }) else {
            throw VerifyError("The series filter was lost or a successor was invented beyond the last episode")
        }
        try await capture("series-end")
        library.signOut()
        guard library.nextEpisode == nil, library.historyCandidates.isEmpty else {
            throw VerifyError("The episode offer outlived the signed-in profile")
        }
        interactionChecks.append(["name": "explicit-next-episode", "after_episode": 4, "played_episode": 5,
                                  "autoplay": false, "back_to_series": true, "no_successor_after_finale": true])
    }

    /// Both buttons share the prompt's bottom row, inset by its 16-point padding.
    /// Route a real mouse pair through this window so covered controls fail the test.
    private func clickEpisodeChoice(_ window: NSWindow, watch: Bool) throws {
        guard let prompt = app.browser.episodePrompt, prompt.window === window, prompt.bounds.width > 160,
              prompt.bounds.height > 50, !prompt.isHiddenOrHasHiddenAncestor else {
            throw VerifyError("The episode prompt is not mounted in the preview window")
        }
        let x = watch ? prompt.bounds.minX + 64 : prompt.bounds.maxX - 64
        let y = prompt.isFlipped ? prompt.bounds.maxY - 27 : prompt.bounds.minY + 27
        let point = prompt.convert(CGPoint(x: x, y: y), to: nil)
        for type: NSEvent.EventType in [.leftMouseDown, .leftMouseUp] {
            guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                                                timestamp: ProcessInfo.processInfo.systemUptime,
                                                windowNumber: window.windowNumber, context: nil,
                                                eventNumber: 0, clickCount: 1, pressure: type == .leftMouseDown ? 1 : 0)
            else { throw VerifyError("Cannot deliver an episode choice click") }
            NSApp.postEvent(event, atStart: false)
        }
    }
}
