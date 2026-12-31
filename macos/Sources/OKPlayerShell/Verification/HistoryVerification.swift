import AppKit

extension VerificationOptions {
    // Keep the visible pager inside the hosted runner's viewport while testing
    // the same window expansion as the production page size.
    static let historyPageSize: UInt32 = 4

    var isHistoryScenario: Bool {
        ["history-page", "welcome-resume-shelf", "welcome-private-and-drop",
         "history-privacy-retention", "history-remove-trash-clear"].contains(scenarioID)
    }

    var historyMedia: URL { profile.appendingPathComponent("Fixture media", isDirectory: true) }

    func historyFile(_ title: String) -> URL {
        historyMedia.appendingPathComponent(title).appendingPathExtension("mkv")
    }

    // New entries in both scenarios come from libmpv. Seed one fixed old day
    // and an absent local file so the page can also exercise those projections.
    func prepareHistory() throws {
        if scenarioID == "history-privacy-retention" && phase == "relaunch" {
            return
        }
        let files = FileManager.default
        try files.createDirectory(at: historyMedia, withIntermediateDirectories: true)
        if scenarioID == "welcome-private-and-drop" {
            for title in ["Seeded episode", "Private drop"] {
                try files.linkItem(at: fixture, to: historyFile(title))
            }
            let now = Int64(Date().timeIntervalSince1970)
            let entries: [String: Any] = [
                historyFile("Seeded episode").path: [
                    "position": 7.0, "duration": 18.0, "finished": false, "updated_at_unix": now - 3600,
                ] as [String: Any],
            ]
            let json = try JSONSerialization.data(withJSONObject: ["version": 2, "files": entries], options: [.sortedKeys])
            try json.write(to: profile.appendingPathComponent("data/history.json"), options: .atomic)
            return
        }
        if scenarioID == "history-privacy-retention" {
            for title in ["Current clip", "Old clip", "Private clip", "Recorded clip"] {
                try files.linkItem(at: fixture, to: historyFile(title))
            }
            let now = Int64(Date().timeIntervalSince1970)
            let entries: [String: Any] = [
                historyFile("Current clip").path: [
                    "position": 6.0, "duration": 18.0, "finished": false, "updated_at_unix": now - 3600,
                ] as [String: Any],
                historyFile("Old clip").path: [
                    "position": 9.0, "duration": 18.0, "finished": false, "updated_at_unix": now - 45 * 86_400,
                ] as [String: Any],
            ]
            let json = try JSONSerialization.data(withJSONObject: ["version": 2, "files": entries], options: [.sortedKeys])
            try json.write(to: profile.appendingPathComponent("data/history.json"), options: .atomic)
            return
        }
        if scenarioID == "history-remove-trash-clear" {
            try files.copyItem(at: fixture, to: historyFile("Disposable clip"))
            for title in ["Keep after remove", "Keep after clear"] {
                try files.linkItem(at: fixture, to: historyFile(title))
            }
            let now = Int64(Date().timeIntervalSince1970)
            let entries: [String: Any] = [
                historyFile("Disposable clip").path: [
                    "position": 5.0, "duration": 18.0, "finished": false, "updated_at_unix": now - 60,
                ] as [String: Any],
                historyFile("Keep after remove").path: [
                    "position": 6.0, "duration": 18.0, "finished": false, "updated_at_unix": now - 120,
                ] as [String: Any],
                historyFile("Missing clip").path: [
                    "position": 7.0, "duration": 18.0, "finished": false, "updated_at_unix": now - 180,
                ] as [String: Any],
                historyFile("Keep after clear").path: [
                    "position": 8.0, "duration": 18.0, "finished": false, "updated_at_unix": now - 240,
                ] as [String: Any],
                "https://example.invalid/stream-entry.mp4": [
                    "title": "Stream entry", "position": 9.0, "duration": 18.0, "finished": false,
                    "updated_at_unix": now - 300,
                ] as [String: Any],
            ]
            let json = try JSONSerialization.data(withJSONObject: ["version": 2, "files": entries], options: [.sortedKeys])
            try json.write(to: profile.appendingPathComponent("data/history.json"), options: .atomic)
            return
        }
        let titles = scenarioID == "history-page"
            ? ["Episode 3", "Finished", "Dark fallback", "Archive episode"]
            : ["Episode 1", "Episode 2", "Episode 3", "Finished", "Dark fallback", "Barely started"]
        for title in titles {
            let source = title == "Dark fallback"
                ? fixture.deletingLastPathComponent().appendingPathComponent("history-dark.mkv") : fixture
            try files.linkItem(at: source, to: historyFile(title))
        }
        guard scenarioID == "history-page" else { return }
        let old = 1_700_000_000
        let sources = [
            (historyFile("Missing episode").path, 6.0, false),
            (historyFile("Archive episode").path, 0.0, true),
            ("https://example.invalid/recorded-stream.mp4", 5.0, false),
            ("https://example.invalid/older-stream.mp4", 8.0, false),
        ]
        let entries = Dictionary(uniqueKeysWithValues: sources.enumerated().map { index, source in
            (source.0, ["position": source.1, "duration": 18,
                        "finished": source.2, "updated_at_unix": old - index] as [String: Any])
        })
        let json = try JSONSerialization.data(withJSONObject: ["version": 2, "files": entries], options: [.sortedKeys])
        try json.write(to: profile.appendingPathComponent("data/history.json"), options: .atomic)
    }
}

@MainActor
extension VerifyRun {
    func performHistoryStep(_ step: VerificationScenario.Step) async throws {
        let history = app.history
        switch step.action {
        case .historyPlay:
            try await recordHistory()
        case .historyArrow:
            try await openHistoryFromShelf()
            if options.scenarioID == "history-page" {
                // The page does not wait for the disk: the row changes when that has answered.
                try await wait("the missing file is marked") {
                    self.historyRows.first { $0.title == "Missing episode" }
                        .map { !$0.isAvailable && $0.resumeFrom == nil } == true
                }
            }
            try verifyHistoryRows()
            let rows = historyRows
            guard let key = rows.first?.group, key.hasPrefix("short:"),
                  rows.prefix(2).allSatisfy({ $0.group == key }) else {
                throw VerifyError("The two quick openings did not share a disclosure")
            }
            if !history.page.expanded.contains(key) { try await activateHistory("group:\(key)") }
            try await wait("Quick openings expand to their individual rows") {
                rows.prefix(2).allSatisfy { history.pageBounds[$0.id] != nil }
            }
        case .historyBack:
            try await activateHistory(step.name == "footer" ? "footer-navigation" : "back")
            try await wait("Back returns to the shelf in the same window") {
                !history.showsHistory && !history.shelfView.isHiddenOrHasHiddenAncestor
            }
            if let initial = initialShelfBounds {
                let id = history.welcome.entries.first?.id ?? ""
                guard history.shelfBounds[id] == initial[id],
                      history.shelfBounds["shelf-arrow"] == initial["shelf-arrow"] else {
                    throw VerifyError("Back moved or resized the shelf")
                }
            }
        case .historySearch:
            try await wait("History search is laid out") {
                history.pageBounds["search"] != nil && self.historySearchField(in: history.historyPane) != nil
            }
            guard let field = historySearchField(in: history.historyPane), app.window.makeFirstResponder(field) else {
                throw VerifyError("The visible search field did not accept focus")
            }
            try await wait("History search has a live field editor") {
                self.app.window.firstResponder is NSTextView
            }
            guard let editor = app.window.firstResponder as? NSTextView else {
                throw VerifyError("The visible search field did not take text input")
            }
            editor.insertText("aRcHiVe", replacementRange: editor.selectedRange())
            try await wait("case-insensitive History search projects the archived row") {
                history.page.search == "aRcHiVe" && self.historyRows.map(\.title) == ["Archive episode"]
                    && !history.page.hasMore
            }
        case .historyClear:
            try await activateHistory("clear")
            try await wait("Clear restores the first page") {
                history.page.search.isEmpty && self.historyRows.count == Int(VerificationOptions.historyPageSize)
                    && history.page.hasMore
            }
        case .historyMore:
            let first = historyRows.map(\.id)
            guard first.count == Int(VerificationOptions.historyPageSize), history.page.hasMore else {
                throw VerifyError("Incorrect first History page")
            }
            try await activateHistory("show-more")
            do {
                try await wait("Show more appends rows and reaches the end of history") {
                    self.historyRows.count == 7 && !history.page.hasMore
                }
            } catch {
                failures.append("history_page:pagination")
            }
            guard Array(historyRows.map(\.id).prefix(first.count)) == first else {
                throw VerifyError("Paging reordered or duplicated an existing row")
            }
        case .historyCompact:
            app.window.setContentSize(CGSize(width: 442, height: 580))
            do {
                try await wait("compact History keeps navigation and row actions in bounds") {
                    self.historyGeometryFits()
                }
            } catch {
                let id = historyRows.first?.id ?? ""
                let frames = ["back", "search", id, "actions:\(id)", "footer", "footer-navigation"]
                    .map { history.pageBounds[$0]?.frame ?? .zero }
                throw VerifyError("Compact History \(history.historyPane.bounds) could not fit back, search, first row, actions, footer and navigation: \(frames)")
            }
        case .historyResume:
            guard let first = history.welcome.entries.first, let position = first.resumeFrom, position > 4 else {
                throw VerifyError("The newest card has no saved resume point")
            }
            try await activateHistory(first.id, shelf: true)
            try await wait("clicking the card resumes the original source at its stored position") {
                self.snapshot.source == first.source && self.snapshot.video != nil
                    && (self.snapshot.status == .playing || self.snapshot.status == .paused)
                    && abs((self.snapshot.timePos ?? 0) - position) < 0.7
            }
            _ = app.client?.dispatch(.setPaused(paused: false))
            try await wait("the resumed source plays forward from its saved position") {
                self.snapshot.status == .playing && (self.snapshot.timePos ?? 0) > position + 0.4
            }
            try await closeHistoryMedia()
        case .capture:
            guard let name = step.name, step.expect == .historyEvidence else {
                throw VerifyError("Invalid History checkpoint")
            }
            if ["welcome-private-and-drop", "history-privacy-retention", "history-remove-trash-clear"]
                .contains(options.scenarioID) {
                try await capturePrivacyHistory(name)
            } else {
                try await captureHistory(name)
            }
        case .welcomePrivatePrepare:
            try await runWelcomePrivatePrepare()
        case .welcomePrivateDragEnter:
            try await runWelcomePrivateDragEnter()
        case .welcomePrivateDropPlay:
            try await runWelcomePrivateDropPlay()
        case .historyPrivacySession:
            try await runHistoryPrivacySession()
        case .historyPrivacyRecordAndRetain:
            try await runHistoryPrivacyRecordAndRetain()
        case .historyPrivacyArmRelaunch:
            try await runHistoryPrivacyArmRelaunch()
        case .historyPrivacyRelaunch:
            try await runHistoryPrivacyRelaunch()
        case .historyRemoveAndTrashSheet:
            try await runHistoryRemoveAndTrashSheet()
        case .historyTrashCancelConfirmFail:
            try await runHistoryTrashCancelConfirmFail()
        case .historyClearSheet:
            try await runHistoryClearSheet()
        case .historyClearCancelAndConfirm:
            try await runHistoryClearCancelAndConfirm()
        default:
            throw VerifyError("Unsupported History action \(step.action.rawValue)")
        }
    }

    private func recordHistory() async throws {
        let common: [(String, Double)] = [("Finished", 17.75), ("Dark fallback", 5), ("Episode 3", 7)]
        let more: [(String, Double)] = [("Barely started", 0.4), ("Episode 1", 3), ("Episode 2", 4)]
        let sequence = options.scenarioID == "history-page" ? common : more + common
        for (index, record) in sequence.enumerated() {
            if index > 0 { try await nextHistorySecond() }
            let (title, seconds) = record
            let path = options.historyFile(title).path
            // Replacing a source saves its position through the session's normal
            // open path. Reserve Close Media for the transition back to the shelf.
            app.play(path)
            do {
                try await wait("\(title) is loaded in libmpv") {
                    self.snapshot.source?.location == path && (self.snapshot.duration ?? 0) > 0
                        && (self.snapshot.status == .playing || self.snapshot.status == .paused)
                }
            } catch {
                let duration = snapshot.duration.map { String($0) } ?? "unavailable"
                throw VerifyError("\(error.localizedDescription). Playback state: \(snapshot.status.rawValue), "
                                  + "duration: \(duration).")
            }
            let finishes = title == "Finished"
            _ = app.client?.dispatch(.setPaused(paused: !finishes))
            if finishes {
                try await wait("the completed fixture plays before the first progress save") {
                    self.snapshot.status == .playing && (self.snapshot.timePos ?? 0) > 0.5
                }
                // EOF marks an existing row finished. Save through the normal
                // Pause path before seeking to the end of this short fixture.
                _ = app.client?.dispatch(.setPaused(paused: true))
                try await wait("the completed fixture has a saved progress row") {
                    self.snapshot.status == .paused && (self.savedHistory(title)?["position"] as? Double ?? 0) > 0
                }
                try await nextHistorySecond()
                _ = app.client?.dispatch(.setPaused(paused: false))
                try await wait("the completed fixture resumes playing") { self.snapshot.status == .playing }
            } else {
                try await wait("\(title) is paused") { self.snapshot.status == .paused }
            }
            _ = app.client?.dispatch(.seek(seconds: seconds, mode: .absolute, precision: .exact))
            if finishes {
                try await wait("the completed fixture reaches EOF and is marked finished on disk") {
                    guard self.savedHistory(title)?["finished"] as? Bool == true else { return false }
                    let ended = self.snapshot.status == .ended && self.snapshot.endReason == .eof
                    let returnedToWelcome = self.snapshot.source == nil && self.app.history.showsWelcome
                    return ended || returnedToWelcome
                }
            } else {
                try await wait("\(title) renders at \(seconds) s") {
                    abs((self.snapshot.timePos ?? -1) - seconds) < 0.12
                }
            }
        }
        try await nextHistorySecond()
        try await closeHistoryMedia()
        try await wait("the latest played row is on disk") {
            guard let position = self.savedHistory("Episode 3")?["position"] as? Double else { return false }
            return abs(position - 7) < 0.12
        }
        app.window.setContentSize(CGSize(width: 1120, height: 780))
        app.window.center()
        let shelf = app.history.welcome.entries
        let older = options.scenarioID == "history-page"
            ? ["Archive episode", "recorded-stream", "older-stream"]
            : ["Episode 2", "Episode 1", "Barely started"]
        guard shelf.map(\.title) == ["Episode 3", "Dark fallback", "Finished"] + older,
              app.history.welcome.canExpand,
              app.history.welcome.visible.map(\.title) == ["Episode 3", "Dark fallback", "Finished"],
              shelf[0].state == .progress, abs(shelf[0].progress - 7.0 / 18) < 0.02,
              shelf[2].state == .finished, shelf[2].resumeFrom == nil,
              shelf.filter({ $0.resumeFrom != nil }).count == 4 else {
            throw VerifyError("Home lost viewing order or resume state: \(shelf.map(\.title))")
        }
        if options.scenarioID == "welcome-resume-shelf" {
            guard case .history(.page(_, _, _, _, _, let sections))? =
                    app.client?.query(.history(query: .pageWindow(search: "", utcOffsetSeconds: 0, limit: 20))) else {
                throw VerifyError("The shared History query did not return the saved playback")
            }
            let all = sections.flatMap(\.entries)
            guard all.count == 6, all.filter({ $0.resumeFrom != nil }).count == 4,
                  all.first(where: { $0.title == "Barely started" })?.state == .barely else {
                throw VerifyError("The playback fixture did not create four eligible, one finished and one early entry")
            }
        }
    }

    private func savedHistory(_ title: String) -> [String: Any]? {
        let url = options.profile.appendingPathComponent("data/history.json")
        guard let document = try? Data(contentsOf: url),
              let root = (try? JSONSerialization.jsonObject(with: document)) as? [String: Any],
              let files = root["files"] as? [String: [String: Any]] else { return nil }
        return files[options.historyFile(title).path]
    }

    private func nextHistorySecond() async throws {
        let second = floor(Date().timeIntervalSince1970)
        try await wait("next history clock tick establishes recency") { Date().timeIntervalSince1970 >= second + 1 }
    }

    private func closeHistoryMedia() async throws {
        if snapshot.source != nil { app.closeMedia() }
        try await wait("closed playback and restored idle Welcome") {
            self.snapshot.source == nil && self.app.history.showsWelcome
        }
    }

    private var historyRows: [HistoryEntry] {
        guard case .sections(let sections) = app.history.page.content else { return [] }
        return sections.flatMap(\.entries)
    }

    private func verifyHistoryRows() throws {
        let history = app.history
        let rows = historyRows
        guard let first = rows.first, first.id == history.welcome.entries.first?.id else {
            throw VerifyError("History and Continue watching disagree about the newest source")
        }
        guard options.scenarioID == "history-page", history.page.search.isEmpty else { return }
        let expected = ["Episode 3", "Dark fallback", "Finished", "Missing episode",
                        "Archive episode", "recorded-stream", "older-stream"]
        guard case .sections(let groups) = history.page.content, groups.map(\.bucket) == [.today, .earlier],
              [Int(VerificationOptions.historyPageSize), expected.count].contains(rows.count),
              rows.map(\.title) == Array(expected.prefix(rows.count)),
              rows[2].state == .finished, !rows[3].isAvailable, rows[3].resumeFrom == nil else {
            throw VerifyError("History has unexpected order, grouping or states: \(rows.map(\.title))")
        }
    }

    private func historyGeometryFits() -> Bool {
        let history = app.history
        let extent = CGRect(origin: .zero, size: history.historyPane.bounds.size).insetBy(dx: -0.5, dy: -0.5)
        guard extent.width > 1, extent.width < 510, let first = historyRows.first else { return false }
        return ["back", "search", first.id, "actions:\(first.id)", "footer", "footer-navigation"].allSatisfy {
            guard let rect = history.pageBounds[$0]?.frame else { return false }
            return !rect.isEmpty && extent.contains(rect)
        }
    }

    private func historySearchField(in view: NSView) -> HistorySearchTextField? {
        if let field = view as? HistorySearchTextField { return field }
        return view.subviews.lazy.compactMap { self.historySearchField(in: $0) }.first
    }

    private func openHistoryFromShelf() async throws {
        let history = app.history
        guard history.showsWelcome, !history.showsInlineHistory, !history.welcome.showAll else {
            throw VerifyError("The shelf must be visible before navigating to History")
        }
        let canExpand = history.welcome.canExpand
        try await activateHistory("shelf-arrow", shelf: true)
        if canExpand {
            // With more than three cards this button opens Show All. Exercise
            // its Back action, then use the History menu shortcut from Home.
            try await wait("Show All exposes the fourth card") {
                guard let fourth = history.welcome.entries.dropFirst(3).first else { return false }
                return history.welcome.showAll && history.shelfBounds["featured-preview"] == nil &&
                    history.shelfBounds[fourth.id]?.activate != nil
            }
            try await activateHistory("shelf-arrow", shelf: true)
            try await wait("Back restores the Home preview") {
                !history.welcome.showAll && history.shelfBounds["featured-preview"]?.activate != nil
            }
            try pressKey("y", code: 16, focusVideo: false, modifiers: .command, throughApplication: true)
        }
        try await wait("History takes the idle player surface") { history.showsInlineHistory }
    }

    private func activateHistory(_ id: String, shelf: Bool = false) async throws {
        let history = app.history
        let host = shelf ? history.shelfView : history.historyPane
        try await wait("History control \(id) is laid out and reachable") {
            guard let control = (shelf ? history.shelfBounds : history.pageBounds)[id],
                  control.activate != nil else { return false }
            let rect = control.frame
            return !rect.isEmpty && !host.isHiddenOrHasHiddenAncestor && host.bounds.size.height > rect.midY
                && host.bounds.size.width > rect.midX && rect.midX >= 0 && rect.midY >= 0
        }
        guard let activate = (shelf ? history.shelfBounds : history.pageBounds)[id]?.activate else {
            throw VerifyError("History control \(id) disappeared")
        }
        activate()
    }

    private func captureHistory(_ name: String) async throws {
        let history = app.history
        let onPage = history.showsInlineHistory
        var posterTimeout: [String: Any]?
        if name == "shelf" || name == "history" {
            let newest = history.welcome.entries.first
            let first = newest?.id ?? ""
            let key = "poster:\(first)"
            func hasPosterBounds() -> Bool {
                (onPage ? history.pageBounds : history.shelfBounds)[key] != nil
            }
            do {
                try await wait("actual decoded frame is laid out for the newest record") {
                    hasPosterBounds()
                }
            } catch {
                failures.append(onPage ? "history_page:poster" : "welcome_resume_shelf:poster")
                var diagnostic: [String: Any] = ["bounds_at_timeout": hasPosterBounds()]
                // The cache shows whether a decoded frame is available on disk. SwiftUI's
                // private loaded state is not observable here without changing the view.
                if let newest, newest.source.kind == .local,
                   let fingerprint = HistoryPosters.fingerprint(newest.source.location) {
                    diagnostic["decoded_frame_cached_at_timeout"] = posterCacheFiles().contains(fingerprint + ".png")
                }
                if let window = app.window {
                    let size = window.frame.size
                    let image = await captureCompositor(width: Int((size.width * 2).rounded()),
                                                        height: Int((size.height * 2).rounded()), window: window)
                    if let image {
                        let screenshot = "\(name)-poster-timeout-pre-layout"
                        let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
                        if SmokeSnapshots.write(png, in: options.output.path, as: screenshot) {
                            diagnostic["pre_layout_png"] = screenshot + ".png"
                        }
                    }
                }
                // WindowServer capture suspends, so a preference can arrive before forced layout.
                diagnostic["bounds_before_layout"] = hasPosterBounds()
                app.window?.contentView?.layoutSubtreeIfNeeded()
                diagnostic["bounds_after_layout"] = hasPosterBounds()
                await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                    DispatchQueue.main.async { continuation.resume() }
                }
                diagnostic["bounds_after_main_actor_turn"] = hasPosterBounds()
                posterTimeout = diagnostic
            }
            let dark = history.welcome.entries.first(where: { $0.title == "Dark fallback" })?.id ?? ""
            let bounds = onPage ? history.pageBounds : history.shelfBounds
            // On Welcome the first entry has a dedicated preview and caption.
            // Compare the fallback with the other thumbnail row in that layout.
            let peer = onPage ? first : history.welcome.visible.last?.id
            guard let peer, peer != dark, let peerRect = bounds[peer]?.frame,
                  let darkRect = bounds[dark]?.frame, peerRect.size == darkRect.size,
                  bounds["poster:\(dark)"] == nil else {
                throw VerifyError("The dark fallback changes card/row geometry or displays a black poster")
            }
            if !onPage { initialShelfBounds = bounds }
        }
        try await Task.sleep(nanoseconds: 200_000_000)
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("History lost its live window", blocked: true)
        }
        root.layoutSubtreeIfNeeded()
        guard let image = windowComposite(root: root, video: video, frame: nil),
              let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not capture the History checkpoint at 2×", blocked: true)
        }
        let file = name + ".png"
        try png.write(to: options.output.appendingPathComponent(file))
        let bounds = onPage ? history.pageBounds : history.shelfBounds
        let entries = onPage ? historyRows : Array(history.welcome.visible)
        var observation: [String: Any] = [
            "name": name, "png": file, "capture": "app_composite_2x", "render_scale": 2,
            "surface": onPage ? "history" : "continue-watching", "window_points": dimensions(root.bounds),
            "geometry": bounds.filter { !$0.key.contains(":") }.mapValues { dimensions($0.frame) },
            "rows": entries.map { entry in [
                "title": entry.title, "state": entry.state.rawValue, "progress": entry.progress,
                "available": entry.isAvailable, "poster": bounds["poster:\(entry.id)"] != nil,
            ] as [String: Any] },
        ]
        observation["poster_timeout"] = posterTimeout
        observations.append(observation)
    }

    // MARK: M12 Privacy, Retention, Trash & Clear

    private func posterCacheFiles() -> [String] {
        let dir = options.profile.appendingPathComponent("cache/history-posters-v1", isDirectory: true)
        guard let items = try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil) else {
            return []
        }
        return items.filter { $0.pathExtension == "png" }.map(\.lastPathComponent).sorted()
    }

    private func playAndPauseShortClip(_ title: String, seconds: Double) async throws {
        let path = options.historyFile(title).path
        app.play(path)
        try await wait("\(title) is loaded in libmpv") {
            self.snapshot.source?.location == path && (self.snapshot.duration ?? 0) > 0
                && (self.snapshot.status == .playing || self.snapshot.status == .paused)
        }
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("\(title) is paused") { self.snapshot.status == .paused }
        _ = app.client?.dispatch(.seek(seconds: seconds, mode: .absolute, precision: .exact))
        try await wait("\(title) reached \(seconds) s") {
            abs((self.snapshot.timePos ?? -1) - seconds) < 0.25
        }
        try await closeHistoryMedia()
    }

    private func welcomeDropTarget(_ urls: [URL]) throws -> (FileDropView, VerificationDrag) {
        guard let target = app.dropTarget else { throw VerifyError("No FileDropView drop target") }
        let plane: NSView = app.history.welcome.isFirstRun ? app.history.firstRun : app.history.shelfView
        target.layoutSubtreeIfNeeded()
        let point = CGPoint(x: plane.bounds.midX, y: plane.bounds.midY)
        var hit = target.hitTest(plane.convert(point, to: target.superview))
        while let view = hit, !view.registeredDraggedTypes.contains(.fileURL) { hit = view.superview }
        guard hit === target else { throw VerifyError("Welcome shelf hit did not reach FileDropView") }
        return (target, try VerificationDrag(window: app.window, location: plane.convert(point, to: nil), urls: urls))
    }

    private func runWelcomePrivatePrepare() async throws {
        app.window.setContentSize(CGSize(width: 1120, height: 780))
        app.window.center()
        try await wait("seeded Welcome shelf shows Seeded episode") {
            self.app.history.showsWelcome && self.app.history.welcome.entries.map(\.title) == ["Seeded episode"]
        }
        let seededID = app.history.welcome.entries[0].id
        try await wait("seeded poster decoded and cached before private session") {
            self.app.history.shelfBounds["poster:\(seededID)"] != nil && !self.posterCacheFiles().isEmpty
        }
        let history = app.history
        let shelf = history.shelfView
        guard let footer = history.shelfBounds["footer"]?.frame, let root = app.window.contentView else {
            throw VerifyError("The Welcome footer is unavailable for hit-testing")
        }
        // Sample away from the glyph, within the leading half of the 28-point gear.
        let y = shelf.isFlipped ? footer.midY : shelf.bounds.maxY - footer.midY
        let gearPoint = CGPoint(x: footer.maxX - 48, y: y + 10)
        let point = shelf.convert(gearPoint, to: root.superview)
        guard let hit = root.hitTest(point), hit === shelf || hit.isDescendant(of: shelf) else {
            throw VerifyError("An overlapping view intercepted the Welcome Settings gear")
        }
        let cachedBefore = posterCacheFiles()
        _ = app.commands.run("private-session")
        let turnedPrivate = try await waitUntil(timeout: 2) {
            history.welcome.privateSession && history.welcome.entries.isEmpty
                && !history.firstRun.isHiddenOrHasHiddenAncestor && history.shelfView.isHidden
        }
        if !turnedPrivate {
            failures.append("welcome_private_and_drop:private_guard")
        } else {
            guard case .history(.page(true, _, _, _, _, let sections))? =
                app.client?.query(.history(query: .pageWindow(search: "Seeded", utcOffsetSeconds: 0, limit: 1))),
                  sections.isEmpty else {
                throw VerifyError("A private search returned a previously watched title")
            }
        }
        guard posterCacheFiles() == cachedBefore else {
            throw VerifyError("Toggling Private session changed the poster cache on disk")
        }
    }

    private func runWelcomePrivateDragEnter() async throws {
        let dropFile = options.historyFile("Private drop")
        let (target, sender) = try welcomeDropTarget([dropFile])
        guard target.draggingEntered(sender) == .copy, target.draggingUpdated(sender) == .copy,
              target.prepareForDragOperation(sender), target.highlight.isHidden,
              app.history.welcome.dragActive else {
            throw VerifyError("Valid drag onto Welcome shelf did not activate the inline drop highlight")
        }
        try await wait("The visible drop zone has an active highlight") {
            let history = self.app.history
            if history.welcome.privateSession {
                return !history.firstRun.isHiddenOrHasHiddenAncestor && history.firstRun.openButton.dragActive
                    && !history.firstRun.bounds.isEmpty && history.welcome.entries.isEmpty
            }
            return history.shelfBounds["drop-target"] != nil && history.welcome.dragActive
        }
    }

    private func runWelcomePrivateDropPlay() async throws {
        let dropFile = options.historyFile("Private drop")
        let cachedBefore = posterCacheFiles()
        let (target, cancelSender) = try welcomeDropTarget([dropFile])
        target.draggingExited(cancelSender)
        try await wait("cancelled drag cleared Welcome drop highlight") {
            !self.app.history.welcome.dragActive && self.snapshot.source == nil
        }
        let (dropTarget, dropSender) = try welcomeDropTarget([dropFile])
        guard dropTarget.draggingEntered(dropSender) == .copy, dropTarget.prepareForDragOperation(dropSender),
              dropTarget.performDragOperation(dropSender), dropTarget.highlight.isHidden,
              !app.history.welcome.dragActive else {
            throw VerifyError("Private drop on Welcome did not start playback cleanly")
        }
        dropTarget.draggingEnded(dropSender)
        try await wait("dropped clip plays in libmpv") {
            self.snapshot.source?.location == dropFile.path && (self.snapshot.duration ?? 0) > 0
                && (self.snapshot.status == .playing || self.snapshot.status == .paused)
        }
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("dropped clip is paused") { self.snapshot.status == .paused }
        _ = app.client?.dispatch(.seek(seconds: 6, mode: .absolute, precision: .exact))
        try await wait("dropped clip reached 6 s") { abs((self.snapshot.timePos ?? -1) - 6) < 0.25 }
        try await closeHistoryMedia()
        try await wait("Closing the dropped clip restores the active Welcome surface") {
            let history = self.app.history
            return history.showsWelcome && (history.welcome.privateSession
                ? !history.firstRun.isHiddenOrHasHiddenAncestor : !history.shelfView.isHiddenOrHasHiddenAncestor)
        }
        let recordedDrop = savedHistory("Private drop") != nil
        if recordedDrop {
            if !failures.contains("welcome_private_and_drop:private_guard") {
                failures.append("welcome_private_and_drop:private_guard")
            }
        } else {
            guard savedHistory("Seeded episode")?["position"] as? Double == 7,
                  app.history.welcome.entries.isEmpty, app.history.shelfView.isHidden,
                  posterCacheFiles() == cachedBefore else {
                throw VerifyError("Private drop modified existing history or wrote a new poster")
            }
        }
    }

    private func runHistoryPrivacySession() async throws {
        app.window.setContentSize(CGSize(width: 1120, height: 780))
        app.window.center()
        try await wait("Welcome shelf ready for privacy scenario") {
            self.app.history.showsWelcome && !self.app.history.welcome.entries.isEmpty
        }
        try await openHistoryFromShelf()
        try await wait("History lists Current clip and Old clip") {
            self.app.history.showsInlineHistory
                && self.historyRows.map(\.title) == ["Current clip", "Old clip"]
                && self.app.history.page.retention == .forever
        }
        let historyFile = options.profile.appendingPathComponent("data/history.json")
        let before = try Data(contentsOf: historyFile)
        try await activateHistory("private-toggle")
        try await wait("Private Session hides all previous viewing information") {
            self.app.history.page.privateSession && self.app.history.welcome.entries.isEmpty
                && !self.app.history.firstRun.isHiddenOrHasHiddenAncestor
        }
        try await playAndPauseShortClip("Private clip", seconds: 5)
        app.browser.chrome.select(.history)
        try await wait("History hides saved and private rows") {
            self.app.history.showsInlineHistory && self.app.history.page.privateSession
                && self.app.history.page.content == .empty && self.app.history.page.entryCount == 0
                && self.historyRows.isEmpty
        }
        guard try Data(contentsOf: historyFile) == before else {
            throw VerifyError("Private playback changed the saved history")
        }
    }

    private func runHistoryPrivacyRecordAndRetain() async throws {
        try await activateHistory("private-toggle")
        try await wait("Normal playback restores the existing shelf") {
            !self.app.history.page.privateSession && !self.app.history.welcome.privateSession
                && !self.app.history.welcome.entries.isEmpty
        }
        try await nextHistorySecond()
        try await playAndPauseShortClip("Recorded clip", seconds: 6)
        try await wait("Recorded clip persisted to history.json after leaving Private session") {
            self.savedHistory("Recorded clip") != nil
        }
        if !app.history.showsInlineHistory { try await openHistoryFromShelf() }
        try await wait("History lists Recorded clip, Current clip and Old clip") {
            self.app.history.showsInlineHistory
                && self.historyRows.map(\.title) == ["Recorded clip", "Current clip", "Old clip"]
        }
        app.settings.show(page: .integration, rememberFrame: false)
        try await wait("Settings → Integration opened") {
            self.app.settings.window?.isVisible == true && self.app.settings.window?.selectedPage == .integration
        }
        guard let settingsWindow = app.settings.window else {
            throw VerifyError("Settings window disappeared")
        }
        if options.control == "history_retention_persistence_disabled" {
            let settingsFile = options.profile.appendingPathComponent("config/settings.json")
            app.settings.writeRetention = { [weak app] selection in
                guard let app else { return .failure(SessionClientError(description: "Missing app")) }
                let result = app.settings.saveRetention(selection)
                try? FileManager.default.removeItem(at: settingsFile)
                return result
            }
        }
        guard let index = settingsWindow.shownRetentionOptions.firstIndex(where: { $0.retention == .days30 }) else {
            throw VerifyError("Settings → Integration is missing the 30 days option")
        }
        settingsWindow.retentionPopUp.selectItem(at: index)
        guard let action = settingsWindow.retentionPopUp.action,
              NSApp.sendAction(action, to: settingsWindow.retentionPopUp.target, from: settingsWindow.retentionPopUp) else {
            throw VerifyError("Settings → Integration retention pop-up is not connected")
        }
        try await wait("30 days retention pruned Old clip and updated labels") {
            settingsWindow.shownRetention == .days30
                && self.app.history.page.retention == .days30
                && self.historyRows.map(\.title) == ["Recorded clip", "Current clip"]
                && self.app.history.page.summary.contains("30 days")
                && self.app.history.page.endCap.contains("30 days")
        }
        guard FileManager.default.fileExists(atPath: options.historyFile("Old clip").path) else {
            throw VerifyError("Retention pruning deleted the media file on disk")
        }
    }

    private func runHistoryPrivacyArmRelaunch() async throws {
        app.history.page.setPrivate(true)
        try await wait("Private session armed before relaunch") {
            self.app.history.page.privateSession
        }
    }

    private func runHistoryPrivacyRelaunch() async throws {
        app.window.setContentSize(CGSize(width: 1120, height: 780))
        app.window.center()
        try await wait("Welcome shelf ready after relaunch") {
            self.app.history.showsWelcome && !self.app.history.welcome.entries.isEmpty
        }
        try await openHistoryFromShelf()
        try await wait("History ready after relaunch") {
            self.app.history.showsInlineHistory && !self.historyRows.isEmpty
        }
        guard !app.history.page.privateSession, !app.history.welcome.privateSession else {
            throw VerifyError("Private session persisted across relaunch")
        }
        let retentionKept = app.history.page.retention == .days30
            && app.history.page.summary.contains("30 days")
            && app.history.page.endCap.contains("30 days")
            && historyRows.map(\.title) == ["Recorded clip", "Current clip"]
        if !retentionKept {
            failures.append("history_privacy_retention:relaunch_retention")
        }
        app.settings.show(page: .integration, rememberFrame: false)
        try await wait("Settings → Integration opened after relaunch") {
            self.app.settings.window?.isVisible == true && self.app.settings.window?.selectedPage == .integration
        }
        guard let settingsWindow = app.settings.window else { throw VerifyError("Settings window disappeared") }
        guard !settingsWindow.shownPrivateSession else {
            throw VerifyError("Settings → Integration showed Private session enabled after relaunch")
        }
        if settingsWindow.shownRetention != .days30 && !failures.contains("history_privacy_retention:relaunch_retention") {
            failures.append("history_privacy_retention:relaunch_retention")
        }
        settingsWindow.close()
        app.window.makeKeyAndOrderFront(nil)
    }

    private func runHistoryRemoveAndTrashSheet() async throws {
        app.window.setContentSize(CGSize(width: 1120, height: 780))
        app.window.center()
        try await wait("Welcome shelf ready for remove/trash/clear scenario") {
            self.app.history.showsWelcome && !self.app.history.welcome.entries.isEmpty
        }
        try await openHistoryFromShelf()
        try await wait("History lists all 5 seeded entries") {
            self.app.history.showsInlineHistory && self.historyRows.count == 5
        }
        guard let streamEntry = historyRows.first(where: { $0.source.kind == .url }),
              let keepRemoveEntry = historyRows.first(where: { $0.title == "Keep after remove" }),
              let disposableEntry = historyRows.first(where: { $0.title == "Disposable clip" }) else {
            throw VerifyError("Seeded remove/trash/clear rows are incomplete: \(historyRows.map(\.title))")
        }
        guard !app.history.page.canMoveToTrash(streamEntry), !app.history.page.canReveal(streamEntry) else {
            throw VerifyError("URL row offered Move to Trash or Reveal in Finder")
        }
        app.history.page.remove(keepRemoveEntry)
        try await wait("Keep after remove vanished from History") {
            !self.historyRows.contains(where: { $0.id == keepRemoveEntry.id })
                && self.savedHistory("Keep after remove") == nil
        }
        guard FileManager.default.fileExists(atPath: options.historyFile("Keep after remove").path) else {
            throw VerifyError("Remove from History deleted the file on disk")
        }
        app.history.page.requestMoveToTrash(disposableEntry)
        try await wait("Move to Trash confirmation sheet attached") {
            self.app.window.attachedSheet != nil && self.app.history.activeAlert != nil
        }
        try await expectCancelDefaultSheet(destructive: "Move to Trash")
    }

    /// The confirmation sheet defaults to Cancel (Return) with one destructive secondary button.
    /// Right after `beginSheetModal` AppKit can report the default button's key equivalent as
    /// empty until the sheet becomes key (hosted runs read `""` on Cancel about 1 in 5 times, then
    /// `"\r"`), so the state is logged as first read and given a bounded window to settle; a
    /// failure carries the real titles, key equivalents and key-window state.
    private func expectCancelDefaultSheet(destructive title: String) async throws {
        func describe(_ alert: NSAlert?) -> String {
            guard let alert else { return "no active alert" }
            let buttons = alert.buttons.map { button in
                "\(button.title)[key=\(button.keyEquivalent.debugDescription) destructive=\(button.hasDestructiveAction)]"
            }
            let sheet = app.window.attachedSheet
            return "sheet=\(sheet.map { "\(type(of: $0))" } ?? "nil") key=\(sheet?.isKeyWindow ?? false) "
                + "default=\(sheet?.defaultButtonCell?.title ?? "nil") buttons=\(buttons)"
        }
        func matches(_ alert: NSAlert?) -> Bool {
            guard let alert, alert.buttons.count == 2 else { return false }
            return alert.buttons[0].title == "Cancel" && alert.buttons[0].keyEquivalent == "\r"
                && alert.buttons[1].title == title && alert.buttons[1].hasDestructiveAction
                && alert.buttons[1].keyEquivalent.isEmpty
        }
        print("OKP_VERIFY \(title) sheet as first read: \(describe(app.history.activeAlert))")
        let settled = try await waitUntil(timeout: 2) { matches(self.app.history.activeAlert) }
        guard settled else {
            throw VerifyError("\(title) sheet does not default to Cancel with a destructive secondary button: "
                              + describe(app.history.activeAlert))
        }
    }

    private func runHistoryTrashCancelConfirmFail() async throws {
        let disposablePath = options.historyFile("Disposable clip").path
        guard let cancelAlert = app.history.activeAlert else {
            throw VerifyError("Move to Trash sheet disappeared before Cancel")
        }
        cancelAlert.buttons[0].performClick(nil)
        try await wait("Move to Trash sheet dismissed by Cancel") {
            self.app.window.attachedSheet == nil && self.app.history.activeAlert == nil
        }
        guard FileManager.default.fileExists(atPath: disposablePath),
              historyRows.contains(where: { $0.title == "Disposable clip" }) else {
            throw VerifyError("Cancelling Move to Trash removed the file or history row")
        }
        guard let disposableEntry = historyRows.first(where: { $0.title == "Disposable clip" }) else {
            throw VerifyError("Disposable clip disappeared after Cancel")
        }
        app.history.page.requestMoveToTrash(disposableEntry)
        try await wait("Move to Trash sheet reopened for confirm") {
            self.app.window.attachedSheet != nil && self.app.history.activeAlert != nil
        }
        app.history.activeAlert?.buttons[1].performClick(nil)
        try await wait("Confirmed Move to Trash removed row and moved file") {
            self.app.window.attachedSheet == nil
                && !self.historyRows.contains(where: { $0.id == disposableEntry.id })
                && self.savedHistory("Disposable clip") == nil
        }
        guard !FileManager.default.fileExists(atPath: disposablePath),
              let trashedURL = app.history.page.lastTrashedURL,
              FileManager.default.fileExists(atPath: trashedURL.path) else {
            throw VerifyError("Disposable clip was not moved to a recoverable macOS Trash path")
        }
        // Clean up the disposable fixture from macOS Trash once verified.
        try? FileManager.default.removeItem(at: trashedURL)

        guard let missingEntry = historyRows.first(where: { $0.title == "Missing clip" }) else {
            throw VerifyError("Missing clip row is not present to verify Trash failure")
        }
        app.history.page.requestMoveToTrash(missingEntry)
        try await wait("Move to Trash sheet opened for Missing clip") {
            self.app.window.attachedSheet != nil && self.app.history.activeAlert != nil
        }
        app.history.activeAlert?.buttons[1].performClick(nil)
        try await wait("Failed Move to Trash dismissed sheet and reported error") {
            self.app.window.attachedSheet == nil && self.app.history.page.notice != nil
        }
        let preserved = historyRows.contains(where: { $0.id == missingEntry.id })
            && savedHistory("Missing clip") != nil
        if !preserved {
            failures.append("history_remove_trash_clear:trash_failure_preserves_state")
        }
    }

    private func runHistoryClearSheet() async throws {
        _ = app.commands.run("clear-history")
        try await wait("Clear History confirmation sheet attached") {
            self.app.window.attachedSheet != nil && self.app.history.activeAlert != nil
        }
        try await expectCancelDefaultSheet(destructive: "Clear History")
    }

    private func runHistoryClearCancelAndConfirm() async throws {
        guard let cancelAlert = app.history.activeAlert else {
            throw VerifyError("Clear History sheet disappeared before Cancel")
        }
        let countBefore = historyRows.count
        cancelAlert.buttons[0].performClick(nil)
        try await wait("Clear History sheet dismissed by Cancel") {
            self.app.window.attachedSheet == nil && self.app.history.activeAlert == nil
        }
        guard historyRows.count == countBefore, !app.history.page.cleared else {
            throw VerifyError("Cancelling Clear History modified rows or cleared state")
        }
        let clearsBefore = app.system.recentDocumentClears
        _ = app.commands.run("clear-history")
        try await wait("Clear History sheet reopened for confirm") {
            self.app.window.attachedSheet != nil && self.app.history.activeAlert != nil
        }
        app.history.activeAlert?.buttons[1].performClick(nil)
        try await wait("Confirmed Clear History emptied rows and set cleared state") {
            self.app.window.attachedSheet == nil
                && self.app.history.page.cleared
                && self.app.history.page.content == .empty
                && self.historyRows.isEmpty
        }
        guard app.system.recentDocumentClears > clearsBefore,
              FileManager.default.fileExists(atPath: options.historyFile("Keep after clear").path),
              FileManager.default.fileExists(atPath: options.historyFile("Keep after remove").path) else {
            throw VerifyError("Clear History did not clear recents or deleted media files on disk")
        }
    }

    private func capturePrivacyHistory(_ name: String) async throws {
        if name == "settings-integration" {
            guard let settingsWindow = app.settings.window, settingsWindow.isVisible else {
                throw VerifyError("Settings → Integration window is not visible for capture")
            }
            settingsWindow.contentView?.layoutSubtreeIfNeeded()
            settingsWindow.displayIfNeeded()
            let mode = try await captureSettingsImage(settingsWindow, name: name)
            observations.append([
                "name": name, "png": "\(name).png", "capture": mode, "render_scale": 2,
                "surface": "settings-integration",
                "retention": settingsWindow.shownRetention.rawValue,
                "private_session": settingsWindow.shownPrivateSession,
            ])
            return
        }
        if name == "retention-applied", let settingsWindow = app.settings.window, settingsWindow.isVisible {
            settingsWindow.close()
            app.window.makeKeyAndOrderFront(nil)
        }
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("History lost its live window", blocked: true)
        }
        root.layoutSubtreeIfNeeded()
        app.window.displayIfNeeded()
        let baseImage: CGImage
        if let composed = windowComposite(root: root, video: video, frame: nil) {
            baseImage = composed
        } else {
            throw VerifyError("Could not capture History checkpoint \(name) at 2×", blocked: true)
        }
        let finalImage: CGImage
        if let sheet = app.window.attachedSheet, let sheetRoot = sheet.contentView {
            sheetRoot.layoutSubtreeIfNeeded()
            sheet.displayIfNeeded()
            finalImage = compositeSheet(sheetRoot, onto: baseImage) ?? baseImage
        } else {
            finalImage = baseImage
        }
        guard let png = NSBitmapImageRep(cgImage: finalImage).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode History PNG \(name)", blocked: true)
        }
        let file = name + ".png"
        try png.write(to: options.output.appendingPathComponent(file))
        let onPage = app.history.showsInlineHistory
        let entries = onPage ? historyRows : app.history.welcome.entries
        observations.append([
            "name": name, "png": file, "capture": "app_composite_2x", "render_scale": 2,
            "surface": onPage ? "history" : "continue-watching",
            "private_session": onPage ? app.history.page.privateSession : app.history.welcome.privateSession,
            "retention": app.history.page.retention.rawValue,
            "cleared": app.history.page.cleared,
            "sheet_attached": app.window.attachedSheet != nil,
            "rows": entries.map(\.title),
        ])
    }

    private func compositeSheet(_ sheetRoot: NSView, onto base: CGImage) -> CGImage? {
        let bounds = sheetRoot.bounds
        let sheetW = Int((bounds.width * 2).rounded())
        let sheetH = Int((bounds.height * 2).rounded())
        guard sheetW > 0, sheetH > 0,
              let sheetBitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: sheetW, pixelsHigh: sheetH,
                                                 bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                                 colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else {
            return nil
        }
        sheetBitmap.size = bounds.size
        sheetRoot.effectiveAppearance.performAsCurrentDrawingAppearance {
            sheetRoot.cacheDisplay(in: bounds, to: sheetBitmap)
        }
        guard let sheetImage = sheetBitmap.cgImage,
              let colorSpace = base.colorSpace ?? CGColorSpace(name: CGColorSpace.sRGB),
              let ctx = CGContext(data: nil, width: base.width, height: base.height, bitsPerComponent: 8,
                                  bytesPerRow: 0, space: colorSpace,
                                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else {
            return nil
        }
        let full = CGRect(x: 0, y: 0, width: base.width, height: base.height)
        ctx.draw(base, in: full)
        ctx.setFillColor(CGColor(gray: 0, alpha: 0.22))
        ctx.fill(full)
        let x = (CGFloat(base.width) - CGFloat(sheetW)) / 2
        let y = CGFloat(base.height) - CGFloat(sheetH) - 64
        let sheetRect = CGRect(x: x, y: max(24, y), width: CGFloat(sheetW), height: CGFloat(sheetH))
        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -8), blur: 24, color: CGColor(gray: 0, alpha: 0.45))
        ctx.addPath(CGPath(roundedRect: sheetRect, cornerWidth: 20, cornerHeight: 20, transform: nil))
        ctx.clip()
        ctx.draw(sheetImage, in: sheetRect)
        ctx.restoreGState()
        return ctx.makeImage()
    }
}
