import AppKit
import XCTest
@testable import OKPlayerShell

final class SavedPlaylistScopeTests: XCTestCase {
    @MainActor
    func testAddingJellyfinWarnsBeforeAVisibleLocalCopyBecomesScoped() {
        let local = SavedPlaylistEntry(label: "Local clip", source: .local(path: "/Videos/Clip.mp4"))
        let clip = SavedPlaylistEntry(label: "YouTube clip", source: .youtube(url: "https://www.youtube.com/watch?v=fixture0001"))
        let film = SavedPlaylistEntry(label: "Hidden film", source: .jellyfin(profile: Fixture.adult, item: UUID(), edition: "cut"))
        let id = UUID()
        let portable = SavedPlaylist(id: id, label: "Evening", content: .snapshot(entries: [local, clip]))
        let scoped = SavedPlaylist(id: id, label: "Evening", content: .snapshot(entries: [local, clip, film]))
        XCTAssertEqual(SavedPlaylist.jellyfinAdditionWarning(to: portable),
                       "This playlist will be visible only with the current Jellyfin account and content settings.")
        XCTAssertNil(SavedPlaylist.jellyfinAdditionWarning(to: scoped))
        for profile in [nil, "other-account", "other-filter"] {
            XCTAssertEqual(SavedPlaylistController.visible([portable, scoped], profile: profile), [portable])
        }
        XCTAssertEqual(SavedPlaylistController.visible([scoped], profile: Fixture.adult), [scoped])
    }

    @MainActor
    func testSignOutPurgesPriorAndUpcomingEditionsWithoutRestartingLocalPlayback() throws {
        let fixture = try Fixture()
        defer { fixture.close() }
        let app = fixture.app
        XCTAssertEqual(app.upNext.panel.list.rows.map(\.title), ["Concert", "Song", "Film", "Clip", "Song"])
        app.jellyfinLibrary.signOut()
        XCTAssertEqual(fixture.commands, [.playlist(action: .remove(index: 2)), .playlist(action: .remove(index: 0))])
        XCTAssertEqual(fixture.live.items.map(\.title), ["Song", "Clip", "Song"])
        XCTAssertEqual(fixture.live.currentIndex, 0)
        XCTAssertEqual(app.client?.store.snapshot.timePos, 77)
        fixture.assertCachesFollowQueue()
        XCTAssertEqual(app.upNext.panel.list.activation(ofRow: 1), .playlist(action: .jump(index: 1)))
    }

    @MainActor
    func testRefreshKeepsGrantsUntilTheFilterChangesDuringYouTubePlayback() throws {
        let fixture = try Fixture(current: 3)
        defer { fixture.close() }
        let library = fixture.app.jellyfinLibrary
        library.refresh()
        XCTAssertEqual(fixture.visibilityRequests, 1)
        XCTAssertTrue(fixture.commands.isEmpty)
        XCTAssertEqual(fixture.live.items.count, 5)
        library.setShowAdult(true)
        XCTAssertEqual(fixture.visibilityRequests, 2)
        XCTAssertEqual(fixture.live.items.map(\.title), ["Song", "Clip", "Song"])
        XCTAssertEqual(fixture.live.currentIndex, 1)
        fixture.assertCachesFollowQueue()
    }

    @MainActor
    func testRevocationDuringANewerOpenNeverEditsTheReplacementQueueByOldIndex() throws {
        let fixture = try Fixture(current: 2)
        defer { fixture.close() }
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 880, height: 520))
        fixture.app.attachLibrary(to: host)
        fixture.app.navigation.opening()
        let opened = fixture.app.navigation.openCount
        // The new playlist arrived in the session but the window hasn't
        // drained the corresponding event yet.
        fixture.live = upNextPlaylist(["A.wav", "B.wav", "C.wav"], current: 1)
        fixture.app.jellyfinLibrary.signOut()
        XCTAssertEqual(fixture.app.navigation.openCount, opened)
        XCTAssertTrue(fixture.commands.isEmpty)
        fixture.assertCachesFollowQueue()
    }

    @MainActor
    func testRevocationStopsAnActiveJellyfinEditionAndClearsTheHiddenPanel() throws {
        let fixture = try Fixture(current: 2)
        defer { fixture.close() }
        fixture.app.jellyfinLibrary.signOut()
        XCTAssertEqual(fixture.commands, [.close])
        XCTAssertTrue(fixture.live.items.isEmpty)
        fixture.assertCachesFollowQueue()
    }

    /// #1673: what plays goes on, whether the server answers the new policy or not.
    @MainActor
    func testAFilmGoesOnWhenAdultContentIsSwitchedOnAndEndsWhenItIsSwitchedOff() throws {
        for answers in [true, false] {
            let fixture = try Fixture(current: 2)
            defer { fixture.close() }
            let library = fixture.app.jellyfinLibrary
            library.stopDirectPlay = { _ = fixture.app.upNext.dispatch?(.close) }
            library.later = { _, _ in }
            fixture.answers = answers
            library.setShowAdult(true)
            XCTAssertEqual(library.policyOwed, !answers)
            XCTAssertEqual(fixture.commands, [.playlist(action: .remove(index: 0))], "the album goes, the film stays")
            XCTAssertEqual(fixture.live.items.map(\.title), ["Song", "Film", "Clip", "Song"])
            XCTAssertEqual(fixture.live.currentIndex, 1)
            fixture.assertCachesFollowQueue()
            fixture.answers = true
            library.refresh()
            XCTAssertFalse(fixture.commands.contains(.close))
            guard answers else { continue }
            library.setShowAdult(false)
            XCTAssertTrue(fixture.commands.contains(.close))
        }
    }

    @MainActor
    func testAFilmThatWentOnStillEndsWithTheAccountAndInAPrivateSession() throws {
        for signsOut in [true, false] {
            let fixture = try Fixture(current: 2)
            defer { fixture.close() }
            let library = fixture.app.jellyfinLibrary
            library.later = { _, _ in }
            fixture.answers = false
            library.setShowAdult(true)
            XCTAssertEqual(fixture.live.items.count, 4)
            if signsOut {
                library.signOut()
            } else {
                let batch = EventBatch(schemaVersion: 1, events: [.history(event: .privateSession(enabled: true))])
                fixture.app.client?.store.apply(batch)
                fixture.app.browser.playlists.syncScope()
            }
            XCTAssertEqual(fixture.commands.last, .close, "signs out: \(signsOut)")
            XCTAssertTrue(fixture.live.items.isEmpty)
        }
    }

    /// The film is over, and its library is hidden while the server is away.
    @MainActor
    func testTheRowOfAFilmGoesWithItsHiddenLibraryOnceAnotherTitlePlays() throws {
        for switches in [true, false] {
            let fixture = try Fixture(current: 2)
            defer { fixture.close() }
            let library = fixture.app.jellyfinLibrary
            library.later = { _, _ in }
            fixture.answers = false
            library.setShowAdult(true)
            if !switches { library.setShowAdult(false) }
            XCTAssertEqual(fixture.live.items.map(\.title), ["Song", "Film", "Clip", "Song"])
            fixture.live.currentIndex = 2
            library.privateLibraries = { ["films"] }
            if switches { library.setShowAdult(false) } else { library.refresh() }
            XCTAssertEqual(fixture.live.items.map(\.title), ["Song", "Clip", "Song"], "switches: \(switches)")
            XCTAssertFalse(fixture.commands.contains(.close))
            fixture.assertCachesFollowQueue()
        }
    }

    /// The server comes back by itself while the viewer types a name or reads a playlist.
    @MainActor
    func testThePolicyThatGotThroughLeavesTheSheetAndThePageAlone() async throws {
        let fixture = try Fixture(current: 3)
        defer { fixture.close() }
        let library = fixture.app.jellyfinLibrary, playlists = fixture.app.browser.playlists
        let model = fixture.app.browser.chrome.saved
        library.later = { _, _ in }
        let store = SavedPlaylistStore(configDirectory: fixture.root)
        let film = SavedPlaylistEntry(label: "Film", source: .jellyfin(profile: Fixture.adult, item: UUID(), edition: "cut"))
        let clip = SavedPlaylistEntry(label: "Clip", source: .youtube(url: "https://www.youtube.com/watch?v=fixture0001"))
        _ = try await store.saveSnapshot(label: "Evening", entries: [film])
        _ = try await store.saveSnapshot(label: "Clips", entries: [clip])
        fixture.answers = false
        library.setShowAdult(true)
        playlists.present()
        for _ in 0..<500 where model.playlists.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        let read = try XCTUnwrap(model.playlists.first)
        XCTAssertEqual(read.label, "Clips")
        model.select(read)
        model.query = "Clips"
        model.anchor = read.id
        let parent = SheetParent(), sheet = Sheet()
        sheet.attachedTo = parent
        playlists.saveSheet = sheet
        fixture.answers = true
        library.refresh()
        for _ in 0..<500 where model.playlists.count < 2 { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(Set(model.playlists.map(\.label)), ["Evening", "Clips"])
        XCTAssertEqual(model.selection, read)
        XCTAssertEqual(model.query, "Clips")
        XCTAssertEqual(model.anchor, read.id)
        XCTAssertEqual(parent.ended, 0)
        // With the account they go.
        library.signOut()
        XCTAssertEqual(parent.ended, 1)
        XCTAssertNil(model.selection)
        // Another account is no return of the one before.
        model.query = "Clips"
        library.connect(password: "fixture")
        XCTAssertNotNil(library.playlistProfile)
        XCTAssertEqual(model.query, "")
    }

    /// A song is withdrawn by the core with the policy it was given under.
    @MainActor
    func testASongOfTheLibraryEndsWithItsPolicy() throws {
        let fixture = try Fixture(current: 0)
        defer { fixture.close() }
        fixture.app.jellyfinLibrary.setShowAdult(true)
        XCTAssertEqual(fixture.commands, [.close])
    }

    @MainActor
    func testPlaylistsSaysWhyJellyfinTitlesAreMissingAndAsksTheServer() async throws {
        let fixture = try Fixture(current: 3)
        defer { fixture.close() }
        let library = fixture.app.jellyfinLibrary, model = fixture.app.browser.chrome.saved
        library.later = { _, _ in }
        let film = SavedPlaylistEntry(label: "Film", source: .jellyfin(profile: Fixture.adult, item: UUID(), edition: "cut"))
        _ = try await SavedPlaylistStore(configDirectory: fixture.root).saveSnapshot(label: "Evening", entries: [film])
        fixture.answers = false
        library.setShowAdult(true)
        let asked = fixture.visibilityRequests
        fixture.app.browser.playlists.present()
        XCTAssertEqual(fixture.visibilityRequests, asked + 1)
        for _ in 0..<500 where model.problem == nil { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(model.problem, library.policyProblem)
        XCTAssertNotNil(model.problem)
        XCTAssertTrue(model.playlists.isEmpty)
        fixture.answers = true
        model.reload()
        for _ in 0..<500 where model.playlists.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(model.playlists.map(\.label), ["Evening"])
        XCTAssertNil(model.problem)
    }

    /// ok-player#1746
    @MainActor
    func testPickedVideosGoToTheEndOfASavedPlaylist() async throws {
        let fixture = try Fixture(current: 3)
        defer { fixture.close() }
        let library = fixture.app.jellyfinLibrary, model = fixture.app.browser.chrome.saved
        library.later = { _, _ in }
        library.setShowAdult(true)
        let store = SavedPlaylistStore(configDirectory: fixture.root)
        let clip = SavedPlaylistEntry(label: "Clip", source: .youtube(url: "https://www.youtube.com/watch?v=fixture0001"))
        _ = try await store.saveSnapshot(label: "Evening", entries: [clip])
        _ = try await store.saveOriginal(label: "Link", url: "https://www.youtube.com/playlist?list=PLmix")
        model.reload()
        for _ in 0..<500 where model.busy || model.playlists.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(model.copies.map(\.label), ["Evening"], "a link to YouTube takes no other videos")

        let ids = [UUID(), UUID(), UUID()]
        let rows = try ids.map { id in
            try JSONDecoder().decode(JellyfinNode.self, from: Data("""
            {"id":"\(id)","title":"Take","kind":"Video","folder":false,
             "video":{"id":"\(id)","title":"Take","kind":"Video","duration":5,"position":0,"progress":0,"artwork":false}}
            """.utf8))
        }
        let page = JellyfinDirectory(rows[0])
        page.append(rows)
        page.startPicking(rows[2])
        page.pick(rows[0], through: false, in: rows)
        let copy = try XCTUnwrap(model.copies.first)
        // The core refuses all of them: nothing is saved, and the choice stays.
        model.add(page, copy)
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(page.picked.count, 2)
        let take = SavedPlaylistEntry(label: "Take", source: .jellyfin(profile: Fixture.adult, item: ids[0], edition: "cut"))
        fixture.captured = [take]
        model.add(page, copy)
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(fixture.asked, [ids[0].uuidString, ids[2].uuidString])
        XCTAssertFalse(page.picking)
        let saved = try await store.load()
        XCTAssertEqual(saved.first?.content, .snapshot(entries: [clip, take]))
        XCTAssertEqual(model.copies.first?.content, .snapshot(entries: [clip, take]))
        XCTAssertTrue(fixture.commands.allSatisfy { $0 != .close }, "what plays goes on")

        // A choice made while the server answers stays.
        page.startPicking(rows[0])
        fixture.beforeReply = {
            page.stopPicking()
            page.startPicking(rows[1])
        }
        model.add(page, try XCTUnwrap(model.copies.first))
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(page.playlistPicks.filter { !$0.severalVersions }.map(\.id), [ids[1].uuidString])
    }

    @MainActor
    func testJellyfinSignInReloadsThePickerAndKeepsTheTypedLocalPlaylistName() async throws {
        let fixture = try Fixture(current: 3)
        defer { fixture.close() }
        let app = fixture.app, library = app.jellyfinLibrary, controller = app.browser.playlists
        let model = app.browser.chrome.saved, store = SavedPlaylistStore(configDirectory: fixture.root)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        app.window = window
        defer {
            if let sheet = window.attachedSheet { window.endSheet(sheet, returnCode: .cancel) }
            window.close()
        }
        library.signOut()
        let local = SavedPlaylistEntry(label: "Local", source: .local(path: "/Videos/Local.mp4"))
        _ = try await store.saveSnapshot(label: "Local copy", entries: [local])
        model.reload()
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        let selection = model.localSelection
        let video = PlaylistVideoPick(id: "local", title: local.label, source: .saved(local.source))
        selection.pick(video, through: false, in: [video])
        model.addVideos(selection, [video], "Initial name", nil)
        let sheet = try XCTUnwrap(controller.saveSheet)
        let field = try XCTUnwrap(sheet.initialFirstResponder as? NSTextField)
        field.stringValue = "Typed name"
        library.connect(password: "fixture")
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(window.attachedSheet === sheet)
        XCTAssertEqual(field.stringValue, "Typed name")
        XCTAssertEqual(model.copies.map(\.label), ["Local copy"])
        window.endSheet(sheet, returnCode: .alertFirstButtonReturn)
        for _ in 0..<500 where selection.picking { try await Task.sleep(for: .milliseconds(10)) }
        let saved = try await store.load()
        XCTAssertEqual(saved.first(where: { $0.label == "Typed name" })?.content, .snapshot(entries: [local]))
    }

    @MainActor
    func testJellyfinSignOutReportsAnInterruptedAddAndClearsScopedCopies() async throws {
        let fixture = try Fixture(current: 3)
        defer { fixture.close() }
        let app = fixture.app, model = app.browser.chrome.saved, library = app.jellyfinLibrary
        library.setShowAdult(true)
        let store = SavedPlaylistStore(configDirectory: fixture.root)
        let local = SavedPlaylistEntry(label: "Local", source: .local(path: "/Videos/Local.mp4"))
        let film = SavedPlaylistEntry(label: "Private film", source: .jellyfin(profile: Fixture.adult, item: UUID(), edition: "cut"))
        _ = try await store.saveSnapshot(label: "Local copy", entries: [local])
        _ = try await store.saveSnapshot(label: "Scoped copy", entries: [film])
        model.reload()
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        let copy = try XCTUnwrap(model.copies.first)
        XCTAssertEqual(model.copies.count, 2)

        let localPick = PlaylistVideoPick(id: "local", title: local.label, source: .saved(local.source))
        model.localSelection.pick(localPick, through: false, in: [localPick])
        let id = UUID()
        let video = PlaylistVideoPick(id: id.uuidString, title: "Next film", source: .jellyfin)
        let selection = model.jellyfinSelection
        selection.pick(video, through: false, in: [video])
        fixture.captured = [SavedPlaylistEntry(label: video.title, source: .jellyfin(profile: Fixture.adult, item: id, edition: "cut"))]
        fixture.beforeReply = {
            library.signOut()
            XCTAssertFalse(model.copies.contains(where: { $0.label == "Scoped copy" }))
        }
        model.addVideos(selection, [video], "Jellyfin", copy)
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(app.statusLayer.toast.text?.contains("Adding videos was interrupted") == true)
        XCTAssertEqual(model.copies.map(\.label), ["Local copy"])
        XCTAssertTrue(model.localSelection.picking)
        let saved = try await store.load()
        XCTAssertEqual(saved.first?.content, .snapshot(entries: [local]))
    }

    @MainActor
    func testPickerAndQueueKeepEveryVideoWhenSomeTitlesNeedReplacement() async throws {
        let fixture = try Fixture()
        defer { fixture.close() }
        let model = fixture.app.browser.chrome.saved
        let store = SavedPlaylistStore(configDirectory: fixture.root)
        let original = SavedPlaylistEntry(label: "Original", source: .local(path: "/Videos/Original.mp4"))
        _ = try await store.saveSnapshot(label: "Copy", entries: [original])
        model.reload()
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }

        let url = "https://www.youtube.com/watch?v=fixture0001"
        let titles = ["Normal", "What does https:// mean?", "The TOKEN= argument", "What is password=?", String(repeating: "x", count: 513)]
        let picks = titles.enumerated().map { index, title in
            PlaylistVideoPick(id: String(index), title: title, source: .saved(.youtube(url: url)))
        }
        let selection = model.youTubeSelection
        for row in picks { selection.pick(row, through: false, in: picks) }
        model.addVideos(selection, selection.ordered(in: picks), "YouTube", try XCTUnwrap(model.copies.first))
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        let queue = try SavedPlaylistQueue(playlist: PlaylistState(items: titles.map {
            PlaylistEntry(source: MediaSource(kind: .url, location: url), title: $0)
        }), jellyfin: [], queued: 0)
        XCTAssertEqual(queue.entries.map(\.label), ["Normal", "YouTube video 2", "YouTube video 3", "YouTube video 4", "YouTube video 5"])
        let saved = try await store.load()
        XCTAssertEqual(saved.first?.content, .snapshot(entries: [original] + queue.entries))
        XCTAssertFalse(selection.picking)
    }

    @MainActor
    func testSharedPickerAppendsLocalLinkedAndYouTubeVideosInSurfaceOrder() async throws {
        let fixture = try Fixture()
        defer { fixture.close() }
        let model = fixture.app.browser.chrome.saved
        let store = SavedPlaylistStore(configDirectory: fixture.root)
        let first = SavedPlaylistEntry(label: "Original", source: .local(path: "/Videos/Original.mp4"))
        let id = try await store.saveSnapshot(label: "Evening", entries: [first])
        model.reload()
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }

        let local = PlaylistVideoPick(LocalCatalogItem(path: "/Videos/First.mp4", filename: "First.mp4",
                                                      title: "First", kind: .file, year: nil, lookupTitle: nil))
        let linked = LinkCard(link: LocalLink(path: "/Videos/Link", name: "Linked clip", target: nil),
                              state: .ready, target: "/Volumes/Media/Linked.mp4", isVideo: true)
        let target = try XCTUnwrap(linked.playlistPick)
        let localRows = [local, target]
        let picker = model.localSelection
        picker.pick(target, through: false, in: localRows)
        picker.pick(local, through: true, in: localRows)
        model.addVideos(picker, picker.ordered(in: localRows), "Videos", try XCTUnwrap(model.copies.first))
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertFalse(picker.picking)

        let card = try JSONDecoder().decode(YouTubeCard.self, from: Data("""
        {"id":"fixture0001","url":"https://youtu.be/fixture0001?si=sharing","title":"YouTube clip",
         "live":false,"premiere":false,"short":false,"viewed":false,"later":false,"starred":false,"taste":0}
        """.utf8))
        let video = PlaylistVideoPick(card)
        model.youTubeSelection.pick(video, through: false, in: [video])
        model.addVideos(model.youTubeSelection, model.youTubeSelection.ordered(in: [video]),
                        "YouTube", try XCTUnwrap(model.copies.first))
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
        let copies = try await store.load()
        XCTAssertEqual(copies.first(where: { $0.id == id })?.content, .snapshot(entries: [
            first, SavedPlaylistEntry(label: "First", source: .local(path: "/Videos/First.mp4")),
            SavedPlaylistEntry(label: "Linked clip", source: .local(path: "/Volumes/Media/Linked.mp4")),
            SavedPlaylistEntry(label: "YouTube clip", source: .youtube(url: "https://www.youtube.com/watch?v=fixture0001")),
        ]))
        XCTAssertFalse(model.youTubeSelection.picking)
        XCTAssertTrue(fixture.asked.isEmpty, "Local and YouTube videos do not ask Jellyfin")
        XCTAssertTrue(fixture.commands.isEmpty)
    }

    @MainActor
    func testSkippedVersionsNameOnlyCurrentlyVisibleFilmsWithAndWithoutOtherAdds() async throws {
        let fixture = try Fixture()
        defer { fixture.close() }
        let app = fixture.app, model = app.browser.chrome.saved
        app.jellyfinLibrary.setShowAdult(true)
        let store = SavedPlaylistStore(configDirectory: fixture.root)
        let first = SavedPlaylistEntry(label: "Local", source: .local(path: "/Videos/Local.mp4"))
        _ = try await store.saveSnapshot(label: "Evening", entries: [first])
        model.reload()
        for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }

        let group = UUID(), multiple = UUID(), unavailable = UUID(), single = UUID()
        let pick: (UUID, String, Bool) -> PlaylistVideoPick = {
            PlaylistVideoPick(id: $0.uuidString.replacingOccurrences(of: "-", with: "").lowercased(),
                              title: $1, source: .jellyfin, severalVersions: $2)
        }
        let rows = [pick(group, "Stale group name", true), pick(multiple, "Stale title", false),
                    pick(unavailable, "Hidden film", true)]
        let groupEntry = SavedPlaylistEntry(label: "Grouped film", source: .jellyfin(profile: Fixture.adult, item: group, edition: "one"))
        let singleEntry = SavedPlaylistEntry(label: "Single film", source: .jellyfin(profile: Fixture.adult, item: single, edition: "one"))
        fixture.versionChoices = [JellyfinPlaylistVersionChoice(item: multiple, label: "Film with two cuts")]
        let selection = model.jellyfinSelection
        for includesSingle in [false, true] {
            fixture.captured = includesSingle ? [groupEntry, singleEntry] : [groupEntry]
            let all = includesSingle ? rows + [pick(single, "Single film", false)] : rows
            selection.stop()
            for row in all { selection.pick(row, through: false, in: all) }
            model.addVideos(selection, selection.ordered(in: all), "Films", try XCTUnwrap(model.copies.first))
            for _ in 0..<500 where model.busy { try await Task.sleep(for: .milliseconds(10)) }
            let notice = try XCTUnwrap(app.statusLayer.toast.text)
            XCTAssertTrue(notice.contains("Grouped film"))
            XCTAssertTrue(notice.contains("Film with two cuts"))
            XCTAssertFalse(notice.contains("Hidden film"))
            XCTAssertFalse(notice.contains("Stale"))
            XCTAssertEqual(selection.picking, !includesSingle)
            let saved = try await store.load()
            XCTAssertEqual(saved.first?.content, .snapshot(entries: includesSingle ? [first, singleEntry] : [first]))
        }
        app.jellyfinLibrary.signOut()
        XCTAssertNil(app.statusLayer.toast.text)
    }

    /// Two files of one film are one card, and only the viewer chooses between them.
    @MainActor
    func testACardOfSeveralFilesIsNotAddedByItself() throws {
        let rows = try ["one", "two", "other"].map { id in
            try JSONDecoder().decode(JellyfinNode.self, from: Data("""
            {"id":"\(id)","title":"Film","kind":"Movie","folder":false,
             "video":{"id":"\(id)","title":"Film","kind":"Movie","duration":5,"position":0,"progress":0,
                      "artwork":false,"movieKey":"\(id == "other" ? "b" : "a")"}}
            """.utf8))
        }
        let page = JellyfinDirectory(rows[0])
        page.append(rows)
        XCTAssertEqual(page.entries.count, 2)
        page.startPicking(rows[0])
        page.pick(rows[2], through: false, in: page.entries)
        XCTAssertEqual(page.picked.count, 2)
        XCTAssertEqual(page.playlistPicks.filter { !$0.severalVersions }.map(\.id), ["other"])
    }
}

/// Stands in for the window of the player. Neither is ever shown.
private final class SheetParent: NSWindow {
    var ended = 0
    override func endSheet(_ sheetWindow: NSWindow, returnCode: NSApplication.ModalResponse) { ended += 1 }
}

private final class Sheet: NSWindow {
    weak var attachedTo: NSWindow?
    override var sheetParent: NSWindow? { attachedTo }
}

/// A real controller and hidden AppKit panel. Only server replies and the
/// session's queue commands are substituted, without any network or media.
@MainActor
private final class Fixture {
    let app: PlayerApp
    let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    var live: PlaylistState
    var commands: [Command] = []
    var visibilityRequests = 0
    var answers = true
    var captured: [SavedPlaylistEntry] = []
    var versionChoices: [JellyfinPlaylistVersionChoice] = []
    var asked: [String] = []
    var beforeReply: (() -> Void)?
    static let adult = String(repeating: "ab", count: 32)

    init(current: Int = 1) throws {
        _ = NSApplication.shared
        app = PlayerApp()
        let song = PlaylistEntry(source: MediaSource(kind: .local, location: "/Music/Song.flac"), title: "Song")
        let concert = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://first/Music.flac"), title: "Concert")
        let film = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://last/Jellyfin.mkv"), title: "Film")
        let clip = PlaylistEntry(source: MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=fixture0001"), title: "Clip")
        live = PlaylistState(items: [concert, song, film, clip, song], currentIndex: current)
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        let client = try SessionClient(config: config)
        app.client = client
        app.jellyfinLibrary = JellyfinLibrary { [weak self] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility":
                self?.visibilityRequests += 1
                if self?.answers == false { reply(JellyfinReply(error: "Could not reach Jellyfin.")); return }
                let profile = request["show_adult"] as? Bool == true ? Fixture.adult : "filtered"
                reply(JellyfinReply(viewing: true, playlistProfile: profile))
            case "captureplaylist":
                self?.asked = request["videos"] as? [String] ?? []
                self?.beforeReply?()
                reply(JellyfinReply(playlistEntries: self?.captured, playlistVersionChoices: self?.versionChoices))
            default: reply(JellyfinReply(items: []))
            }
        }
        app.upNext.query = { [weak self] query in
            guard let self else { return nil }
            switch query {
            case .playlist: return .playlist(playlist: live)
            case .queueView: return .queueView(view: upNextView(live))
            default: return nil
            }
        }
        app.upNext.dispatch = { [weak self] command in
            guard let self else { return .noOp }
            commands.append(command)
            switch command {
            case .playlist(.remove(let index)):
                guard live.items.indices.contains(index), let current = live.currentIndex, current != index else { return .noOp }
                live.items.remove(at: index)
                if index < current { live.currentIndex = current - 1 }
            case .close: live = PlaylistState()
            default: XCTFail("Unexpected playback command")
            }
            return .applied
        }
        app.browser.playlists.connect(app, directory: root)
        app.jellyfinLibrary.viewingChanged = { [weak self] in self?.app.browser.playlists.syncScope() }
        app.jellyfinLibrary.connect(password: "fixture")
        let snapshot = SessionSnapshot(status: .playing, source: live.items[current].source, timePos: 77)
        client.store.replace(with: snapshot)
        client.store.replace(playlist: live)
        app.playlist.state = live
        app.browser.chrome.playlist = live
        app.upNext.sessionChanged(playlist: live, snapshot: snapshot)
    }

    func assertCachesFollowQueue(file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(app.client?.store.playlist, live, file: file, line: line)
        XCTAssertEqual(app.playlist.state, live, file: file, line: line)
        XCTAssertEqual(app.browser.chrome.playlist, live, file: file, line: line)
        XCTAssertEqual(app.upNext.panel.list, upNextView(live), file: file, line: line)
    }

    func close() {
        app.client?.close()
        try? FileManager.default.removeItem(at: root)
    }
}
