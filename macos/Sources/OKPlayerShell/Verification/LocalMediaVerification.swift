import AppKit

@MainActor
extension VerifyRun {
    /// Run against the synthetic bilingual board and the adjacent Signal song.
    /// Render only this process's windows. The optional Jellyfin exercise
    /// connects exclusively to the synthetic loopback helper.
    func reviewLocalMedia() async throws {
        guard let window = app.window, let client = app.client, options.scenarioID == "local-media-tools" else {
            throw VerifyError("Local media check needs a separate test profile")
        }
        func capturePanel(_ panel: NSWindow, _ name: String) async throws {
            try await wait("\(name) visible") { panel.isVisible }
            try await Task.sleep(nanoseconds: 350_000_000)
            let mode = try await captureUtilityImage(panel, name: name)
            observations.append(["name": name, "capture": mode, "width": panel.frame.width, "height": panel.frame.height])
        }
        func openPanel<T: NSPanel>(_ type: T.Type) throws -> T {
            guard let panel = NSApp.windows.compactMap({ $0 as? T }).first(where: { $0.isVisible }) else {
                throw VerifyError("Missing panel \(type)")
            }
            return panel
        }
        window.setContentSize(NSSize(width: 1000, height: 632))
        window.center()
        app.tracks.choose(.openScenes)
        let scenes = try openPanel(ScenesWindow.self)
        scenes.model.query = "umbrella"
        scenes.model.search()
        try await wait("scene search returned earlier dialogue") { !scenes.model.citations.isEmpty }
        try await capturePanel(scenes, "scene-search")
        scenes.close()
        app.tracks.choose(.openSearch)
        let search = try openPanel(SubtitleSearchPanel.self)
        search.queryField.stringValue = "umbrella"
        search.runSearch()
        guard !search.anchorControls.isEmpty, window.attachedSheet == nil else {
            throw VerifyError("Missing nonmodal cue controls")
        }
        try await capturePanel(search, "subtitle-timing")
        search.close()
        app.tracks.choose(.openSubtitleServices)
        let services = try openPanel(SubtitleServicesWindow.self)
        try await capturePanel(services, "subtitle-services")
        let segments = options.fixture.deletingLastPathComponent().appendingPathComponent("segments.json")
        await services.model.local(segments)
        guard services.model.preview != nil else { throw VerifyError("No timed text preview") }
        try await capturePanel(services, "scribe-import")
        services.close()
        window.makeKeyAndOrderFront(nil)
        guard let localMovie = snapshot.source, localMovie.location == options.fixture.path else {
            throw VerifyError("Missing local movie before opening Jellyfin")
        }
        try await openJellyfinWithCommandJ(window, over: localMovie)
        try await capturePanel(window, "jellyfin")
        try await verifyJellyfinSignInTabOrder(window, capture: capturePanel)
        let library = app.jellyfinLibrary
        library.loadVerificationCatalogue()
        try await capturePanel(window, "jellyfin-catalogue")
        window.setContentSize(NSSize(width: 820, height: 530))
        try await capturePanel(window, "jellyfin-compact")
        window.setContentSize(NSSize(width: 1000, height: 632))
        library.show(.movies)
        try await wait("sample movies") { !library.busy && !library.items.isEmpty }
        try await capturePanel(window, "jellyfin-movies")
        window.setContentSize(NSSize(width: 448, height: 530))
        try await capturePanel(window, "jellyfin-movies-narrow")
        window.setContentSize(NSSize(width: 1000, height: 632))
        try pressKey("f", code: 3, focusVideo: false, modifiers: .command, throughApplication: true)
        try await wait("Command-F focuses Movies in the player window") {
            window.isKeyWindow && window.firstResponder is NSTextView && !self.app.browser.chrome.searching
        }
        self.app.browser.chrome.find()
        try await wait("Unified search focused") {
            guard self.app.browser.chrome.searching,
                  let editor = self.app.browser.chrome.searchField?.currentEditor() else { return false }
            return editor === NSApp.keyWindow?.firstResponder
        }
        let presses = app.keyPresses
        guard let popover = NSApp.keyWindow, let field = popover.firstResponder as? NSTextView else {
            throw VerifyError("No search field editor")
        }
        field.insertText(" ", replacementRange: field.selectedRange())
        try await wait("Space entered the unified search field") { self.app.browser.chrome.searchText == " " }
        guard let find = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .command,
                                         timestamp: ProcessInfo.processInfo.systemUptime,
                                         windowNumber: popover.windowNumber, context: nil, characters: "f",
                                         charactersIgnoringModifiers: "f", isARepeat: false, keyCode: 3) else {
            throw VerifyError("Cannot construct Command-F for the search popover")
        }
        NSApp.sendEvent(find)
        try await wait("Repeated Command-F selects the current query without losing the editor") {
            NSApp.keyWindow?.firstResponder === field && self.app.browser.chrome.searchText == " " &&
                field.selectedRange() == NSRange(location: 0, length: 1)
        }
        guard app.keyPresses == presses, snapshot.status == .paused else {
            throw VerifyError("The player intercepted a library search key")
        }
        app.browser.chrome.dismissSearch()
        try await wait("movie window regained focus") { window.isKeyWindow }
        try await returnFromJellyfinWithCommandJ(window, to: localMovie)
        try await openJellyfinWithCommandJ(window, over: localMovie)
        guard library.user == "Viewer", library.shelf == .movies, !library.items.isEmpty else {
            throw VerifyError("Command-J lost access to the signed-in Movies shelf")
        }
        library.show(.tonight)
        library.keep = library.items.first?.id
        try await capturePanel(window, "jellyfin-tonight")
        let picks = library.items
        guard picks.count == 3 && library.tonightMatchCount > picks.count else {
            throw VerifyError("Tonight sample must offer more than three movies")
        }
        library.showAllTonight = true
        guard library.items.count == library.tonightMatchCount else { throw VerifyError("Missing Tonight matches") }
        try await capturePanel(window, "jellyfin-tonight-all")
        library.showAllTonight = false
        guard library.items == picks else { throw VerifyError("Tonight changed its picks on return") }
        guard let movie = library.continuing.first else { throw VerifyError("Missing sample movie") }
        library.selection = movie
        try await capturePanel(window, "jellyfin-detail")
        library.selection = nil
        try await Task.sleep(nanoseconds: 350_000_000)
        try pressKey("\u{1b}", code: 53, focusVideo: false, throughApplication: true)
        try await wait("returned from Jellyfin to video") {
            !self.app.isBrowsingLibrary && self.app.jellyfinHost?.window == nil &&
                self.app.video?.isHiddenOrHasHiddenAncestor == false
        }
        guard let pictures = app.presentPictureSearch() else { throw VerifyError("Missing picture search") }
        pictures.query = "STATION"
        try await wait("visual search sheet") { window.attachedSheet != nil }
        if let sheet = window.attachedSheet {
            try await wait("Vision found the station board", timeout: 65) { !pictures.matches.isEmpty }
            try await capturePanel(sheet, "picture")
            window.endSheet(sheet)
        }
        try await wait("closed visual search") { window.attachedSheet == nil }
        app.tracks.choose(.replayDialogue)
        try await wait("dialogue resumed") { self.snapshot.status == .playing }
        try await wait("dialogue paused again") { self.snapshot.status == .paused }
        try await verifyClipDrag(window)
        guard app.commands.run("export-clip") == .performed else { throw VerifyError("Cannot open Export Clip") }
        try await wait("Export Clip ready") { self.app.clipExportPanel?.window.isVisible == true }
        guard let clip = app.clipExportPanel else { throw VerifyError("Missing clip panel") }
        clip.startField.stringValue = "00:04"
        clip.endField.stringValue = "00:07"
        clip.editor.lookControl.selectItem(at: 2)
        clip.audioControl.selectedSegment = 1
        clip.refreshFromSession()
        guard clip.currentView.ffmpegAvailable, clip.editor.compare.isEnabled else {
            throw VerifyError("FFmpeg or color editor unavailable")
        }
        clip.editor.compare.performClick(nil)
        try await wait("before/after preview", timeout: 30) {
            clip.editor.image.image != nil || clip.currentView.job.state == .failed
        }
        try await capturePanel(clip.window, "clip-compare")
        guard clip.editor.image.image != nil else {
            throw VerifyError(clip.currentView.job.detailMessage ?? "No comparison image")
        }
        let url = options.output.appendingPathComponent("preview-\(UUID().uuidString).mp4")
        clip.chooseDestination = { _, _, completion in completion(url) }
        guard clip.beginExportFlow() else { throw VerifyError("Invalid clip range") }
        if let reason = clip.bannerDetailText, !clip.currentView.job.state.isActive {
            throw VerifyError(reason)
        }
        try await wait("warm silent clip exported", timeout: 45) {
            clip.currentView.job.state == .failed ||
                (FileManager.default.fileExists(atPath: url.path) && clip.currentView.job.state == .completed)
        }
        guard clip.currentView.job.state == .completed else {
            throw VerifyError(clip.currentView.job.detailMessage ?? "No exported clip")
        }
        clip.closeSheet()
        try await wait("closed editor") { window.attachedSheet == nil }
        let song = options.fixture.deletingLastPathComponent().appendingPathComponent("Signal.wav")
        app.openJellyfinLibrary()
        guard app.open([song]) else { throw VerifyError("Song rejected by the open router") }
        guard !app.isBrowsingLibrary else { throw VerifyError("Opening a file left the library over playback") }
        guard try await waitUntil(timeout: 10, condition: {
            self.snapshot.source?.location == song.path && [.paused, .playing].contains(self.snapshot.status)
        }) else {
            throw VerifyError("Song open failed (\(snapshot.status), song selected \(snapshot.source?.location == song.path))")
        }
        if snapshot.status == .paused { _ = client.dispatch(.setPaused(paused: false)) }
        try await wait("playing song") { self.snapshot.status == .playing }
        try await wait("lyrics available") { self.app.lyrics.show() }
        let lyrics = app.lyrics.panel
        try await wait("timed lyrics") { !lyrics.stageButton.isHidden }
        if !lyrics.stageRequested { lyrics.stageButton.performClick(nil) }
        try await wait("stage controls") { !lyrics.practiceBar.isHidden }
        try await capturePanel(window, "karaoke-stage")
        _ = client.dispatch(.setPaused(paused: true))
        if let raw = ProcessInfo.processInfo.environment["OKP_VERIFY_JELLYFIN_PORT"] {
            guard let port = UInt16(raw), port > 0 else { throw VerifyError("Invalid Jellyfin fixture port") }
            app.lyrics.hide()
            try await reviewJellyfinHover(port: port, window: window, capture: capturePanel)
        }
    }

    func verifyUnifiedJellyfinTools(_ window: NSWindow) async throws {
        guard options.permitsUnifiedChecks, options.scenarioID == "unified-jellyfin-tools",
              let raw = ProcessInfo.processInfo.environment["OKP_VERIFY_JELLYFIN_PORT"],
              let port = UInt16(raw), port > 0, app.history.welcome.entries.isEmpty else {
            throw VerifyError("The isolated preview and loopback server are required")
        }
        try await reviewJellyfinHover(port: port, window: window) { target, name in
            try await self.wait(name + " visible") { target.isVisible }
            try await Task.sleep(for: .milliseconds(350))
            let mode = try await self.captureUtilityImage(target, name: name)
            self.observations.append(["name": name, "capture": mode])
        }
    }

    private func reviewJellyfinHover(port: UInt16, window: NSWindow,
                                     capture: @MainActor (NSWindow, String) async throws -> Void) async throws {
        let library = app.jellyfinLibrary
        app.openJellyfinLibrary()
        window.setContentSize(NSSize(width: 1000, height: 632))
        try await verifyJellyfinSignInTabOrder(window, capture: capture)
        library.server = "http://127.0.0.1:\(port)"
        library.connect(allowLANHTTP: true)
        try await wait("synthetic pairing code") { library.code != nil || library.problem != nil }
        guard library.code == "012345", let page = library.pairing?.browserURL,
              page.scheme == "http", page.host == "127.0.0.1", page.port == Int(port),
              page.path == "/web/index.html", page.fragment == "/quickconnect?code=012345" else {
            throw VerifyError("Quick Connect did not project the loopback confirmation page and fixture code")
        }
        interactionChecks.append(["name": "jellyfin-quick-connect", "prefill_link": true])
        try await capture(window, "jellyfin-copy")
        library.signOut()
        library.username = "Viewer"
        library.connect(password: "fixture")
        try await wait("loopback Jellyfin catalogue") {
            library.problem != nil || (library.user == "Viewer" && !library.loading && !library.items.isEmpty)
        }
        guard library.problem == nil, library.items.first?.title == "Midnight" else {
            throw VerifyError(library.problem ?? "Expected the synthetic Midnight movie")
        }
        library.show(.movies)
        try await wait("newest releases first") {
            !library.loading && library.items.map(\.title) == ["Tomorrow", "Midnight", "Dawn"]
        }
        library.selectYear(2025)
        try await wait("year filter keeps only the matching movie") {
            !library.loading && library.items.map(\.title) == ["Midnight"]
        }
        try await capture(window, "jellyfin-year")
        library.resetFilters()
        library.selectOrder(.title)
        try await wait("library order with one action") {
            !library.loading && library.items.map(\.title) == ["Dawn", "Midnight", "Tomorrow"]
        }
        library.selectScope(.unseen)
        library.selectGenre("Drama")
        try await wait("unwatched dramas and filtered counts") {
            !library.loading && library.items.map(\.title) == ["Midnight"] &&
                library.scopeCounts["all"] == 2 && library.genreCounts["Comedy"] == 1
        }
        try await capture(window, "jellyfin-filtered")
        library.resetFilters()
        try await wait("clear keeps chosen order") { !library.loading && library.items.first?.title == "Dawn" }
        library.selectOrder(.year)
        try await wait("newest again") { !library.loading && library.items.first?.title == "Tomorrow" }
        library.show(.home)
        guard let movie = library.items.first else { throw VerifyError("Lost home movie") }

        app.settings.show(page: .integration, rememberFrame: false)
        try await wait("Jellyfin controls in Integration") {
            self.app.settings.window?.jellyfinPane?.showAdultSwitch.isEnabled == true
        }
        guard let settings = app.settings.window, let pane = settings.jellyfinPane,
              pane.showAdultSwitch.state == .off else {
            throw VerifyError("Jellyfin visibility must start off")
        }
        settings.contentView?.layoutSubtreeIfNeeded()
        pane.scrollToVisible(pane.bounds)
        try await capture(settings, "jellyfin-settings")
        guard !pane.showAdultSwitch.visibleRect.isEmpty else { throw VerifyError("Hidden Jellyfin control") }
        app.settings.close()
        window.makeKeyAndOrderFront(nil)
        library.selection = movie
        try await wait("movie details, tracks and chapter entry points") {
            library.details?.cast.count == 3 && library.details?.chapters.count == 2 &&
                library.details?.director == "Morgan Park" && library.details?.critic == 86 &&
                library.chosen?.subtitles?.count == 2 && library.chosen?.audio?.count == 1
        }
        try await capture(window, "jellyfin-movie-page")
        window.setContentSize(NSSize(width: 480, height: 650))
        try await capture(window, "jellyfin-movie-narrow")
        library.selection = nil
        try await prepareFullscreenReturn(window)
        let before = swaps
        library.selection = movie
        library.play(movie) { [weak self] source, start in
            self?.app.play(source, resumeFrom: start)
        }
        try await wait("loopback Direct Play handoff") {
            library.problem != nil || self.snapshot.source?.isJellyfinStream == true
        }
        if let problem = library.problem { throw VerifyError(problem) }
        try await wait("loopback Direct Play ready") {
            self.snapshot.source?.isJellyfinStream == true &&
                [.paused, .playing].contains(self.snapshot.status) && self.snapshot.video != nil
        }
        try await wait("loopback Direct Play frame presented") { self.swaps > before }
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("Direct Play paused in fullscreen") { self.snapshot.status == .paused }
        // The pause can come before the first frame that is kept. The picture has to come all the same.
        try await waitForPicture("Direct Play picture seen while paused")
        try await exitJellyfinFullscreen(window)
        window.setContentSize(NSSize(width: 1000, height: 632))
        app.osc.noteActivity()
        try await wait("seekable Jellyfin video") {
            self.snapshot.status == .paused && self.app.osc.scrubber.isEnabled &&
                !self.app.osc.scrubber.isHiddenOrHasHiddenAncestor && self.app.osc.isRevealed
        }
        window.contentView?.layoutSubtreeIfNeeded()
        let first = try await measureJellyfinHover(0.22)
        let second = try await measureJellyfinHover(0.72)
        guard first.key != second.key else { throw VerifyError("Hover kept the previous Trickplay frame") }
        app.osc.hideSeekPreview()
        let cached = try await measureJellyfinHover(0.72)
        guard cached.key == second.key, app.osc.seekPreview.currentPreview?.thumbnailReady == true else {
            throw VerifyError("A warm hover did not reuse the decoded frame")
        }
        observations.append(["name": "jellyfin-trickplay", "first_ms": first.ms,
                             "same_sheet_ms": second.ms, "cached_ms": cached.ms])
        try await capture(window, "jellyfin-hover")
        guard app.osc.seekPreview.hasDecodedThumbnail else { throw VerifyError("Hover lost before capture") }
        guard let focusItem = app.menuBar?.menus[.view]?.items.first(where: {
            $0.action == #selector(PlayerApp.toggleFocus)
        }), app.validateMenuItem(focusItem), NSApp.sendAction(#selector(PlayerApp.toggleFocus), to: app, from: focusItem)
        else { throw VerifyError("In Focus unavailable in the View menu") }
        try await wait("cast for the active Jellyfin movie") {
            self.app.focus.isVisible && self.app.focus.castCount == 3 &&
                self.app.focus.portraits[0] != nil && self.app.focus.chapter?.name == "Last train"
        }
        try await capture(window, "jellyfin-focus")
        app.focus.selectActor(0)
        try await wait("one other movie featuring this actor") { self.app.focus.otherMovieCount == 1 }
        try await capture(window, "jellyfin-actor")
        guard snapshot.status == .paused, app.windowBehaviour?.dismissTransient?() == true, !app.focus.isVisible else {
            throw VerifyError("In Focus must dismiss before leaving fullscreen and preserve pause")
        }
        app.toggleFocus()
        try await wait("reopened cast") { self.app.focus.castCount == 3 }
        // Exercise SwiftUI's deferred updates with a live hosting view. Both
        // Back and closing the panel must retire already-rendered movie rows.
        for pass in 1...3 {
            app.focus.selectActor(0)
            try await wait("cast detail visible, pass \(pass)") { self.app.focus.otherMovieCount == 1 }
            window.contentView?.layoutSubtreeIfNeeded()
            try await Task.sleep(nanoseconds: 100_000_000)
            if pass == 1 {
                app.focus.showCast()
            } else {
                app.toggleFocus()
                guard !app.focus.isVisible else { throw VerifyError("In Focus failed to close") }
                app.toggleFocus()
            }
            try await wait("cast returned, pass \(pass)") {
                self.app.focus.castCount == 3 && self.app.focus.actor == nil && self.app.focus.otherMovieCount == 0
            }
        }
        _ = app.client?.dispatch(.seek(seconds: 20, mode: .absolute, precision: .exact))
        try await wait("In Focus follows chapter changes") {
            self.app.focus.chapter?.name == "The signal" && (self.snapshot.timePos ?? 0) > 19
        }
        app.focus.restartChapter()
        try await wait("return to chapter without unpausing") {
            abs((self.snapshot.timePos ?? 0) - 16) < 0.25 && self.snapshot.status == .paused
        }
        app.toggleFocus()
        try await reviewJellyfinChapters(window)
        try await reviewJellyfinSubtitles(window, capture: capture)
        try await verifyJellyfinClip(window, capture: capture)
        app.toggleFocus()
        try await wait("In Focus before sign-out") { self.app.focus.castCount == 3 }
        library.signOut()
        try await wait("sign-out removed the stream, In Focus and its preview") {
            self.snapshot.source == nil && !self.app.osc.seekPreview.hasDecodedThumbnail &&
                !self.app.focus.isVisible && !self.app.validateMenuItem(focusItem) &&
                self.app.history.showsWelcome && self.app.video?.videoLayer.isHidden == true
        }
        try await capture(window, "jellyfin-closed")
        if let reference = ProcessInfo.processInfo.environment["OKP_SCENE_REFERENCE"] {
            let movie = URL(fileURLWithPath: reference)
            guard movie.lastPathComponent == "tears_of_steel_720p.mov", app.open([movie]) else {
                throw VerifyError("Expected the public reference cut")
            }
            try await wait("reference movie fingerprint") {
                self.snapshot.source?.location == movie.path && self.app.canShowFocus
            }
            _ = app.client?.dispatch(.setPaused(paused: true))
            try await wait("reference paused") { self.snapshot.status == .paused }
            window.setContentSize(NSSize(width: 1000, height: 632))
            app.osc.noteActivity()
            try await wait("In Focus hover action") { self.app.focusButton?.isHidden == false }
            app.focusButton?.performClick(nil)
            for second in [32.0, 603.0, 36.0, 28.0] {
                _ = app.client?.dispatch(.seek(seconds: second, mode: .absolute, precision: .exact))
                try await wait("verified interval at \(second)") {
                    guard self.snapshot.status == .paused, abs((self.snapshot.timePos ?? -1) - second) < 0.2,
                          self.app.focus.isVisible, self.app.focus.castCount == 2 else { return false }
                    let scene = self.app.focus.scene
                    switch second {
                    case 32: return scene?.visible.count == 2 && scene?.fact != nil
                    case 603: return scene?.visible.isEmpty == true && scene?.music != nil
                    case 36: return scene == nil
                    default: return scene?.visible.count == 2 && scene?.fact == nil
                    }
                }
                try await capture(window, "in-focus-\(Int(second))")
            }
            app.toggleFocus()
        }
    }

    func measureJellyfinHover(_ fraction: Double) async throws -> (key: String, ms: Double) {
        let preview = app.osc.seekPreview
        app.osc.noteActivity()
        let start = ProcessInfo.processInfo.systemUptime
        app.osc.hoverScrubber(atFraction: fraction)
        guard let hover = preview.currentPreview, let key = hover.thumbnailKey,
              abs(hover.fraction - fraction) < 0.001, hover.sourceGeneration == app.osc.seekDetails?.sourceGeneration,
              try await waitUntil(timeout: 8, intervalNs: 5_000_000, condition: {
                  !preview.isHidden && preview.hasDecodedThumbnail && preview.displayedThumbnailKey == key &&
                      preview.displayedSourceGeneration == hover.sourceGeneration
              }) else {
            throw VerifyError("Missing matching Jellyfin frame at \(fraction)")
        }
        return (key, (ProcessInfo.processInfo.systemUptime - start) * 1000)
    }
}
