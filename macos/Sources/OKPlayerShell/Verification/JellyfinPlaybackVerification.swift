import AppKit

@MainActor
extension VerifyRun {
    func openJellyfinWithCommandJ(_ window: NSWindow, over source: MediaSource) async throws {
        try pressKey("j", code: 38, focusVideo: false, modifiers: .command, throughApplication: true)
        try await wait("Command-J opened Jellyfin in the player") {
            guard let host = self.app.jellyfinHost, host.window === window, self.app.isBrowsingLibrary else { return false }
            return !host.isHiddenOrHasHiddenAncestor && !host.visibleRect.isEmpty
        }
        guard window.attachedSheet == nil, app.video?.isHiddenOrHasHiddenAncestor == false, app.navigation.inCorner,
              app.osc.isHiddenOrHasHiddenAncestor, !app.history.showsWelcome,
              snapshot.source == source, snapshot.status == .paused else {
            throw VerifyError("Jellyfin did not keep the paused movie in the corner")
        }
        try await waitForPicture("the paused movie in the corner of the library")
    }

    /// A film is seen from its own first frame, and that comes when the engine and the layer are ready for it.
    /// `swaps` says nothing of it: it counts the frames as well that a layer does not keep yet.
    /// How long it took goes into the report: a viewer sees nothing for that time.
    func waitForPicture(_ step: String) async throws {
        let start = ProcessInfo.processInfo.systemUptime
        print("OKP_PROBE before \(step): \(pictureState)")
        do {
            try await wait(step) { self.app.video?.isSeen == true }
            print("OKP_PROBE after \(step): \(pictureState)")
            interactionChecks.append(["name": "picture", "step": step,
                                      "waited_ms": Int((ProcessInfo.processInfo.systemUptime - start) * 1000)])
        } catch let error as VerifyError {
            throw VerifyError("\(error.localizedDescription) \(pictureState)", blocked: error.blocked)
        }
    }

    /// Late or never: `presented` is the word of the engine, `drawn` that of the layer.
    private var pictureState: String {
        guard let video = app.video else { return "no video view" }
        return "status=\(snapshot.status.rawValue) presented=\(snapshot.presented) size=\(snapshot.video != nil) " +
            "hasVideo=\(video.hasVideo) drawn=\(video.showsFrame) layerHidden=\(video.videoLayer.isHidden) " +
            "opacity=\(video.videoLayer.opacity) frame=\(video.frame.size) swaps=\(swaps) " +
            "PROBE \(video.videoLayer.probeState)"
    }

    func returnFromJellyfinWithCommandJ(_ window: NSWindow, to source: MediaSource) async throws {
        let generation = app.osc.seekDetails?.sourceGeneration
        // Leave the current responder in place, including the search field editor.
        try pressKey("j", code: 38, focusVideo: false, modifiers: .command, throughApplication: true)
        do {
            try await wait("Command-J returned from Jellyfin to the video responder") {
                !self.app.isBrowsingLibrary && self.app.jellyfinHost?.window == nil &&
                    window.isKeyWindow && window.firstResponder === self.app.video
            }
        } catch let error as VerifyError {
            let responder = window.firstResponder.map { String(describing: type(of: $0)) } ?? "nil"
            throw VerifyError("\(error.localizedDescription) browsing=\(app.isBrowsingLibrary) " +
                              "attached=\(app.jellyfinHost?.window != nil) key=\(window.isKeyWindow) " +
                              "active=\(NSApp.isActive) videoFocused=\(window.firstResponder === app.video) " +
                              "responder=\(responder)")
        }
        guard snapshot.source == source, snapshot.status == .paused, let generation,
              app.osc.seekDetails?.sourceGeneration == generation, app.jellyfinLibrary.user == "Viewer" else {
            throw VerifyError("Command-J lost the paused movie or signed-in session")
        }
        try await waitForPicture("Command-J restored the picture of the movie")
        let wrong = whatCoversTheMovie + (app.osc.isHiddenOrHasHiddenAncestor ? ["the player controls are hidden"] : [])
        guard wrong.isEmpty else {
            throw VerifyError("Command-J did not restore the movie and player controls: \(wrong.joined(separator: ", "))")
        }
        let name = source.isJellyfinStream ? "jellyfin-toggle-direct-play" : "jellyfin-toggle-search"
        interactionChecks.append(["name": name, "status": snapshot.status.rawValue, "welcome": app.history.showsWelcome])
    }

    /// What is wrong when the movie is not to be seen alone, by name.
    private var whatCoversTheMovie: [String] {
        let history = app.history
        let checks: [(isWrong: Bool, name: String)] = [
            (history.showsWelcome, "Welcome is shown"),
            (!history.welcomeView.isHidden, "the Welcome view is there"),
            (!history.shelfView.isHidden, "the shelf is there"),
            (!history.firstRun.isHidden, "the first-run card is there"),
            (!history.historyPane.isHidden, "the History pane is there"),
            (app.isBrowsingLibrary, "the library is open"),
            (app.video?.isHiddenOrHasHiddenAncestor != false, "the video view is hidden"),
            (app.video?.isSeen != true, "the picture is not seen (\(pictureState))"),
        ]
        return checks.filter { $0.isWrong }.map { $0.name }
    }

    /// Reproduce switching sources through an idle shelf in a fullscreen Space.
    func prepareFullscreenReturn(_ window: NSWindow) async throws {
        app.closeJellyfinLibrary()
        let movie: URL
        if options.scenarioID == "unified-jellyfin-tools" {
            guard options.permitsUnifiedChecks, options.fixture.lastPathComponent == "Midnight.mp4" else {
                throw VerifyError("Expected the isolated synthetic movie")
            }
            // Keep the local open independent of any sidecars beside the input.
            movie = options.profile.appendingPathComponent("Local Movie.mp4")
            try FileManager.default.copyItem(at: options.fixture, to: movie)
        } else {
            movie = options.fixture
        }
        let before = swaps
        guard app.open([movie]), let controller = app.windowBehaviour else {
            throw VerifyError("Cannot open the initial local movie")
        }
        // The open panel router standardizes file URLs. Compare the resolved
        // paths as Finder and the test runner can use different system aliases.
        let expected = movie.resolvingSymlinksInPath().path
        func isFixture(_ source: MediaSource?) -> Bool {
            guard let source, source.kind == .local else { return false }
            return URL(fileURLWithPath: source.location).resolvingSymlinksInPath().path == expected
        }
        do {
            try await wait("local movie before fullscreen") {
                isFixture(self.snapshot.source) && self.app.video?.isSeen == true && self.swaps > before
            }
        } catch {
            throw VerifyError("Local movie before fullscreen: status=\(snapshot.status.rawValue) " +
                              "sameFile=\(isFixture(snapshot.source)) video=\(app.video?.hasVideo == true) " +
                              "swaps=\(swaps - before) errorCard=\(app.errorShown)")
        }
        interactionChecks.append(["name": "local-before-fullscreen", "swaps": swaps - before,
                                  "path_alias": snapshot.source?.location != movie.path])
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("local movie paused") { self.snapshot.status == .paused }
        window.setContentSize(NSSize(width: 1000, height: 632))
        var entered = false
        controller.onFullscreenChanged = { entered = $0 }
        defer { controller.onFullscreenChanged = nil }
        try pressKey("f", code: 3)
        try await wait("local movie in native fullscreen") { entered && controller.window.isInFullscreen }
        try pressKey("w", code: 13, modifiers: .command, throughApplication: true)
        try await wait("closed local movie in fullscreen") {
            self.snapshot.source == nil && self.app.history.showsWelcome && self.app.video?.videoLayer.isHidden == true
        }
        try pressKey("j", code: 38, focusVideo: false, modifiers: .command, throughApplication: true)
        try await wait("catalogue covers Welcome in fullscreen") {
            self.app.isBrowsingLibrary && self.app.history.welcomeView.isHiddenOrHasHiddenAncestor
        }
    }

    func exitJellyfinFullscreen(_ window: NSWindow) async throws {
        guard let controller = app.windowBehaviour, controller.window.isInFullscreen,
              let movie = snapshot.source, movie.isJellyfinStream else {
            throw VerifyError("Jellyfin playback left fullscreen unexpectedly")
        }
        try await openJellyfinWithCommandJ(window, over: movie)
        guard controller.window.isInFullscreen, app.jellyfinLibrary.user == "Viewer",
              !app.jellyfinLibrary.items.isEmpty else {
            throw VerifyError("Command-J lost the fullscreen Jellyfin catalogue")
        }
        try await returnFromJellyfinWithCommandJ(window, to: movie)
        guard controller.window.isInFullscreen else { throw VerifyError("Command-J left fullscreen") }
        var exited = false
        controller.onFullscreenChanged = { exited = !$0 }
        defer { controller.onFullscreenChanged = nil }
        try pressKey("\u{1b}", code: 53, focusVideo: false)
        try await wait("Escape restored the movie window") { exited && !controller.window.isInFullscreen }
        try await Task.sleep(nanoseconds: 350_000_000)
        window.contentView?.layoutSubtreeIfNeeded()
        let wrong = whatCoversTheMovie
        guard snapshot.source == movie, snapshot.status == .paused, wrong.isEmpty else {
            throw VerifyError("Movie and idle surfaces overlapped after Escape: status=\(snapshot.status.rawValue) " +
                              "sameMovie=\(snapshot.source == movie) \(wrong.joined(separator: ", "))")
        }
        try await captureMovieSurface(window, "jellyfin-return")
    }

    func reviewJellyfinChapters(_ window: NSWindow) async throws {
        app.osc.noteActivity()
        guard app.upNext.show() else { throw VerifyError("Missing Chapters & Up Next") }
        let panel = app.upNext.panel
        panel.select(.chapters)
        let pane = panel.chaptersPane
        window.contentView?.layoutSubtreeIfNeeded()
        try await wait("Trickplay frames on the four chapter rows") {
            pane.chapterRows.count == 4 && pane.chapterRows.allSatisfy(\.hasDecodedThumbnail)
        }
        let images = pane.chapterRows.compactMap { $0.decodedImage?.tiffRepresentation }
        guard Set(images).count > 1 else { throw VerifyError("Chapter thumbnails did not change") }
        pane.chapterRows[1].activate()
        try await wait("chapter seek uses the exact start, not the rounded preview time") {
            pane.view.currentIndex == 1 && abs((self.snapshot.timePos ?? -1) - 6.25) < 0.25 &&
                self.snapshot.status == .paused
        }
        try await captureMovieSurface(window, "jellyfin-chapters")
        app.upNext.hide()
        _ = try await measureJellyfinHover(0.72)
        app.osc.hideSeekPreview()
    }

    func reviewJellyfinSubtitles(_ window: NSWindow,
                                 capture: @MainActor (NSWindow, String) async throws -> Void) async throws {
        try await wait("Both Jellyfin tracks are ready before opening any subtitle dialog") {
            let subs = self.snapshot.tracks.filter { $0.kind == .subtitle && $0.external }
            return subs.count == 2 && !subs.contains(where: \.selected)
        }
        app.osc.noteActivity()
        app.tracks.subtitleButton.performClick(nil)
        try await wait("Both server tracks in standard subtitle selector") {
            let rows = self.app.tracks.panel.choiceButtons
            let tracks = self.snapshot.tracks.filter { $0.kind == .subtitle && $0.external }
            return self.app.tracks.panelKind == .subtitle && tracks.allSatisfy { track in
                rows.contains { $0.trackAction == .select(kind: .subtitle, id: track.id) && $0.isEnabled }
            }
        }
        try await captureMovieSurface(window, "jellyfin-track-picker")
        app.tracks.dismissPopover()
        guard let source = snapshot.source, source.isJellyfinStream,
              let item = app.menuBar?.menus[.subtitles]?.items.first(where: {
                  ($0.representedObject as? TrackMenuAction) == .openSubtitleServices
              }), let action = item.action, app.validateMenuItem(item),
              NSApp.sendAction(action, to: item.target, from: item), window.attachedSheet == nil,
              let panel = NSApp.windows.compactMap({ $0 as? SubtitleServicesWindow }).first(where: { $0.isVisible }),
              panel.model.isJellyfin, panel.model.title == "Midnight" else {
            throw VerifyError("Get Subtitles did not open for the active Jellyfin movie")
        }
        defer {
            if panel.isVisible { panel.close() }
            window.makeKeyAndOrderFront(nil)
        }
        try await wait("Get Subtitles lists both external tracks on the playing edition") {
            panel.model.serverTrackStatus.inMenu.map(\.language) == ["heb", "rus"] && !panel.model.busy
        }
        try await capture(panel, "jellyfin-subtitles")
        panel.model.generateFromHere()
        try await capture(panel, "jellyfin-generate")
        panel.model.page = .search
        let file: URL
        if options.scenarioID == "unified-jellyfin-tools" {
            // This scenario takes one synthetic MP4. The subtitle import
            // fixture belongs to its disposable profile, never the source folder.
            guard options.permitsUnifiedChecks else { throw VerifyError("Requires a preview profile") }
            file = options.profile.appendingPathComponent("Midnight.en.srt")
            let cue = "1\n00:00:06,000 --> 00:00:09,000\nThe umbrella is on the platform.\n\n"
            try Data(cue.utf8).write(to: file, options: .withoutOverwriting)
        } else {
            file = options.fixture.deletingLastPathComponent().appendingPathComponent("Midnight.en.srt")
        }
        await panel.model.local(file)
        guard panel.model.preview?.rows?.isEmpty == false else { throw VerifyError("No Jellyfin SRT preview") }
        try await capture(panel, "jellyfin-srt")
        await panel.model.save()
        try await wait("Direct Play selected the imported external SRT without restarting") {
            self.snapshot.source == source && self.snapshot.status == .paused &&
                self.snapshot.tracks.contains { $0.kind == .subtitle && $0.external && $0.selected }
        }
        try await wait("Jellyfin subtitle text can be searched") {
            guard case .subtitleSearch(let result)? = self.app.client?.query(.subtitleSearch(query: "umbrella"))
            else { return false }
            return !result.matches.isEmpty
        }
        guard let russian = panel.model.serverTracks.first(where: { $0.language == "rus" }) else {
            throw VerifyError("Missing Russian track on the playing edition")
        }
        await panel.model.loadServerTrack(russian)
        guard panel.model.problem == nil else { throw VerifyError("Failed to load a Jellyfin SRT") }
        try await wait("Direct Play selected an existing server SRT without duplicating it") {
            let tracks = self.snapshot.tracks.filter { $0.kind == .subtitle && $0.external }
            return self.snapshot.source == source && self.snapshot.status == .paused &&
                tracks.count == 3 && tracks.contains(where: \.selected)
        }
        try await capture(panel, "jellyfin-server-srt")
        panel.close()
        try await wait("Jellyfin SRT remains searchable after closing Get Subtitles") {
            guard case .subtitleSearch(let result)? = self.app.client?.query(.subtitleSearch(query: "экспресс"))
            else { return false }
            return !result.matches.isEmpty
        }
    }

    func captureMovieSurface(_ window: NSWindow, _ name: String) async throws {
        guard let root = window.contentView, let video = app.video else { throw VerifyError("Missing movie view") }
        root.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        let bounds = root.bounds
        let screen = await captureCompositor(width: Int((bounds.width * 2).rounded()),
                                             height: Int((bounds.height * 2).rounded()), window: window)
        let frame = try await captureVideoFrame(video, width: Int(video.bounds.width * 2), height: Int(video.bounds.height * 2))
        guard let frame, let image = screen ?? windowComposite(root: root, video: video, frame: frame.image) else {
            throw VerifyError("Cannot capture the Direct Play surface")
        }
        try writeVerificationCapture(NSBitmapImageRep(cgImage: image), bounds: screen == nil ? root.bounds : bounds,
                                     name: name)
        observations.append(["name": name, "capture": screen == nil ? "app_composite_2x" : "window_compositor_2x",
                             "welcome": app.history.showsWelcome, "status": snapshot.status.rawValue,
                             "chapter_thumbnails": app.upNext.panel.chaptersPane.chapterRows.filter(\.hasDecodedThumbnail).count])
    }
}
