import AppKit

@MainActor
extension VerifyRun {
    func verifyUnifiedLibraries(_ window: NSWindow) async throws {
        let library = app.jellyfinLibrary
        guard options.permitsUnifiedChecks, options.scenarioID == "unified-libraries",
              options.fixture.lastPathComponent == "Midnight.mp4",
              let raw = ProcessInfo.processInfo.environment["OKP_VERIFY_JELLYFIN_PORT"],
              let port = UInt16(raw), port > 0, let client = app.client, !client.store.privateSession,
              let video = app.video, snapshot.source == nil, library.user == nil,
              app.history.welcome.entries.isEmpty,
              !FileManager.default.fileExists(atPath: options.profile.appendingPathComponent("data/history.json").path)
        else { throw VerifyError("Use a fresh isolated preview and synthetic loopback library") }

        var controls: [String: HistoryControl] = [:]
        library.directoryControls = { controls = $0 }
        defer { library.directoryControls = nil }
        /// `node`: the control must already belong to this very node. After a reload the row of the node before
        /// can still be there under the same id, and the library rightly refuses what it does.
        func activate(_ key: String, of node: JellyfinNode? = nil) async throws {
            try await wait("mounted library control " + key + (node == nil ? "" : " of the current node")) {
                controls[key]?.activate != nil &&
                    (node == nil || controls[key]?.owner == node.map(ObjectIdentifier.init))
            }
            controls[key]?.activate?()
        }
        func roots(_ expected: [String]) async throws {
            try await wait("the current account sees \(expected.count) ordered roots") {
                !library.applyingVisibility && !library.loading && library.problem == nil &&
                    library.libraries.map(\.title) == expected && library.directory == nil
            }
        }
        func open(_ title: String, first: String) async throws -> JellyfinDirectory {
            let nodes = library.directory?.entries ?? library.libraries
            guard let node = nodes.first(where: { $0.title == title }) else { throw VerifyError("Missing " + title) }
            try await activate((library.directory == nil ? "root:" : "entry:") + node.id, of: node)
            try await wait("open " + title) {
                library.directory?.node === node && library.directory?.entries.first?.title == first
            }
            guard let page = library.directory else { throw VerifyError("Lost the visible page") }
            return page
        }
        func back(_ parent: JellyfinDirectory?) async throws {
            try await activate("jellyfin.back")
            guard library.directory === parent else { throw VerifyError("Back discarded the parent page") }
        }
        func capture(_ name: String) async throws {
            try await Task.sleep(for: .milliseconds(300))
            window.contentView?.layoutSubtreeIfNeeded()
            if self.app.navigation.inCorner {
                try await captureMovieSurface(window, name)
            } else {
                let mode = try await captureUtilityImage(window, name: name)
                observations.append(["name": name, "capture": mode])
            }
        }

        let source = MediaSource(kind: .local, location: options.fixture.path)
        app.play(source, resumeFrom: 0)
        try await wait("local video and audio are playing before browsing") {
            self.snapshot.status == .playing && self.swaps > 2 && video.hasVideo &&
                self.snapshot.tracks.contains { $0.kind == .audio && $0.selected } && self.app.osc.seekDetails != nil
        }
        guard let generation = app.osc.seekDetails?.sourceGeneration,
              let audio = snapshot.tracks.first(where: { $0.kind == .audio && $0.selected })?.id,
              let start = snapshot.timePos else { throw VerifyError("No playback clocks") }
        let before = swaps
        let opens = app.navigation.openCount
        window.setContentSize(CGSize(width: 960, height: 660))
        app.browse(.library)
        library.server = "http://127.0.0.1:\(port)"
        library.username = "Viewer"
        library.connect(password: "fixture")
        try await roots(["Vinyl", "Live Sessions", "Studio Releases", "Cinema"])
        let vinyl = library.libraries[0]
        let live = library.libraries[1]
        let records = library.libraries[2]
        guard records.id != live.id, records.collection == "music", live.collection == "music",
              vinyl.collection == "mixed",
              library.user == "Viewer" else { throw VerifyError("Music views were collapsed") }
        try await capture("libraries-home")
        let first = try await open("Vinyl", first: "Studio")
        let studio = try await open("Studio", first: "Night Shift")
        let album = try await open("Night Shift", first: "Track 01")
        window.setContentSize(CGSize(width: 490, height: 580))
        try await capture("libraries-album")
        guard album.entries.count == 36, album.nextOffset == 36, album.entries.last?.title == "Track 36",
              album.entries.first?.artists == ["Midnight Quartet"], album.entries.first?.duration == 123.5,
              album.entries.first?.number == 1, album.entries.allSatisfy({ !$0.folder && $0.video == nil })
        else { throw VerifyError("The first page was unbounded or track metadata was lost") }

        func albumScroll(in view: NSView?) -> NSScrollView? {
            guard let view, !view.isHiddenOrHasHiddenAncestor else { return nil }
            if let scroll = view as? NSScrollView, scroll.contentSize.height > 80,
               let document = scroll.documentView, document.frame.height > scroll.contentSize.height * 2 {
                return scroll
            }
            for subview in view.subviews {
                if let scroll = albumScroll(in: subview) { return scroll }
            }
            return nil
        }
        guard let scroll = albumScroll(in: app.jellyfinHost), let document = scroll.documentView else {
            throw VerifyError("No mounted album list")
        }
        scroll.contentView.scroll(to: NSPoint(x: 0, y: document.bounds.height - scroll.contentSize.height))
        scroll.reflectScrolledClipView(scroll.contentView)
        try await wait("scrolling requests the remaining track") {
            album.entries.count == 37 && album.nextOffset == nil && album.entries.last?.title == "Track 37"
        }
        try await capture("libraries-scrolled")
        try await back(studio)
        try await back(first)
        try await back(nil)
        window.setContentSize(CGSize(width: 960, height: 660))
        let grid = try await open("Live Sessions", first: "On Stage")
        guard let stage = grid.entries.first, stage.kind == "MusicAlbum", stage.year == 1992,
              stage.artists == ["The Signals"], stage.duration == 290
        else { throw VerifyError("The Music grid lost album metadata") }
        try await wait("the cover and its separate play button are mounted") {
            controls["entry:" + stage.id]?.activate != nil && controls["music.play:" + stage.id]?.activate != nil
        }
        try await capture("libraries-second")
        let songs = try await open("On Stage", first: "Overture")
        guard let opener = songs.entries.first, songs.entries.map(\.title) == ["Overture", "Encore"],
              opener.disc == 1 else { throw VerifyError("The Music album lost its song order or disc") }
        let trackKey = "music.track:" + opener.id
        try await wait("browsing an album shows tracks beside the grid without starting audio") {
            guard let cover = controls["entry:" + stage.id], let track = controls[trackKey] else { return false }
            return cover.frame.maxX < track.frame.minX && track.activate != nil &&
                controls["music.album:" + stage.id]?.activate != nil && self.snapshot.source == source
        }
        try await capture("libraries-music-wide")
        window.setContentSize(CGSize(width: 490, height: 580))
        try await wait("the same album fits a narrow window") {
            guard let track = controls[trackKey] else { return false }
            return track.frame.minX < 40 && track.activate != nil && controls["music.back"]?.activate != nil
        }
        try await capture("libraries-music-narrow")
        try await activate("music.back")
        try await wait("returning to the grid retains the selected album and original movie") {
            library.directory === grid && grid.entries.first === stage &&
                controls["entry:" + stage.id]?.activate != nil && self.snapshot.source == source
        }
        try await back(nil)
        window.setContentSize(CGSize(width: 930, height: 650))
        let movies = try await open("Cinema", first: "Midnight")
        guard let film = movies.entries.first else { throw VerifyError("Missing scoped movie") }
        try await activate("entry:" + film.id, of: film)
        try await wait("a scoped movie opens its details without replacing the original reader") {
            library.selection?.id == film.id && library.details != nil && library.chosen != nil
        }
        try await capture("libraries-movie")
        try await activate("jellyfin.back")
        guard library.selection == nil && library.directory === movies else {
            throw VerifyError("Back from a movie did not restore its library")
        }
        try await back(nil)
        try await wait("the same movie keeps advancing under the folder browser") {
            self.swaps > before + 4 && (self.snapshot.timePos ?? 0) > start + 0.5
        }
        guard app.jellyfinHost?.window === window, app.video === video, video.window === window,
              !video.isHiddenOrHasHiddenAncestor, !video.videoLayer.isHidden, app.navigation.inCorner,
              app.navigation.openCount == opens, snapshot.source == source, snapshot.status == .playing,
              snapshot.tracks.first(where: { $0.kind == .audio && $0.selected })?.id == audio,
              app.osc.seekDetails?.sourceGeneration == generation
        else { throw VerifyError("Folder navigation interrupted the playing source") }
        interactionChecks.append(["name": "library-corner", "start": start, "end": snapshot.timePos ?? 0,
                                  "swaps": swaps - before, "same_audio": true, "generation": generation,
                                  "first_page": 36, "after_scroll": 37, "movie_details": true])

        library.refresh()
        try await roots(["Vinyl", "Concerts", "Studio Releases", "Cinema"])
        library.openFolder(live)
        guard library.libraries[1].id == live.id, library.directory == nil else {
            throw VerifyError("A stale library control survived refresh")
        }
        try await capture("libraries-renamed")
        _ = try await open("Cinema", first: "Midnight")
        let entered = swaps
        guard let position = snapshot.timePos else { throw VerifyError("No clock before Private Session") }
        app.history.page.setPrivate(true)
        try await wait("private mode keeps the movie and hides the previous screen") {
            client.store.privateSession && library.privateSession && self.swaps > entered + 4 &&
                (self.snapshot.timePos ?? 0) > position && library.directory == nil && library.selection == nil &&
                self.app.navigation.section == .home && self.app.history.welcome.entries.isEmpty
        }
        func playsOn() -> Bool {
            snapshot.source == source && snapshot.status == .playing &&
                app.osc.seekDetails?.sourceGeneration == generation &&
                snapshot.tracks.first(where: { $0.kind == .audio && $0.selected })?.id == audio
        }
        guard playsOn() else { throw VerifyError("Private Session interrupted the playing movie") }
        guard library.historyCandidates.isEmpty && !library.syncEnabled else { throw VerifyError("Private history leak") }
        app.browse(.library)
        try await roots(["Vinyl", "Concerts", "Studio Releases", "Cinema"])
        _ = try await open("Vinyl", first: "Studio")
        guard library.historyCandidates.isEmpty && !library.syncEnabled else { throw VerifyError("Private history leak") }
        try await capture("libraries-private")
        app.history.page.setPrivate(false)
        try await wait("privacy change drops the private folder") {
            !client.store.privateSession && !library.privateSession && library.directory == nil
        }
        guard playsOn() else { throw VerifyError("Leaving Private Session interrupted the playing movie") }
        app.browse(.library)
        try await roots(["Vinyl", "Concerts", "Studio Releases", "Cinema"])
        library.signOut()
        guard library.directory == nil && library.libraries.isEmpty else { throw VerifyError("Stale signed-out roots") }
        library.username = "Guest"
        library.connect(password: "fixture")
        try await roots(["Cinema"])
        library.openFolder(live)
        guard library.user == "Guest", library.directory == nil else { throw VerifyError("Revoked music reopened") }
        try await capture("libraries-guest")
        let cinema = try await open("Cinema", first: "Midnight")
        guard cinema.entries.first?.video?.title == "Midnight" else { throw VerifyError("Missing scoped movie") }
        try await capture("libraries-cinema")
        library.signOut()
        try await Task.sleep(for: .milliseconds(350))
        interactionChecks.append(["name": "library-access", "renamed": true, "retained_parent": true,
                                  "guest_music_count": 0, "private_history": false])
    }
}
