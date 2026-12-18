import AppKit

@MainActor
extension VerifyRun {
    /// Only the native open panel's result is supplied. The permission sheet,
    /// Rust scanner, search, detail controls, playback and history are live.
    func verifyUnifiedFolders(_ window: NSWindow) async throws {
        let files = FileManager.default
        let settings = options.profile.appendingPathComponent("config/library-folders.json")
        let history = options.profile.appendingPathComponent("data/history.json")
        guard options.permitsUnifiedChecks, options.scenarioID == "unified-folders",
              let catalog = app.localCatalog, let client = app.client, !client.store.privateSession,
              app.history.showsWelcome, app.history.welcome.entries.isEmpty, snapshot.source == nil,
              app.jellyfinLibrary.user == nil, !files.fileExists(atPath: settings.path),
              !files.fileExists(atPath: history.path) else {
            throw VerifyError("Use an isolated preview with a fresh verification profile")
        }
        let root = options.profile.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let selected = root.appendingPathComponent("Selected", isDirectory: true)
        let movie = selected.appendingPathComponent("Beacon.Cove.2024.mov")
        try files.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: root) }
        try files.createDirectory(at: selected, withIntermediateDirectories: false)
        try files.copyItem(at: options.fixture, to: movie)
        try files.linkItem(at: movie, to: selected.appendingPathComponent("Atlas.S01E02.mov"))
        try files.linkItem(at: movie, to: selected.appendingPathComponent("Screen Recording 2025.mov"))
        try files.linkItem(at: movie, to: root.appendingPathComponent("Out.of.Scope.2022.mov"))

        var grid: [String: HistoryControl] = [:]
        var sheet: [String: HistoryControl] = [:]
        var search: [String: HistoryControl] = [:]
        catalog.gridControls = { grid = $0 }
        catalog.folderControls = { sheet = $0 }
        catalog.searchControls = { search = $0 }
        defer {
            catalog.gridControls = nil
            catalog.folderControls = nil
            catalog.searchControls = nil
        }
        func capture(_ name: String, in target: NSWindow) async throws {
            try await Task.sleep(nanoseconds: 280_000_000)
            let mode = try await captureUtilityImage(target, name: name)
            observations.append(["name": name, "capture": mode])
        }
        let chrome = app.browser.chrome
        window.setContentSize(CGSize(width: 990, height: 660))
        chrome.local = true
        app.browse(.library)
        try await wait("empty local library has a mounted Folders button") {
            catalog.loaded && !catalog.busy && catalog.items.isEmpty && grid["catalog-folders"]?.activate != nil
        }
        grid["catalog-folders"]?.activate?()
        try await wait("folder manager is visible") { catalog.managingFolders && window.attachedSheet != nil }
        OpenPanelConfiguration.submit(.OK, urls: [selected], open: catalog.selectedFolders)
        try await wait("folder permission is requested before scanning") { sheet["catalog-local"]?.activate != nil }
        guard let panel = window.attachedSheet, catalog.items.isEmpty, !files.fileExists(atPath: settings.path) else {
            throw VerifyError("Folder registered before consent")
        }
        try await capture("folder-consent", in: panel)
        sheet["catalog-local"]?.activate?()
        try await wait("Keep Local scans exactly three files") {
            !catalog.busy && catalog.items.count == 3 && catalog.folders.count == 1 && sheet["catalog-done"]?.activate != nil
        }
        sheet["catalog-done"]?.activate?()
        try await wait("the folder manager closes") { window.attachedSheet == nil }
        let rowsInAll = catalog.visibleItems
        guard let folder = catalog.folders.first, folder.available, !folder.online,
              catalog.items.allSatisfy({ $0.lookupTitle == nil }), catalog.matches("Out of Scope").isEmpty,
              catalog.shelf == .all, catalog.query.isEmpty, rowsInAll.map(\.kind) == [.episode, .movie, .file],
              let recording = rowsInAll.first(where: { $0.kind == .file }),
              let item = catalog.matches("Beacon Cove").first else {
            throw VerifyError("Unexpected folder scope, metadata permission or catalogue classification")
        }
        try await wait("All shows the unclassified video without a search") {
            grid["tile:" + recording.path]?.activate != nil
        }
        try await capture("folder-library", in: window)
        catalog.shelf = .files
        let rowsInFiles = catalog.visibleItems
        guard rowsInFiles == rowsInAll, catalog.matches("Screen Recording") == [recording] else {
            throw VerifyError("Files lost the unclassified video")
        }
        catalog.shelf = .movies
        catalog.year = 2024
        guard catalog.visibleItems == [item] else { throw VerifyError("Movie and year filters failed") }
        let resultID = "folder-result:" + item.path
        let playID = "play:" + item.path
        func findAndPlay(guest: Bool) async throws {
            search = [:]
            try pressKey("f", code: 3, focusVideo: false, modifiers: .command)
            try await wait("Command-F opens unified search") { chrome.searching }
            chrome.searchText = "Beacon Cove"
            try await wait("the folder result is mounted in search") { search[resultID]?.activate != nil }
            guard let result = search[resultID], !result.frame.isEmpty else {
                throw VerifyError("Invisible search result")
            }
            if let popover = NSApp.windows.first(where: {
                $0 !== window && $0.isVisible && ($0.firstResponder as? NSTextView)?.string == chrome.searchText
            }) {
                try await capture(guest ? "folder-guest-search" : "folder-search", in: popover)
            }
            result.activate?()
            try await wait("search opens the local movie detail card") {
                !chrome.searching && chrome.local && self.app.navigation.section == .library &&
                    catalog.selection == item && grid[playID]?.activate != nil
            }
            window.setContentSize(CGSize(width: 490, height: 590))
            try await capture(guest ? "folder-guest-detail" : "folder-detail", in: window)
            let before = swaps
            grid[playID]?.activate?()
            try await wait("Watch Now plays the selected file") {
                self.snapshot.source == item.source && self.snapshot.status == .playing &&
                    self.swaps > before + 2 && self.app.video?.hasVideo == true && self.snapshot.timePos != nil
            }
            interactionChecks.append(["name": "folder-search", "private": guest, "result": dimensions(result.frame),
                                      "swaps": swaps - before, "start": snapshot.timePos ?? -1])
        }
        try await findAndPlay(guest: false)
        guard let duration = snapshot.duration, duration > 60 else { throw VerifyError("Use a long movie fixture") }
        let position = duration * 0.3
        _ = client.dispatch(.seek(seconds: position, mode: .absolute, precision: .exact))
        try await wait("normal viewing advanced past the resume threshold") { (self.snapshot.timePos ?? 0) >= position }
        try await captureMovieSurface(window, "folder-playback")
        app.closeMedia()
        try await wait("closing the movie restores the filtered library") {
            self.snapshot.source == nil && self.app.navigation.section == .library && chrome.local &&
                catalog.year == 2024 && catalog.shelf == .movies && catalog.selection == nil &&
                catalog.visibleItems == [item] && files.fileExists(atPath: history.path) &&
                (catalog.mark(for: item)?.resumeFrom ?? 0) >= position - 1
        }
        try await capture("folder-filtered-return", in: window)
        // No comparison was requested. Even an identical fixture at a new
        // path must start independently of the previous movie's saved mark.
        let alternate = selected.appendingPathComponent("Beacon.Cove.2024.Extended.mov")
        try files.linkItem(at: movie, to: alternate)
        catalog.refresh()
        try await wait("the title and year suggest an independent local version") {
            !catalog.busy && catalog.visibleItems.count == 2 && catalog.possibleEditions(of: item).count == 1
        }
        guard let other = catalog.possibleEditions(of: item).first, other.filename == alternate.lastPathComponent,
              catalog.mark(for: other) == nil else { throw VerifyError("A suggested version inherited progress") }
        catalog.select(item)
        let alternateID = "edition:" + other.path
        try await wait("the other version has its own Play button") { grid[alternateID]?.activate != nil }
        try await capture("folder-versions", in: window)
        let before = swaps
        grid[alternateID]?.activate?()
        try await wait("the other file plays from its own beginning") {
            self.snapshot.source == other.source && self.snapshot.status == .playing &&
                self.swaps > before + 2 && (self.snapshot.timePos ?? 9) < 3 && (self.snapshot.duration ?? 0) > 60
        }
        guard let otherDuration = snapshot.duration, !client.store.playlist.scanning,
              client.store.playlist.items.map(\.source) == [other.source] else {
            throw VerifyError("A single edition must not add siblings to the queue")
        }
        _ = client.dispatch(.seek(seconds: otherDuration - 1.2, mode: .absolute, precision: .exact))
        try await wait("natural EOF closes playback of the alternate version") { self.snapshot.source == nil }
        try await wait("natural EOF restores the previous grid") {
            self.app.navigation.section == .library && chrome.local && catalog.year == 2024 &&
                catalog.shelf == .movies && catalog.selection == nil && catalog.visibleItems.count == 2
        }
        try await wait("the grid marks the selected version as finished") { catalog.mark(for: other)?.state == .finished }
        guard (catalog.mark(for: item)?.resumeFrom ?? 0) >= position - 1 else {
            throw VerifyError("Finishing the other version lost the original position")
        }
        try await capture("folder-version-eof", in: window)
        interactionChecks.append(["name": "folder-versions", "independent_marks": true, "returned_after_eof": true])
        // Populate several screens before the selected film. Scroll the
        // actual NSScrollView, then return via the visible tile and playback.
        for index in 1...16 {
            try files.linkItem(at: movie, to: selected.appendingPathComponent("Alpine.\(index).2024.mov"))
        }
        catalog.refresh()
        try await wait("the year filter spans several screens") {
            !catalog.busy && catalog.visibleItems.count == 18 && catalog.year == 2024
        }
        func gridScroll(in view: NSView?) -> NSScrollView? {
            guard let view, !view.isHiddenOrHasHiddenAncestor else { return nil }
            if let scroll = view as? NSScrollView, scroll.contentSize.height > 80,
               let document = scroll.documentView, document.frame.height > scroll.contentSize.height * 2 {
                return scroll
            }
            for subview in view.subviews {
                if let scroll = gridScroll(in: subview) { return scroll }
            }
            return nil
        }
        try await wait("the filtered library has a long scroll view") { gridScroll(in: self.app.jellyfinHost) != nil }
        guard let scroll = gridScroll(in: app.jellyfinHost), let document = scroll.documentView else {
            throw VerifyError("No mounted library grid")
        }
        let tile = "tile:" + item.path
        scroll.contentView.scroll(to: NSPoint(x: 0, y: document.bounds.height - scroll.contentSize.height))
        scroll.reflectScrolledClipView(scroll.contentView)
        try await wait("the selected film is visible after scrolling") {
            grid[tile]?.activate != nil && scroll.documentVisibleRect.minY > scroll.contentSize.height
        }
        try await Task.sleep(for: .milliseconds(350))
        let offset = scroll.documentVisibleRect.minY
        grid[tile]?.activate?()
        try await wait("the scrolled tile opens its movie page") { catalog.selection == item && grid[playID]?.activate != nil }
        grid[playID]?.activate?()
        try await wait("the scrolled movie plays from its own saved point") {
            self.snapshot.source == item.source && self.snapshot.status == .playing &&
                (self.snapshot.timePos ?? 0) >= position - 1
        }
        app.closeMedia()
        try await wait("the original tile is still in view after closing") {
            guard self.snapshot.source == nil, self.app.navigation.section == .library, chrome.local,
                  catalog.year == 2024, catalog.shelf == .movies, catalog.selection == nil,
                  let restored = gridScroll(in: self.app.jellyfinHost) else { return false }
            return grid[tile]?.activate != nil && abs(restored.documentVisibleRect.minY - offset) < 4
        }
        try await capture("folder-scroll-return", in: window)
        interactionChecks.append(["name": "scrolled-grid", "before": offset, "after": scroll.documentVisibleRect.minY])
        let savedSettings = try Data(contentsOf: settings)
        let savedHistory = try Data(contentsOf: history)
        chrome.privacy()
        try await wait("private home clears previous viewing and filters") {
            chrome.isPrivate && !chrome.local && catalog.privateSession && !catalog.managingFolders &&
                catalog.query.isEmpty && catalog.year == nil && self.app.history.welcome.entries.isEmpty &&
                self.app.navigation.section == .home && catalog.mark(for: item) == nil && catalog.mark(for: other) == nil
        }
        catalog.manageFolders()
        catalog.add(root, online: true)
        guard !catalog.managingFolders, !catalog.busy else { throw VerifyError("Private folder changes available") }
        try await findAndPlay(guest: true)
        guard (snapshot.timePos ?? 30) < 3 else { throw VerifyError("Guest resumed the saved position") }
        app.closeMedia()
        try await wait("closing a private library movie returns to an empty home") {
            self.snapshot.source == nil && self.app.navigation.section == .home &&
                self.app.history.showsWelcome && self.app.history.welcome.entries.isEmpty
        }
        try await capture("folder-guest-return", in: window)
        guard try Data(contentsOf: history) == savedHistory, try Data(contentsOf: settings) == savedSettings else {
            throw VerifyError("Private playback changed history or folder settings")
        }
        chrome.privacy()
        try await wait("normal session restores the movie's saved position") {
            !catalog.privateSession && self.app.history.welcome.entries.contains {
                $0.source == item.source && ($0.resumeFrom ?? 0) >= position - 1
            }
        }
        catalog.remove(folder)
        try await wait("disconnect clears search, leaving media on disk") {
            !catalog.busy && catalog.folders.isEmpty && catalog.items.isEmpty && files.fileExists(atPath: movie.path)
        }
        guard try Data(contentsOf: history) == savedHistory else { throw VerifyError("Removing folder changed history") }
        interactionChecks.append(["name": "folder-scope", "files": rowsInFiles.count, "catalogue": rowsInAll.count,
                                  "online": false, "guest_documents_unchanged": true, "disconnect_preserved_media": true])
    }
}
