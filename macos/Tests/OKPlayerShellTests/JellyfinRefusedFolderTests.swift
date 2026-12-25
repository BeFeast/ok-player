import XCTest
@testable import OKPlayerShell

/// The server refuses one folder. Everything that is not behind it stays (#1665).
final class JellyfinRefusedFolderTests: XCTestCase {
    private final class Decoder: MusicDecoding {
        var streams: [String] = []
        var stops = 0
        func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) { streams.append(stream) }
        func stop(_ completion: @escaping () -> Void) { stops += 1; completion() }
        func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) {}
    }

    private let denied = "Jellyfin denied access."
    private let decoder = Decoder()
    private var roots: [JellyfinNode] = []
    private var asked: [[String: Any]] = []
    private var pending: [(JellyfinReply) -> Void] = []
    private var grants: [(JellyfinReply) -> Void] = []
    private var queue: [JellyfinTitle] = []
    private lazy var library = JellyfinLibrary { [unowned self] request, reply in
        switch request["action"] as? String {
        case "login": reply(JellyfinReply(user: "Viewer"))
        case "visibility": reply(JellyfinReply(libraries: roots, viewing: true, playlistProfile: "profile"))
        case "resume", "recent", "history", "search": reply(JellyfinReply(items: []))
        case "children":
            asked.append(request)
            pending.append(reply)
        case "playmusic": grants.append(reply)
        case "play": reply(JellyfinReply(version: "one", stream: "okpjellyfin://film"))
        case "enqueue": reply(JellyfinReply(queued: queue))
        default: reply(JellyfinReply())
        }
    }

    private func node(_ id: String, _ kind: String = "Folder", music: Bool = false) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": id, "kind": kind, "folder": !["Audio", "Movie"].contains(kind)]
        if music { row["collection"] = "music" }
        if kind == "Movie" {
            row["video"] = ["id": id, "title": id, "kind": kind, "duration": 60, "position": 0, "progress": 0,
                            "artwork": false] as [String: Any]
        }
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func connect(_ libraries: JellyfinNode...) {
        roots = libraries
        library.musicSession.decoder = decoder
        library.connect(password: "fixture")
    }

    private func answer(_ reply: JellyfinReply) throws {
        try XCTUnwrap(pending.first)(reply)
        pending.removeFirst()
    }

    private func list(_ nodes: JellyfinNode..., next: Int? = nil) throws {
        try answer(JellyfinReply(entries: nodes, nextOffset: next))
    }

    private func refuse(_ root: String, _ folders: String..., queued: [JellyfinTitle] = []) throws {
        let closed = folders.map { JellyfinClosedFolder(root: root, id: $0) }
        try answer(JellyfinReply(error: denied, accessDenied: true, closed: closed, queued: queued))
    }

    /// Play the first song of an album in a music library.
    private func play(_ album: JellyfinNode, song: String) throws {
        library.playMusic(album, from: nil)
        try list(node(song, "Audio"))
        try XCTUnwrap(grants.last)(JellyfinReply(stream: "okpjellyfin://" + song))
        XCTAssertEqual(library.musicTrack?.id, song)
    }

    func testTheReplyOfTheCoreNamesWhatIsClosed() throws {
        let reply = try JSONDecoder().decode(JellyfinReply.self, from: Data(
            #"{"accessDenied":true,"error":"No","closed":[{"root":"a","id":"b"}],"queued":[]}"#.utf8))
        XCTAssertEqual(reply.closed, [JellyfinClosedFolder(root: "a", id: "b")])
    }

    func testARefusedLibraryLeavesTheOtherOneOnItsPageAndIsAskedForAgain() throws {
        let films = try node("films"), shows = try node("shows")
        connect(films, shows)
        library.openLibrary(shows)
        let top = try XCTUnwrap(library.directory), series = try node("series")
        try list(series)
        top.anchor = series.id
        library.openFolder(series)
        let page = try XCTUnwrap(library.directory)
        try list(node("episode"), next: 36)
        page.anchor = "episode"

        library.openLibrary(films)
        try refuse("films", "films")
        XCTAssertEqual(library.problem, denied)
        XCTAssertNil(library.directory)
        XCTAssertEqual(library.libraries.map(\.id), ["films", "shows"])
        XCTAssertEqual(library.navigator.others.map(\.id), ["films", "shows"])
        XCTAssertEqual(library.playlistProfile, "profile")

        library.openLibrary(shows)
        XCTAssertNil(library.problem, "the message was about the other library")
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(page.anchor, "episode")
        XCTAssertEqual(page.nextOffset, 36)
        XCTAssertTrue(pending.isEmpty)

        library.openLibrary(films)
        XCTAssertEqual(asked.last?["root"] as? String, "films")
        XCTAssertEqual(asked.last?["offset"] as? Int, 0)
        try list(node("film", "Movie"))
        XCTAssertEqual(library.directory?.entries.map(\.id), ["film"])
        XCTAssertNil(library.problem)
    }

    func testALateRefusalLeavesThePageAndTheFilmOnScreen() throws {
        let films = try node("films"), shows = try node("shows"), film = try node("film", "Movie")
        connect(films, shows)
        library.openLibrary(films)
        library.openLibrary(shows)
        let refusal = pending.removeFirst()
        try list(film)
        library.selectVideo(film)
        refusal(JellyfinReply(error: denied, accessDenied: true,
                              closed: [JellyfinClosedFolder(root: "films", id: "films")]))
        XCTAssertTrue(library.directory?.node === shows)
        XCTAssertEqual(library.selection?.id, "film")
        XCTAssertNil(library.problem, "nothing on screen was refused")
        library.openLibrary(films)
        XCTAssertEqual(asked.count, 3)
        XCTAssertEqual(library.directory?.loading, true)
    }

    func testARefusedFolderReturnsToTheFolderAboveIt() throws {
        let shows = try node("shows"), series = try node("series"), other = try node("other")
        connect(shows)
        library.openLibrary(shows)
        let top = library.directory
        try list(series, other)
        library.openFolder(series)
        let film = try node("film", "Movie")
        try list(film, next: 36)
        library.selectVideo(film)
        XCTAssertNotNil(library.selection)
        library.loadMore(try XCTUnwrap(library.directory))
        try refuse("shows", "series")
        XCTAssertNil(library.selection, "it was opened from the refused folder")
        XCTAssertTrue(library.directory === top)
        XCTAssertEqual(top?.entries.map(\.id), ["other"], "the core opens the refused one no more")
        XCTAssertEqual(library.problem, denied)
        library.openFolder(other)
        XCTAssertNil(library.problem)
        XCTAssertEqual(asked.last?["parent"] as? String, "other")
    }

    func testWhatOnlyTheRefusedFolderLedToClosesInAPathOutOfSight() throws {
        let shows = try node("shows"), films = try node("films"), series = try node("series"), season = try node("season")
        connect(shows, films)
        library.openLibrary(shows)
        try list(series)
        library.openFolder(series)
        try list(season)
        library.openFolder(season)
        try list(node("episode"))
        library.openLibrary(films)
        // A phone met the refusal of the series, and the window hears of it with its own.
        try answer(JellyfinReply(error: denied, accessDenied: true, closed: [
            JellyfinClosedFolder(root: "films", id: "films"), JellyfinClosedFolder(root: "shows", id: "series"),
            JellyfinClosedFolder(root: "shows", id: "season"),
        ]))
        library.openLibrary(shows)
        XCTAssertEqual(library.folders.map(\.node.id), ["shows"])
        XCTAssertEqual(library.directory?.entries.map(\.id), [])
    }

    func testMusicOfTheOtherLibraryPlaysOnWithItsPage() throws {
        let studio = try node("studio", music: true), live = try node("live", music: true)
        let album = try node("album", "MusicAlbum")
        connect(studio, live)
        library.openLibrary(studio)
        try list(album)
        library.openAlbum(album)
        let page = library.directory
        try list(node("song", "Audio"))
        library.playMusic(album, from: nil)
        try XCTUnwrap(grants.last)(JellyfinReply(stream: "okpjellyfin://song"))
        XCTAssertEqual(library.musicTrack?.id, "song")

        library.openLibrary(live)
        try refuse("live", "live")
        XCTAssertEqual(library.problem, denied)
        XCTAssertEqual(library.musicTrack?.id, "song")
        XCTAssertEqual(library.musicQueue.map(\.id), ["song"])
        XCTAssertEqual(decoder.stops, 0)
        library.openLibrary(studio)
        XCTAssertTrue(library.directory === page)
        library.playMusic(album, from: nil)
        XCTAssertEqual(grants.count, 2, "its songs are still granted")
    }

    func testMusicOfTheRefusedAlbumEndsAndTheMessageSaysWhy() throws {
        let studio = try node("studio", music: true), films = try node("films")
        let album = try node("album", "MusicAlbum"), other = try node("other", "MusicAlbum")
        connect(studio, films)
        library.openLibrary(studio)
        let grid = library.musicGrid
        try list(album, other)
        try play(album, song: "song")
        library.openLibrary(films)
        try answer(JellyfinReply(error: denied, accessDenied: true, closed: [
            JellyfinClosedFolder(root: "films", id: "films"), JellyfinClosedFolder(root: "studio", id: "album"),
        ]))
        XCTAssertNil(library.musicTrack)
        XCTAssertEqual(decoder.stops, 1)
        XCTAssertEqual(library.problem, denied)
        library.openLibrary(studio)
        XCTAssertTrue(library.musicGrid === grid)
        XCTAssertEqual(grid?.entries.map(\.id), ["other"])
    }

    func testAnAlbumThatIsRefusedOnPlayLeavesTheOneThatPlays() throws {
        let studio = try node("studio", music: true)
        let album = try node("album", "MusicAlbum"), other = try node("other", "MusicAlbum")
        connect(studio)
        library.openLibrary(studio)
        try list(album, other)
        try play(album, song: "song")
        library.playMusic(other, from: nil)
        XCTAssertTrue(library.musicLoading)
        try refuse("studio", "other")
        XCTAssertFalse(library.musicLoading)
        XCTAssertEqual(library.problem, denied)
        XCTAssertEqual(library.musicTrack?.id, "song")
        XCTAssertEqual(decoder.stops, 0)
    }

    func testAnAlbumThatIsAboutToPlayStartsAlthoughTheOldOneIsClosed() throws {
        let studio = try node("studio", music: true), live = try node("live", music: true)
        let old = try node("old", "MusicAlbum"), new = try node("new", "MusicAlbum")
        connect(studio, live)
        library.openLibrary(studio)
        try list(old, next: 36)
        try play(old, song: "song")
        library.loadMore(try XCTUnwrap(library.musicGrid))
        let refusal = pending.removeFirst()
        library.openLibrary(live)
        try list(new)
        library.playMusic(new, from: nil)
        refusal(JellyfinReply(error: denied, accessDenied: true, closed: [
            JellyfinClosedFolder(root: "studio", id: "studio"), JellyfinClosedFolder(root: "studio", id: "old"),
        ]))
        XCTAssertTrue(library.musicLoading)
        try list(node("fresh", "Audio"))
        try XCTUnwrap(grants.last)(JellyfinReply(stream: "okpjellyfin://fresh"))
        XCTAssertEqual(library.musicTrack?.id, "fresh")
        library.dismiss()
        XCTAssertEqual(library.musicTrack?.id, "fresh", "only the old one was closed")
    }

    func testAFilmThatPlaysIsStillTheFilmOfItsLibrary() throws {
        let films = try node("films"), shows = try node("shows"), film = try node("film", "Movie")
        connect(films, shows)
        library.openLibrary(shows)
        try list(film)
        library.selectVideo(film)
        var source: MediaSource?
        library.stopDirectPlay = { XCTFail("the film goes on") }
        library.play(try XCTUnwrap(film.video)) { opened, _ in source = opened }
        XCTAssertEqual(library.playbackTitle(for: try XCTUnwrap(source))?.id, "film")
        library.openLibrary(films)
        try refuse("films", "films")
        XCTAssertEqual(library.playbackTitle(for: source)?.id, "film")
    }

    func testTheMessageLeavesWithTheNextFilmThatIsChosen() throws {
        let shows = try node("shows"), series = try node("series"), film = try node("film", "Movie")
        connect(shows)
        library.openLibrary(shows)
        try list(series, film)
        library.openFolder(series)
        try refuse("shows", "series")
        XCTAssertEqual(library.problem, denied)
        library.selectVideo(film)
        XCTAssertEqual(library.selection?.id, "film")
        XCTAssertNil(library.problem)
    }

    func testTheMessageLeavesWithTheNextAlbumThatIsPlayed() throws {
        let studio = try node("studio", music: true)
        let album = try node("album", "MusicAlbum"), other = try node("other", "MusicAlbum")
        connect(studio)
        library.openLibrary(studio)
        try list(album, other)
        library.openAlbum(album)
        try refuse("studio", "album")
        XCTAssertEqual(library.problem, denied)
        library.playMusic(other, from: nil)
        XCTAssertNil(library.problem)
    }

    func testTheMessageLeavesWithTheListThatPlays() throws {
        let mixed = try node("mixed"), one = try node("one"), two = try node("two"), song = try node("song", "Audio")
        connect(mixed)
        library.openLibrary(mixed)
        let page = try XCTUnwrap(library.directory)
        try list(song, one, two)
        library.openFolder(one)
        try refuse("mixed", "one")
        XCTAssertEqual(library.problem, denied)
        library.playTracks(in: page, from: song)
        XCTAssertNil(library.problem)
        try XCTUnwrap(grants.last)(JellyfinReply(stream: "okpjellyfin://song"))
        library.openFolder(two)
        try refuse("mixed", "two")
        XCTAssertEqual(library.problem, denied)
        library.openAlbum(mixed) // Show Album
        XCTAssertTrue(library.directory === page)
        XCTAssertNil(library.problem)
    }

    /// `old` plays, its library is refused, and `new` of another one is about to play.
    private func startNewWhileOldIsClosed() throws {
        let studio = try node("studio", music: true), live = try node("live", music: true)
        let old = try node("old", "MusicAlbum"), new = try node("new", "MusicAlbum")
        connect(studio, live)
        library.openLibrary(studio)
        try list(old, next: 36)
        try play(old, song: "song")
        library.loadMore(try XCTUnwrap(library.musicGrid))
        let refusal = pending.removeFirst()
        library.openLibrary(live)
        try list(new)
        library.playMusic(new, from: nil)
        refusal(JellyfinReply(error: denied, accessDenied: true, closed: [
            JellyfinClosedFolder(root: "studio", id: "studio"), JellyfinClosedFolder(root: "studio", id: "old"),
        ]))
        XCTAssertEqual(library.musicTrack?.id, "song")
    }

    func testAClosedAlbumEndsWhenTheSongsOfTheNextOneDoNotCome() throws {
        try startNewWhileOldIsClosed()
        try answer(JellyfinReply(error: "Offline"))
        XCTAssertNil(library.musicTrack)
        XCTAssertEqual(decoder.stops, 1)
        XCTAssertEqual(library.musicError, "Offline")
    }

    func testAClosedAlbumEndsWhenTheNextSongDoesNotOpen() throws {
        try startNewWhileOldIsClosed()
        try list(node("fresh", "Audio"))
        XCTAssertEqual(library.musicTrack?.id, "song")
        try XCTUnwrap(grants.last)(JellyfinReply(error: "No such song"))
        XCTAssertNil(library.musicTrack)
        XCTAssertEqual(library.musicError, "No such song")
    }

    func testAClosedAlbumEndsWhenTheNextStartIsCancelledOrRefused() throws {
        try startNewWhileOldIsClosed()
        library.dismiss()
        XCTAssertNil(library.musicTrack)
        XCTAssertEqual(library.musicError, denied)
        let live = try XCTUnwrap(library.libraries.last), new = try XCTUnwrap(library.musicGrid?.entries.first)
        try answer(JellyfinReply(error: "Offline")) // of the start that was cancelled
        try play(new, song: "fresh")
        XCTAssertTrue(library.musicSession.root?.node === live)
        library.dismiss()
        XCTAssertEqual(library.musicTrack?.id, "fresh", "nothing of it is closed")
    }

    func testAClosedAlbumEndsWithARefusalOfTheNextOne() throws {
        try startNewWhileOldIsClosed()
        try refuse("live", "new")
        XCTAssertNil(library.musicTrack)
        XCTAssertFalse(library.musicLoading)
        XCTAssertEqual(library.problem, denied)
    }

    func testARowThatLeavesThePageOnScreenIsNotSilent() throws {
        let shows = try node("shows"), series = try node("series"), other = try node("other")
        connect(shows)
        library.openLibrary(shows)
        try list(series, other)
        library.openFolder(series)
        library.backToParent()
        try refuse("shows", "series")
        XCTAssertEqual(library.directory?.entries.map(\.id), ["other"])
        XCTAssertEqual(library.problem, denied)
    }

    func testARowThatLeavesThePageOfAPlayingListIsNotSilent() throws {
        let mixed = try node("mixed"), one = try node("one")
        connect(mixed)
        library.openLibrary(mixed)
        let page = try XCTUnwrap(library.directory)
        try list(node("song", "Audio"), one)
        library.playTracks(in: page, from: nil)
        try XCTUnwrap(grants.last)(JellyfinReply(stream: "okpjellyfin://song"))
        library.openFolder(one)
        library.backToParent()
        try refuse("mixed", "one")
        XCTAssertEqual(page.entries.map(\.id), ["song"])
        XCTAssertEqual(library.problem, denied)
        XCTAssertEqual(library.musicTrack?.id, "song")
    }

    func testAListKeepsItsPlaceWhenItsFirstVisibleRowIsRefused() throws {
        let shows = try node("shows")
        connect(shows)
        library.openLibrary(shows)
        let page = try XCTUnwrap(library.directory)
        let rows = try ["x1", "y1", "x2", "y2", "y3"].map { try node($0) }
        try answer(JellyfinReply(entries: rows))
        func refuseRow(_ index: Int) throws {
            library.openFolder(rows[index])
            try refuse("shows", rows[index].id)
        }
        page.filter = "x"
        page.anchor = "x1"
        page.filteredAnchor = "x1"
        try refuseRow(0)
        XCTAssertEqual(page.anchor, "y1")
        XCTAssertEqual(page.filteredAnchor, "x2", "the row beside it that the filter shows")
        page.anchor = "y3"
        try refuseRow(4)
        XCTAssertEqual(page.anchor, "y2", "there is none after it")
        try refuseRow(1)
        XCTAssertEqual(page.anchor, "y2")
        XCTAssertEqual(page.filteredAnchor, "x2")
    }

    func testAPlayingListStaysWhenOnlyOneOfItsFoldersIsRefused() throws {
        let shows = try node("shows"), folder = try node("folder"), songs = try node("songs", "Playlist")
        connect(shows)
        library.openLibrary(shows)
        try list(folder)
        library.openFolder(folder)
        let above = try XCTUnwrap(library.directory)
        try list(songs, next: 36)
        library.openFolder(songs)
        let page = try XCTUnwrap(library.directory)
        try list(node("song", "Audio"))
        library.playTracks(in: page, from: nil)
        try XCTUnwrap(grants.last)(JellyfinReply(stream: "okpjellyfin://song"))
        library.backToParent()
        library.loadMore(above)
        // Another folder lists it as well, so the core has not closed it.
        try refuse("shows", "folder")
        XCTAssertEqual(library.musicTrack?.id, "song")
        library.openAlbum(songs)
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(library.folders.map(\.node.id), ["shows", "songs"])
        library.playMusic(songs, from: nil)
        XCTAssertEqual(grants.count, 2, "its songs are still granted")
    }

    func testOnlyWhatTheCoreTakesOutLeavesTheQueue() throws {
        let films = try node("films"), shows = try node("shows")
        let kept = try node("kept", "Movie"), gone = try node("gone", "Movie")
        connect(films, shows)
        library.openLibrary(shows)
        try list(kept, gone)
        queue = [kept, gone].compactMap(\.video)
        library.queueNext(try XCTUnwrap(kept.video))
        XCTAssertEqual(library.queued.map(\.id), ["kept", "gone"])
        library.openLibrary(films)
        try refuse("films", "films", queued: [XCTUnwrap(kept.video)])
        XCTAssertEqual(library.queued.map(\.id), ["kept"])
    }

    func testAnOrdinaryErrorClosesNothing() throws {
        let films = try node("films"), shows = try node("shows")
        connect(films, shows)
        library.openLibrary(shows)
        let page = library.directory
        try list(node("series"))
        library.openLibrary(films)
        // The account may not watch at this hour: an error without a refusal.
        try answer(JellyfinReply(error: "This account is closed now."))
        XCTAssertEqual(library.directory?.node.id, "films")
        XCTAssertEqual(library.directory?.error, "This account is closed now.")
        XCTAssertEqual(library.user, "Viewer")
        library.loadMore(try XCTUnwrap(library.directory))
        XCTAssertEqual(pending.count, 1)
        library.openLibrary(shows)
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(page?.entries.map(\.id), ["series"])
    }

    func testAnExpiredSignInStillClosesEverything() throws {
        let films = try node("films"), studio = try node("studio", music: true), album = try node("album", "MusicAlbum")
        connect(films, studio)
        library.openLibrary(studio)
        try list(album)
        try play(album, song: "song")
        library.openLibrary(films)
        try answer(JellyfinReply(error: "Sign in again.", expired: true))
        XCTAssertNil(library.user)
        XCTAssertTrue(library.libraries.isEmpty && library.folders.isEmpty)
        XCTAssertNil(library.musicTrack)
        XCTAssertNil(library.playlistProfile)
        XCTAssertEqual(library.problem, "Sign in again.")
    }
}
