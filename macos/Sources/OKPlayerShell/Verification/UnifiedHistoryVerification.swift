import AppKit

/// The stem of movie.mov is a category keyword. The full filename is a
/// text search and also matches the path of a short, uncategorized video.
struct UnifiedHistoryFilter {
    let fixture: MediaSource
    var query: String { URL(fileURLWithPath: fixture.location).lastPathComponent }

    func row(in page: HistoryPageModel) -> HistoryEntry? {
        guard page.search == query, case .sections(let sections) = page.content else { return nil }
        return sections.flatMap(\.entries).first { $0.source == fixture }
    }

    func resume(in page: HistoryPageModel) throws {
        page.setSearch(query)
        guard let entry = row(in: page), entry.isAvailable, entry.state == .progress else {
            throw VerifyError("The filtered History has no resumable row for the fixture")
        }
        page.open(entry, .resume)
    }
}

@MainActor
extension VerifyRun {
    /// A real movie with an audio track and enough room after 120s to seek,
    /// close, resume and browse. Never open a user's history as a fixture.
    func verifyUnifiedHistory(_ window: NSWindow) async throws {
        guard let video = app.video, let client = app.client, let root = window.contentView,
              app.history.showsWelcome, app.history.welcome.entries.isEmpty else {
            throw VerifyError("Use a fresh verification profile")
        }
        let fixture = MediaSource(kind: .local, location: options.fixture.path)
        app.play(fixture, resumeFrom: 120)
        try await wait("fixture plays with a selected audio track") {
            self.snapshot.status == .playing && (self.snapshot.timePos ?? 0) > 120 &&
                self.snapshot.tracks.contains { $0.kind == .audio && $0.selected } && self.swaps > 1
        }
        app.closeMedia()
        try await wait("recorded movie appears on Continue") {
            self.app.history.showsWelcome && self.app.history.welcome.entries.first?.source == fixture
        }
        window.setContentSize(CGSize(width: 1020, height: 670))
        root.layoutSubtreeIfNeeded()
        let entry = app.history.welcome.entries[0]
        try await wait("the resume card displays a decoded poster") {
            self.app.history.shelfBounds["poster:" + entry.id] != nil
        }
        let home = try await captureUtilityImage(window, name: "resume-card")
        observations.append(["name": "resume-card", "capture": home])
        guard (entry.resumeFrom ?? 0) > 119 else { throw VerifyError("Fixture did not cross the resume threshold") }
        try await wait("resume card has a live action") { self.app.history.shelfBounds[entry.id]?.activate != nil }
        app.history.shelfBounds[entry.id]?.activate?()
        try await wait("Continue resumes the movie") {
            self.snapshot.source == fixture && self.snapshot.status == .playing &&
                (self.snapshot.timePos ?? 0) > 119 && video.hasVideo && self.app.osc.seekDetails != nil
        }
        guard let generation = app.osc.seekDetails?.sourceGeneration else { throw VerifyError("No source generation") }
        for section in ["history", "library"] {
            let start = snapshot.timePos ?? 0
            let initialSwaps = swaps
            let audio = snapshot.tracks.first { $0.kind == .audio && $0.selected }?.id
            if section == "history" {
                try pressKey("y", code: 16, focusVideo: false, modifiers: .command, throughApplication: true)
                try await wait("History is inside the movie window", timeout: 3) {
                    self.app.history.showsInlineHistory && self.app.history.historyPane.window === window
                }
            } else {
                try pressKey("j", code: 38, focusVideo: false, modifiers: .command, throughApplication: true)
                try await wait("Library is inside the movie window") {
                    self.app.jellyfinHost?.window === window && self.app.isBrowsingLibrary
                }
                window.setContentSize(CGSize(width: 446, height: 490))
            }
            root.layoutSubtreeIfNeeded()
            try await wait("time and GL swaps advance while browsing") {
                self.swaps > initialSwaps + 4 && (self.snapshot.timePos ?? 0) > start + 0.5
            }
            let rect = video.convert(video.bounds, to: root)
            guard video.window === window, !video.isHiddenOrHasHiddenAncestor, !video.videoLayer.isHidden,
                  rect.width < root.bounds.width * 0.56, root.bounds.contains(rect),
                  rect.midX > root.bounds.midX, rect.midY < root.bounds.midY,
                  audio != nil, snapshot.tracks.first(where: { $0.kind == .audio && $0.selected })?.id == audio
            else { throw VerifyError("Lost the picture, audio track or corner geometry in \(section)") }
            let identity = MediaInfoSheet.clipboardIdentity()
            guard case .mediaInformation(_, _, let information)? =
                client.query(.mediaInformation(appBuild: identity.appBuild, platform: identity.platform)),
                let avsync = information?.stats.flatMap(\.rows).first(where: { $0.label == "A/V Sync" })?.value,
                let drift = avsync.split(separator: " ").first.flatMap({ Double($0) }), abs(drift) < 0.35
            else { throw VerifyError("No synchronized audio clock while browsing " + section) }
            try await captureMovieSurface(window, "corner-" + section)
            interactionChecks.append(["name": section, "start": start, "end": snapshot.timePos ?? 0,
                                      "swaps": swaps - initialSwaps, "width": rect.width, "generation": generation,
                                      "av_sync_seconds": drift, "audio_track": String(describing: audio!)])
            if section == "history" {
                app.browser.move.performClick(nil)
                root.layoutSubtreeIfNeeded()
                guard video.convert(video.bounds, to: root).midX < root.bounds.midX else {
                    throw VerifyError("The corner did not move out of the way")
                }
                app.browser.pause.performClick(nil)
                try await wait("corner pause") { self.snapshot.status == .paused }
                app.browser.pause.performClick(nil)
                try await wait("corner resume") { self.snapshot.status == .playing }
            }
            try clickCommandSurface(at: video.convert(CGPoint(x: video.bounds.midX, y: video.bounds.midY), to: nil))
            try await wait("one click expands the same stream") {
                !self.app.history.showsWelcome && !self.app.isBrowsingLibrary && self.app.video === video &&
                    self.app.client === client && self.snapshot.source == fixture &&
                    self.snapshot.status == .playing && self.app.osc.seekDetails?.sourceGeneration == generation &&
                    video.bounds.width >= root.bounds.width - 1
            }
        }
        window.setContentSize(CGSize(width: 960, height: 610))
        app.history.showHistory()
        let opensBeforeHistory = app.navigation.openCount
        let filter = UnifiedHistoryFilter(fixture: fixture)
        try filter.resume(in: app.history.page)
        // Re-opening the same local fixture keeps PreviewScheduler's sourceGeneration
        // unchanged by design (seek_preview.rs); verify navigation.openCount and full-size playback.
        try await wait("History opens the movie full size") {
            !self.app.history.showsWelcome && !self.app.history.showsInlineHistory &&
                !self.app.navigation.inCorner && self.app.navigation.openCount > opensBeforeHistory &&
                self.snapshot.source == fixture && self.snapshot.status == .playing &&
                video.hasVideo && video.bounds.width >= root.bounds.width - 1
        }
        app.closeMedia()
        try await wait("closing restores the History query") {
            self.snapshot.source == nil && self.app.history.showsInlineHistory &&
                filter.row(in: self.app.history.page) != nil
        }
        let history = options.profile.appendingPathComponent("data/history.json")
        let original = try Data(contentsOf: history)
        app.history.page.setPrivate(true)
        try await wait("private mode clears the shelf and search") {
            client.store.privateSession && self.app.history.welcome.entries.isEmpty &&
                self.app.history.page.search.isEmpty && !self.app.history.showsInlineHistory
        }
        app.play(fixture)
        try await wait("guest starts at the beginning") {
            self.snapshot.status == .playing && (self.snapshot.timePos ?? 30) < 3
        }
        app.closeMedia()
        try await wait("guest close returns to a clean window") {
            self.snapshot.source == nil && self.app.history.showsWelcome && self.app.history.welcome.entries.isEmpty
        }
        let guest = try await captureUtilityImage(window, name: "private-after-close")
        observations.append(["name": "private-after-close", "capture": guest])
        guard try Data(contentsOf: history) == original else { throw VerifyError("Guest changed saved progress") }
        app.history.page.setPrivate(false)
        try await wait("normal session restores the shelf") { self.app.history.welcome.entries.first?.source == fixture }
        app.history.showHistory()
        try filter.resume(in: app.history.page)
        try await wait("History plays before the last frame") {
            self.snapshot.source == fixture && self.snapshot.status == .playing &&
                (self.snapshot.duration ?? 0) > 120 && (self.snapshot.timePos ?? 0) > 119
        }
        guard let duration = snapshot.duration else { throw VerifyError("No fixture duration") }
        guard case .accepted = client.dispatch(.seek(seconds: duration - 1.2, mode: .absolute, precision: .exact)) else {
            throw VerifyError("Seek to the final seconds was refused")
        }
        do {
            try await wait("natural EOF returns to the filtered History with a finished mark") {
                self.snapshot.source == nil && self.app.history.showsInlineHistory &&
                    filter.row(in: self.app.history.page)?.state == .finished
            }
        } catch {
            let page = app.history.page
            let state = filter.row(in: page)?.state.rawValue ?? "missing"
            throw VerifyError("\(error.localizedDescription). Status: \(snapshot.status.rawValue), "
                + "source closed: \(snapshot.source == nil), inline History: \(app.history.showsInlineHistory), "
                + "filter restored: \(page.search == filter.query), row: \(state).")
        }
        try await wait("the finished History row displays its poster") {
            self.app.history.pageBounds["poster:" + entry.id] != nil
        }
        let afterEOF = try await captureUtilityImage(window, name: "returned-after-eof")
        observations.append(["name": "returned-after-eof", "capture": afterEOF])
        app.browse(.home)
        guard app.history.welcome.recent else { throw VerifyError("Finished movie did not switch the shelf to Recent") }
        interactionChecks.append(["name": "close-private-reopen-eof", "unchanged_private_history": true,
                                  "filtered_history": true, "recent": true])
    }
}
