import AppKit

@MainActor
extension VerifyRun {
    private var modesPanel: UpNextPanel { app.upNext.panel }

    private var modesLocalA: URL { options.fixture }
    private var modesLocalB: URL { options.fixture.deletingLastPathComponent().appendingPathComponent("modes-b.mp4") }
    private var modesBadM3u: URL { options.fixture.deletingLastPathComponent().appendingPathComponent("bad.m3u") }

    private func modesLoopbackURL() throws -> String {
        guard let base = options.httpFixture else {
            throw VerifyError("The loopback HTTP fixture is unavailable for queue-modes-m3u")
        }
        return base.appendingPathComponent("modes-url.mp4").absoluteString
    }

    func performQueueModesStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .openQueueModes:
            try await openQueueModes()
        case .checkQueueRepeatOne:
            try await checkQueueRepeatOne()
        case .checkQueueShuffleAll:
            try await checkQueueShuffleAll()
        case .checkQueueShuffleEofAndM3u:
            try await checkQueueShuffleEofAndM3u()
        case .capture:
            guard let name = step.name, step.expect == .queuePanel else {
                throw VerifyError("Queue modes capture lacks a name or panel expectation")
            }
            try await captureQueue(name)
        default:
            throw VerifyError("Unsupported queue modes step \(step.action.rawValue)")
        }
    }

    private func openQueueModes() async throws {
        let urlString = try modesLoopbackURL()
        let before = swaps
        app.application(NSApp, open: [modesLocalA])
        try await wait("modes-a.mp4 playing with 2-item folder playlist") {
            self.snapshot.source?.location == self.modesLocalA.path &&
                self.snapshot.status == .playing && self.swaps > before &&
                !self.modesPanel.list.scanning && self.modesPanel.list.rows.count == 2
        }

        // Append the loopback URL so the queue holds two local entries and one loopback URL.
        _ = app.client?.dispatch(.playlist(action: .queue(
            sources: [MediaSource(kind: .url, location: urlString)], mode: .append
        )))
        try await wait("loopback URL appended to Up Next") {
            self.modesPanel.list.rows.map(\.location) == [self.modesLocalA.path, self.modesLocalB.path, urlString] &&
                self.modesPanel.headingLabel.stringValue == "QUEUE · 3"
        }

        if let area = app.window.screen?.visibleFrame {
            let width = min(1280, area.width)
            let height = min(800, area.height)
            app.window.setFrame(NSRect(x: area.midX - width / 2, y: area.midY - height / 2,
                                       width: width, height: height), display: true)
        }
        app.osc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused before initial Up Next modes capture") { self.snapshot.status == .paused }
        let beforeSeek = swaps
        try seek(1.0)
        try await wait("reference frame at 1.0 s") {
            abs((self.snapshot.timePos ?? -1) - 1.0) <= 0.15 && self.swaps > beforeSeek
        }

        app.upNext.button.performClick(nil)
        guard app.upNext.isShown else { throw VerifyError("Up Next panel did not open") }
        modesPanel.upNextButton.performClick(nil)
        guard modesPanel.selectedTab == .upNext else { throw VerifyError("Up Next tab did not select") }
        app.window.contentView?.layoutSubtreeIfNeeded()

        if modesPanel.list.repeat != .off || modesPanel.list.shuffle || !modesPanel.list.autoAdvance ||
            !modesPanel.list.canSavePlaylist || !modesPanel.saveM3uButton.isEnabled ||
            modesPanel.list.rows.map(\.state) != [.current, .next, .upcoming] {
            failures.append("queue_modes_m3u:initial_state")
        }
    }

    private func checkQueueRepeatOne() async throws {
        modesPanel.repeatButton.performClick(nil)
        try await wait("Repeat cycled to One") {
            self.modesPanel.list.repeat == .one &&
                self.modesPanel.repeatButton.accessibilityLabel() == "Repeat: One"
        }
        if case .commandRegistry(let rows)? = app.client?.query(.commandRegistry(fullscreen: false, miniPlayer: false)) {
            let repeatRow = rows.first { $0.id == "repeat-mode" }
            if repeatRow?.label != "Repeat: One" || repeatRow?.checked != true {
                failures.append("queue_modes_m3u:registry_repeat_one")
            }
        }

        _ = app.client?.dispatch(.setPaused(paused: false))
        try await wait("resumed for Repeat=One EOF") { self.snapshot.status == .playing }
        let duration = snapshot.duration ?? 4.0
        try seek(max(0.5, duration - 0.7))
        try await wait("positioned near EOF for Repeat=One") {
            (self.snapshot.timePos ?? 0) >= duration - 1.1
        }
        try await wait("Repeat=One replayed modes-a.mp4 from start on real EOF") {
            self.snapshot.source?.location == self.modesLocalA.path &&
                self.snapshot.status == .playing &&
                (self.snapshot.timePos ?? 99) < 1.5
        }
    }

    private func checkQueueShuffleAll() async throws {
        let urlString = try modesLoopbackURL()
        modesPanel.repeatButton.performClick(nil)
        try await wait("Repeat cycled to All") { self.modesPanel.list.repeat == .all }

        // Seeded shuffle with seed=5 maps [0, 1, 2] with current=0 to play order [0, 2, 1],
        // placing the NEXT badge on index 2 (modes-url.mp4) rather than index 1 (modes-b.mp4).
        _ = app.client?.dispatch(.playlist(action: .setShuffle(enabled: true, seed: 5)))
        try await wait("seeded shuffle moved NEXT badge to loopback URL") {
            self.modesPanel.list.shuffle &&
                self.modesPanel.list.row(at: 0)?.state == .current &&
                self.modesPanel.list.row(at: 2)?.state == .next &&
                self.modesPanel.list.row(at: 2)?.location == urlString
        }

        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused for shuffled Up Next capture") { self.snapshot.status == .paused }
        let beforeSeek = swaps
        try seek(1.0)
        try await wait("reference frame for shuffled capture") {
            abs((self.snapshot.timePos ?? -1) - 1.0) <= 0.15 && self.swaps > beforeSeek
        }
    }

    private func checkQueueShuffleEofAndM3u() async throws {
        let urlString = try modesLoopbackURL()
        let expectedOrder = [modesLocalA.path, modesLocalB.path, urlString]

        // 1. Real EOF under Repeat=All + seeded Shuffle advances 0 -> 2 (URL) -> 1 (modes-b) -> 0 (wrap).
        _ = app.client?.dispatch(.setPaused(paused: false))
        try await wait("resumed for shuffled EOF") { self.snapshot.status == .playing }
        let durA = snapshot.duration ?? 4.0
        try seek(max(0.5, durA - 0.7))
        try await wait("EOF advanced in shuffled order to loopback URL") {
            self.snapshot.source?.location == urlString &&
                self.snapshot.status == .playing &&
                self.modesPanel.list.currentIndex == 2 &&
                self.modesPanel.list.row(at: 1)?.state == .next
        }

        let durU = snapshot.duration ?? 4.0
        try seek(max(0.5, durU - 0.7))
        try await wait("EOF advanced in shuffled order to modes-b.mp4") {
            self.snapshot.source?.location == self.modesLocalB.path &&
                self.snapshot.status == .playing &&
                self.modesPanel.list.currentIndex == 1 &&
                self.modesPanel.list.row(at: 0)?.state == .next
        }

        let durB = snapshot.duration ?? 4.0
        try seek(max(0.5, durB - 0.7))
        try await wait("Repeat=All wrapped back to modes-a.mp4") {
            self.snapshot.source?.location == self.modesLocalA.path &&
                self.snapshot.status == .playing &&
                self.modesPanel.list.currentIndex == 0
        }

        // 2. Restore linear Repeat=Off and Shuffle=Off via footer toggles.
        modesPanel.shuffleButton.performClick(nil)
        modesPanel.repeatButton.performClick(nil)
        try await wait("Shuffle and Repeat returned to Off") {
            !self.modesPanel.list.shuffle && self.modesPanel.list.repeat == .off &&
                self.modesPanel.list.row(at: 1)?.state == .next
        }

        // 3. Save M3U (without extension to confirm `.m3u` normalization) and verify contents.
        let saveBase = options.profile.appendingPathComponent("saved-queue")
        let savedM3u = options.profile.appendingPathComponent("saved-queue.m3u")
        app.upNext.chooseSavePath = { choose in choose(saveBase) }
        defer { app.upNext.chooseSavePath = nil }
        modesPanel.saveM3uButton.performClick(nil)
        try await wait("saved M3U written to disk") {
            FileManager.default.fileExists(atPath: savedM3u.path)
        }
        let m3uText = try String(contentsOf: savedM3u, encoding: .utf8)
        let lines = m3uText.split(separator: "\n").map(String.init)
        if lines != ["#EXTM3U"] + expectedOrder {
            failures.append("queue_modes_m3u:m3u_contents")
        }

        // 4. A failed scan (empty/unplayable M3U) must preserve usable current playback and queue.
        _ = app.client?.dispatch(.playlist(action: .open(
            sources: [MediaSource(kind: .local, location: modesBadM3u.path)], subtitles: nil
        )))
        try await wait("failed scan settled while keeping current playback") {
            !self.modesPanel.list.scanning &&
                self.snapshot.source?.location == self.modesLocalA.path &&
                self.snapshot.status == .playing &&
                self.modesPanel.list.rows.map(\.location) == expectedOrder
        }

        // 5. Reopen the saved M3U through the app open path and verify exact order + badges.
        // Switch away to modes-b.mp4 first so reopening M3U proves it restores modes-a.mp4 at index 0.
        _ = app.client?.dispatch(.playlist(action: .jump(index: 1)))
        try await wait("jumped to modes-b.mp4 before reopening saved M3U") {
            self.snapshot.source?.location == self.modesLocalB.path && self.snapshot.status == .playing
        }
        app.application(NSApp, open: [savedM3u])
        try await wait("reopened saved M3U restored ordered local and URL sources") {
            self.snapshot.source?.location == self.modesLocalA.path &&
                self.snapshot.status == .playing &&
                !self.modesPanel.list.scanning &&
                self.modesPanel.list.rows.map(\.location) == expectedOrder &&
                self.modesPanel.list.currentIndex == 0 &&
                self.modesPanel.list.row(at: 1)?.state == .next
        }

        // 6. Disable Auto-advance via footer button and let real EOF occur: must stop, never advance.
        modesPanel.autoAdvanceButton.performClick(nil)
        if options.control != "auto_advance_toggle_disabled" {
            try await wait("Auto-advance turned off and NEXT badge cleared") {
                !self.modesPanel.list.autoAdvance &&
                    self.modesPanel.list.rows.allSatisfy { $0.state != .next }
            }
            if case .commandRegistry(let rows)? = app.client?.query(.commandRegistry(fullscreen: false, miniPlayer: false)) {
                let aaRow = rows.first { $0.id == "auto-advance" }
                if aaRow?.label != "Auto-advance: Off" || aaRow?.checked != false {
                    failures.append("queue_modes_m3u:registry_auto_advance_off")
                }
            }
        }

        var advancedToNext = false
        let finalDur = snapshot.duration ?? 4.0
        try seek(max(0.5, finalDur - 0.7))
        try await wait("positioned near EOF with Auto-advance off") {
            (self.snapshot.timePos ?? 0) >= finalDur - 1.1
        }
        try await wait("real EOF settled after disabling Auto-advance") {
            if self.snapshot.source?.location == self.modesLocalB.path {
                advancedToNext = true
                return true
            }
            return self.snapshot.source == nil || (self.snapshot.status == .ended && !self.modesPanel.list.autoAdvance)
        }
        if advancedToNext || snapshot.source?.location == modesLocalB.path {
            failures.append("queue_modes_m3u:auto_advance_stop")
        }
    }
}
