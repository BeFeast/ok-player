import SwiftUI
import XCTest
@testable import OKPlayerShell

/// The Library is a room with one screen: what the pointer comes to is shown there, and a click opens it.
final class CinemaTests: XCTestCase {
    private func film(_ id: String, position: Double = 0) -> JellyfinTitle {
        JellyfinTitle(id: id, title: id, kind: "Movie", series: nil, overview: nil, year: 1999, season: nil,
                      episode: nil, duration: 6000, position: position, progress: position / 6000, artwork: false)
    }

    private func node(_ json: String) throws -> JellyfinNode {
        try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8))
    }

    private func library(_ films: [JellyfinTitle], sent: @escaping ([String: Any]) -> Void = { _ in }) throws -> JellyfinLibrary {
        let page = try JSONDecoder().decode(JellyfinReply.self, from: Data(#"""
        {"details":{"key":"page","cast":[],"crew":[],"links":[],"chapters":[]},"multiple":false,
         "versions":[{"id":"file","revision":"r1","label":"MKV",
                      "audio":[{"index":1,"label":"English"},{"index":2,"label":"Russian","sound":"AAC · Stereo"}],
                      "subtitles":[{"index":5,"label":"English"}],
                      "facts":[{"name":"Video","value":"3840 × 2160 · HEVC · HDR10"},
                               {"name":"Audio","value":"Dolby TrueHD · 7.1"}]}]}
        """#.utf8))
        let library = JellyfinLibrary { request, reply in
            sent(request)
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply())
            case "resume": reply(JellyfinReply(items: films))
            case "details": reply(page)
            case "play": reply(JellyfinReply(stream: "okpjellyfin://nonce/Jellyfin.mkv", canResume: false))
            default: break
            }
        }
        library.connect(password: "fixture")
        return library
    }

    func testThePointerShowsAFilmAndOnlyAClickOpensIt() throws {
        let films = [film("one"), film("two"), film("three")]
        let library = try library(films)
        library.glance(films[0])
        XCTAssertEqual(library.selection?.id, "one")
        XCTAssertFalse(library.isOpen)
        library.glance(films[1])
        XCTAssertEqual(library.selection?.id, "two", "the next one takes its place")
        library.selection = films[1]
        XCTAssertTrue(library.isOpen)
        library.glance(films[2])
        XCTAssertEqual(library.selection?.id, "two", "what is opened stays while the pointer goes on")
        library.selection = films[2]
        XCTAssertEqual(library.selection?.id, "three")
        XCTAssertTrue(library.isOpen)
    }

    func testTheTracksChosenBesideTheScreenPlayWithoutOpeningAPage() throws {
        let films = [film("one")]
        var played: [String: Any]?
        let library = try library(films) { if $0["action"] as? String == "play" { played = $0 } }
        library.glance(films[0])
        library.loadDetails(films[0])
        XCTAssertEqual(library.chosen?.facts?.map(\.value), ["3840 × 2160 · HEVC · HDR10", "Dolby TrueHD · 7.1"])
        library.audioIndex = 2
        library.subtitleIndex = 5
        XCTAssertEqual(library.chosen?.told(withSound: library.audioIndex).last?.value, "AAC · Stereo",
                       "the line for the sound tells of the one that was chosen")
        var source: MediaSource?
        library.play(films[0]) { opened, _ in source = opened }
        XCTAssertNotNil(source)
        XCTAssertEqual(played?["version"] as? String, "file")
        let selection = try XCTUnwrap(played?["selection"] as? [String: Any])
        XCTAssertEqual(selection["revision"] as? String, "r1")
        XCTAssertEqual(selection["audio"] as? Int, 2)
        XCTAssertEqual(selection["subtitle"] as? Int, 5)
        XCTAssertFalse(library.isOpen)
    }

    func testAnEpisodeHasTracksToChooseToo() throws {
        let episode = JellyfinTitle(id: "e", title: "Pilot", kind: "Episode", series: "Show", overview: nil, year: nil,
                                    season: 1, episode: 1, duration: 1800, position: 0, progress: 0, artwork: false)
        let library = try library([episode])
        library.glance(episode)
        library.loadDetails(episode)
        XCTAssertEqual(library.chosen?.audio?.count, 2)
    }

    func testFilmsStandByTheTimeTheyTake() throws {
        let root = try node(#"{"id":"m","title":"Movies","kind":"CollectionFolder","collection":"movies","folder":true}"#)
        let entries = try [("long", 9000, 0), ("short", 5400, 0), ("begun", 7000, 3400)].map { id, length, place in
            try node("""
            {"id":"\(id)","title":"\(id)","kind":"Movie","folder":false,"video":{"id":"\(id)","title":"\(id)","kind":"Movie",
             "duration":\(length),"position":\(place),"progress":0,"artwork":false}}
            """)
        }
        let shelves = try XCTUnwrap(CinemaShelves.library(root, entries: entries, continuing: [], next: [], isPrivate: false))
        XCTAssertEqual(shelves.map(\.title), ["Finish what you started", "Under 1 h 45 min", "A long evening"])
        XCTAssertEqual(shelves.map { $0.rows.map(\.id) }, [["begun"], ["short"], ["long"]])
        XCTAssertTrue(shelves[0].rows[0].node === entries[2], "a row keeps the entry of its list")
        let folder = try node(#"{"id":"f","title":"Clips","kind":"CollectionFolder","collection":"homevideos","folder":true}"#)
        XCTAssertNil(CinemaShelves.library(folder, entries: entries, continuing: [], next: [], isPrivate: false))
    }

    /// The list of shows was drawn once more on its way out, as a plain list, and put its first row on the
    /// screen of the films.
    func testALibraryKeepsItsShelvesWhileTheNextOneOpens() throws {
        let shows = try node(#"{"id":"t","title":"TV","kind":"CollectionFolder","collection":"tvshows","folder":true}"#)
        let films = try node(#"{"id":"m","title":"Movies","kind":"CollectionFolder","collection":"movies","folder":true}"#)
        let series = try node(#"{"id":"s","title":"A Show","kind":"Series","folder":true}"#)
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [shows, films]))
            case "children": reply(JellyfinReply(entries: request["root"] as? String == "t" ? [series] : []))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.connect(password: "fixture")
        library.openLibrary(shows)
        let page = try XCTUnwrap(library.directory)
        XCTAssertEqual(CinemaShelves.list(library, page: page, entries: page.entries).map(\.title), ["All shows"])
        library.openLibrary(films)
        XCTAssertEqual(CinemaShelves.list(library, page: page, entries: page.entries).map(\.title), ["All shows"])
    }

    func testWhatAllSongsShareIsSaidOnce() throws {
        let songs = try ["44.1 kHz", "96 kHz"].map { rate in
            try node("""
            {"id":"\(rate)","title":"Song","kind":"Audio","folder":false,
             "facts":[{"name":"Format","value":"FLAC"},{"name":"Sample rate","value":"\(rate)"}]}
            """)
        }
        XCTAssertEqual(MediaFact.common(songs), [MediaFact(name: "Format", value: "FLAC")])
        XCTAssertEqual(MediaFact.common([]), [])
    }

    func testTheLookOfMusicAndTheOrderStay() throws {
        let name = "CinemaTests." + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let first = CinemaModel(defaults: defaults)
        XCTAssertEqual(first.music, .cinema)
        XCTAssertTrue(first.byLength)
        first.music = .collection
        first.byLength = false
        first.reset()
        let second = CinemaModel(defaults: defaults)
        XCTAssertEqual(second.music, .collection)
        XCTAssertFalse(second.byLength)
    }

    func testTheScreenAndTheListNeverCoverEachOther() {
        for page in [CinemaLayout.Page.overview, .library, .title] {
            for size in [CGSize(width: 420, height: 560), CGSize(width: 760, height: 560), CGSize(width: 1250, height: 800),
                         CGSize(width: 2200, height: 1300)] {
                for aspect: CGFloat in [0.66, 1, 1.78, 2.39] {
                    for folded in [false, true] {
                        let layout = CinemaLayout(size: size, page: page, aspect: aspect, folded: folded)
                        let what = "\(page) \(size) \(aspect) \(folded)"
                        XCTAssertFalse(layout.screen.insetBy(dx: 1, dy: 1).intersects(layout.list), what)
                        XCTAssertTrue(CGRect(origin: .zero, size: size).insetBy(dx: -1, dy: -1).contains(layout.screen), what)
                        XCTAssertGreaterThan(layout.list.height, 60, what)
                        if let details = layout.details { XCTAssertGreaterThan(details.width, 150, what) }
                    }
                }
            }
        }
    }

    func testTheWallsTakeTheColourOfThePicture() {
        let grey = CinemaLight.mean(of: [128, 128, 128, 255])
        XCTAssertEqual(grey.chroma, 0, accuracy: 0.001)
        let blue = CinemaLight.mean(of: [0, 0, 255, 255])
        XCTAssertEqual(blue.hue, 264, accuracy: 1)
        XCTAssertEqual(blue.chroma, 0.313, accuracy: 0.01)
        let back = CinemaLight.rgb(blue.lightness, blue.chroma, blue.hue)
        XCTAssertEqual(back.2, 1, accuracy: 0.01)
        XCTAssertEqual(back.0, 0, accuracy: 0.03)
    }
}
