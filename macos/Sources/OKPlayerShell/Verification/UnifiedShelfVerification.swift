import AppKit

@MainActor
extension VerifyRun {
    /// Takes only the temporary legacy-format history made by the preview runner.
    func verifyUnifiedShelf(_ window: NSWindow) async throws {
        let welcome = app.history.welcome
        let page = app.history.page
        let samples = options.profile.appendingPathComponent("samples").path + "/"
        let movies = ["Harbour (2024)", "Hills (2022)", "Birds (2023)", "Sky (2019)"]
        let episodes = (1...4).reversed().map { "Signal.S01E0\($0)" }
        let inspections = (0..<12).map { "Clip \($0)" }
        // Home keeps the newest episode of the series and every short view.
        let homeTitles = movies + [episodes[0]] + inspections
        guard options.permitsUnifiedChecks, !welcome.privateSession, welcome.entries.map(\.title) == homeTitles,
              welcome.entries.allSatisfy({ $0.source.location.hasPrefix(samples) }),
              welcome.entries.prefix(movies.count).allSatisfy({ $0.category == .movie }),
              welcome.entries.suffix(inspections.count).allSatisfy({
                  $0.category == .clip && $0.state == .barely && $0.resumeFrom == nil && $0.recent == true
              }),
              let hero = welcome.entries.first, hero.previewFrom == 68, hero.resumeFrom == 360,
              let series = welcome.entries.first(where: { $0.category == .series }), series.resumeFrom == 280 else {
            throw VerifyError("Expected four movies, the latest episode and twelve short views in viewing order")
        }
        func capture(_ name: String) async throws {
            try await Task.sleep(for: .milliseconds(350))
            window.contentView?.layoutSubtreeIfNeeded()
            let mode = try await captureUtilityImage(window, name: name)
            observations.append(["name": name, "capture": mode])
        }
        func rows() -> [HistoryEntry] {
            if case .sections(let sections) = page.content { return sections.flatMap(\.entries) }
            return []
        }
        window.setContentSize(CGSize(width: 1010, height: 680))
        try await wait("all three covers have loaded") {
            welcome.visible.allSatisfy { self.app.history.shelfBounds["poster:" + $0.id] != nil }
        }
        try await capture("three-covers")
        app.history.shelfBounds["shelf-arrow"]?.activate?()
        // The lazy grid only mounts visible rows. Check the first short view
        // alongside all four movies and the show, and verify the full model.
        try await wait("Show All includes the first short view after the movies and the series") {
            welcome.showAll && welcome.entries.map(\.title) == homeTitles &&
                welcome.entries.prefix(movies.count + 2).allSatisfy { self.app.history.shelfBounds[$0.id]?.activate != nil }
        }
        try await capture("all-covers")
        welcome.hide(series)
        try await wait("hiding the series preserves the movies and short views") {
            welcome.entries.map(\.title) == movies + inspections && self.app.history.shelfBounds[series.id] == nil
        }
        try await chooseSource(.history, window: window)
        try await wait("the two History disclosures are live") {
            rows().map(\.title) == movies + episodes + inspections &&
                self.app.history.pageBounds.keys.filter { $0.hasPrefix("group:") }.count == 2
        }
        let grouped = HistoryCluster.rows(rows())
        guard let clips = grouped.first(where: { $0.key?.hasPrefix("short:") == true }),
              let clipsKey = clips.key, clips.entries.map(\.title) == inspections,
              let show = grouped.first(where: { $0.key?.hasPrefix("series:") == true }),
              show.entries.map(\.title) == episodes, show.entries[0].resumeFrom == series.resumeFrom,
              show.entries.allSatisfy({ $0.hiddenFromContinue == true }) else {
            throw VerifyError("Hidden episodes or the twelve short views were lost")
        }
        try await capture("groups")
        app.history.pageBounds["group:" + clipsKey]?.activate?()
        try await wait("short views expand into playable rows") {
            page.expanded.contains(clipsKey) && self.app.history.pageBounds[clips.entries[0].id] != nil
        }
        try await capture("short-views")
        page.setCategory(.movie)
        guard rows().count == 4 else { throw VerifyError("Movie filter returned non-movies") }
        page.setSearch("вчера на телевизоре")
        guard rows().isEmpty, page.summary.contains("TV") else { throw VerifyError("Unknown TV was invented") }
        page.setSearch("вчера на Mac")
        guard rows().count == 4 else { throw VerifyError("Local movie or date filter failed") }
        try await capture("filters")
        page.clearFilters()
        page.setSearch("")
        page.open(hero, .resume, preview: true)
        try await wait("the short viewing point plays instead of the main mark") {
            self.snapshot.status == .playing && abs((self.snapshot.timePos ?? 0) - 68) < 3
        }
        app.osc.noteActivity()
        try await chooseSource(.jellyfin, window: window)
        try await wait("switching sources keeps playback in a corner") {
            self.app.navigation.inCorner && self.app.jellyfinHost?.window === window && self.snapshot.status == .playing
        }
        app.closeMedia()
        try await wait("History survives a short viewing without losing the main point") {
            self.app.history.showsInlineHistory && rows().contains {
                $0.id == hero.id && $0.resumeFrom == 360 && ($0.previewFrom ?? 0) < 80 && ($0.previewFrom ?? 0) >= 67
            }
        }
        interactionChecks.append(["name": "shelf-groups", "short_views": 12, "episodes": 4,
                                  "main_seconds": 360, "preview_seconds": 68, "destinations_selected": 2])
    }

    /// Click a tab of the mounted row. A source of the Library is chosen from
    /// the native menu that the destinations fold into in a narrow window.
    private func chooseSource(_ destination: BrowserDestination, window: NSWindow) async throws {
        func findMenu(in view: NSView?) -> BrowserSourceButton? {
            guard let view, !view.isHidden else { return nil }
            if let button = view as? BrowserSourceButton { return button }
            return view.subviews.lazy.compactMap { findMenu(in: $0) }.first
        }
        if destination == .home || destination == .history {
            try await clickRow("browser." + destination.rawValue.lowercased())
        } else {
            let size = window.contentView?.bounds.size ?? window.frame.size
            window.setContentSize(CGSize(width: 820, height: size.height))
            defer { window.setContentSize(size) }
            try await wait("mounted source menu") {
                findMenu(in: self.app.browser.tabs).map { !$0.visibleRect.isEmpty && $0.window === window } ?? false
            }
            guard let menu = findMenu(in: app.browser.tabs)?.menu,
                  let item = menu.items.first(where: { $0.representedObject as? BrowserDestination == destination }),
                  item.isEnabled else { throw VerifyError("Missing source menu item " + destination.rawValue) }
            menu.performActionForItem(at: menu.index(of: item))
            try await wait("menu opened " + destination.rawValue) { self.app.browser.chrome.destination == destination }
        }
        try await wait("row opened " + destination.rawValue) {
            self.app.browser.chrome.destination == destination
        }
    }

    /// A pointer click on a control of the top row, through the window.
    func clickRow(_ id: String) async throws {
        try await wait(id + " is mounted in the top row") {
            self.app.browser.tabs?.isHiddenOrHasHiddenAncestor == false && self.app.browser.controls[id]?.frame.isEmpty == false
        }
        guard let tabs = app.browser.tabs, let frame = app.browser.controls[id]?.frame else {
            throw VerifyError(id + " is missing from the top row")
        }
        let y = tabs.isFlipped ? frame.midY : tabs.bounds.height - frame.midY
        try clickCommandSurface(at: tabs.convert(NSPoint(x: frame.midX, y: y), to: nil))
    }
}
