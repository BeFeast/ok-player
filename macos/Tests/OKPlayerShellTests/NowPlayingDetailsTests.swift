import AppKit
import MediaPlayer
import XCTest
@testable import OKPlayerShell

final class NowPlayingDetailsTests: XCTestCase {
    private let center = RecordingNowPlayingCenter()
    private var system: SystemIntegration!
    private var library: JellyfinLibrary!
    private var covers: [([String], (JellyfinReply) -> Void)] = []
    private var thumbnails: [(JellyfinReply) -> Void] = []

    override func setUp() {
        super.setUp()
        _ = NSApplication.shared
        let titles = [
            JellyfinTitle(id: "Film", title: "Film", kind: "Movie", series: nil, overview: nil, year: 1980, season: nil,
                          episode: nil, duration: 300, position: 0, progress: 0, artwork: true, backdrop: true),
            JellyfinTitle(id: "Pilot", title: "Pilot", kind: "Episode", series: "Harbour", overview: nil, year: 2020,
                          season: 1, episode: 2, duration: 300, position: 0, progress: 0, artwork: true, backdrop: true),
        ]
        library = JellyfinLibrary { [weak self] request, reply in
            let id = request["id"] as? String ?? ""
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, playlistProfile: "fixture"))
            case "history": reply(JellyfinReply(items: []))
            case "resume": reply(JellyfinReply(items: titles))
            case "play": reply(JellyfinReply(stream: "okpjellyfin://\(id)/Jellyfin.mkv"))
            case "artworks": self?.covers.append((request["ids"] as? [String] ?? [], reply))
            case "videothumbnail": self?.thumbnails.append(reply)
            default: break
            }
        }
        system = SystemIntegration(session: { _ in .noOp }, open: { _ in }, nowPlayingCenter: center,
                                   remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                   recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
        system.library = library
        library.musicSession.onTransportChange = { [weak self] in self?.system.refreshTransport() }
        library.playbackThumbnailChanged = { [weak self] source, image in
            self?.system.setStreamArtwork(image, for: source)
        }
        system.start()
        library.connect(password: "fictional")
    }

    override func tearDown() {
        system.shutdown()
        super.tearDown()
    }

    private var shown: [String: Any] { center.last?.info ?? [:] }
    private var artist: String? { shown[MPMediaItemPropertyArtist] as? String }
    private var album: String? { shown[MPMediaItemPropertyAlbumTitle] as? String }
    private var cover: CGSize? { (shown[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork)?.bounds.size }

    private func picture(_ width: Int, _ height: Int) throws -> Data {
        let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
            bytesPerRow: 0, bitsPerPixel: 0))
        return try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
    }

    private func node(_ json: String) throws -> JellyfinNode {
        try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8))
    }

    func testAlbumSongShowsArtistAlbumAndCoverThroughPauseNextAndPrivacy() throws {
        // One picture request runs at a time: finish the home shelf's first.
        covers.removeFirst().1(JellyfinReply(images: [:]))
        let record = try node(#"{"id":"record","title":"Night Harbour","kind":"MusicAlbum","folder":true,"artists":["Ana"],"artwork":true,"artworkTag":"v1"}"#)
        let first = try node(#"{"id":"1","title":"Tide","kind":"Audio","folder":false,"duration":42,"artists":["Ana","Zed"]}"#)
        let second = try node(#"{"id":"2","title":"Pier","kind":"Audio","folder":false,"duration":42}"#)
        let page = JellyfinDirectory(record)
        page.entries = [first, second]
        let music = library.musicSession
        music.playing = page
        music.root = page
        music.track = first
        XCTAssertEqual(shown[MPMediaItemPropertyTitle] as? String, "Tide")
        XCTAssertEqual(artist, "Ana, Zed")
        XCTAssertEqual(album, "Night Harbour")
        XCTAssertNil(cover)
        XCTAssertEqual(covers.map { $0.0 }, [["record"]])
        covers.first?.1(JellyfinReply(images: ["record": try picture(60, 60)]))
        XCTAssertEqual(cover, CGSize(width: 60, height: 60))
        music.paused = true
        XCTAssertEqual(center.last?.playbackState, .paused)
        XCTAssertEqual(artist, "Ana, Zed")
        XCTAssertEqual(cover, CGSize(width: 60, height: 60))
        music.paused = false
        music.track = second
        XCTAssertEqual(shown[MPMediaItemPropertyTitle] as? String, "Pier")
        XCTAssertEqual(artist, "Ana")
        XCTAssertEqual(cover, CGSize(width: 60, height: 60))
        system.privateSession = true
        system.refreshTransport()
        XCTAssertEqual(shown[MPMediaItemPropertyTitle] as? String, "OK Player")
        XCTAssertNil(artist)
        XCTAssertNil(album)
        XCTAssertNil(cover)
    }

    private func open(_ id: String) throws -> SessionSnapshot {
        let item = try XCTUnwrap(library.items.first { $0.id == id })
        var source: MediaSource?
        library.selection = item
        library.play(item) { opened, _ in source = opened }
        let snapshot = Snapshots.media(.playing, path: try XCTUnwrap(source).location, kind: .url, title: id)
        follow(snapshot)
        return snapshot
    }

    /// The order the app uses for one batch.
    private func follow(_ snapshot: SessionSnapshot) {
        system.update(snapshot)
        library.updatePlaybackThumbnail(snapshot, guestQueue: false)
        system.setDetails(library.nowPlayingDetails(for: snapshot.source), for: snapshot.source)
    }

    func testFilmAndEpisodeShowTheirPictureAndTheNextVideoInheritsNeither() throws {
        _ = try open("Film")
        XCTAssertEqual(artist, "1980")
        thumbnails.last?(JellyfinReply(images: ["Film": try picture(320, 180)]))
        XCTAssertEqual(cover, CGSize(width: 320, height: 180))
        let episode = try open("Pilot")
        XCTAssertEqual(artist, "Harbour · S1 E2")
        XCTAssertNil(cover)
        thumbnails.last?(JellyfinReply(images: ["Pilot": try picture(160, 90)]))
        XCTAssertEqual(cover, CGSize(width: 160, height: 90))
        follow(episode)
        XCTAssertEqual(cover, CGSize(width: 160, height: 90))
        follow(Snapshots.media(.playing, path: "https://youtu.be/fixture0001", kind: .url, title: "Winter"))
        XCTAssertNil(artist)
        XCTAssertNil(cover)
    }

    func testYouTubeChannelArrivesLateAndNeverComesFromAnotherVideo() {
        var now = 0.0
        var asked = 0
        let lookup = YouTubeChannelLookup { now }
        var video = Snapshots.media(.playing, path: "https://youtu.be/fixture0001", kind: .url, title: "Winter")
        var page: MediaInfoSheet.VideoPage?
        func channel() -> String? { lookup.channel(for: video) { asked += 1; return page } }
        XCTAssertNil(channel())
        XCTAssertNil(channel())
        XCTAssertEqual(asked, 1)
        now = 1
        page = .init(pageUrl: "https://www.youtube.com/watch?v=fixture0002", channel: "Other")
        XCTAssertNil(channel())
        now = 2
        page = .init(pageUrl: "https://www.youtube.com/watch?v=fixture0001", channel: "Harbour TV")
        XCTAssertEqual(channel(), "Harbour TV")
        now = 3
        XCTAssertEqual(channel(), "Harbour TV")
        XCTAssertEqual(asked, 3)
        system.update(video)
        system.setDetails(NowPlayingDetails(artist: channel()), for: video.source)
        XCTAssertEqual(artist, "Harbour TV")
        video.source = MediaSource(kind: .url, location: "https://youtu.be/fixture0002")
        XCTAssertNil(channel())
        system.update(video)
        XCTAssertNil(artist)
    }
}
