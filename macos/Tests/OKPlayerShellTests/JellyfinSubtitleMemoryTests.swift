import Foundation
import XCTest
@testable import OKPlayerShell

/// The subtitles of a Jellyfin film from one opening to the next, over scripted snapshots.
@MainActor
final class JellyfinSubtitleMemoryTests: XCTestCase {
    private let hebrew = JellyfinSubtitleTrack(index: 4, language: "heb")
    private let russian = JellyfinSubtitleTrack(index: 7, language: "rus")
    private var memory = JellyfinSubtitleMemory()
    private var film: String? = "film"
    private var preferred: String?
    private var opened = 0
    private var snapshot = SessionSnapshot()
    private var sidecars: [JellyfinSubtitleTrack] = []
    private var sent: [Command] = []

    private var selected: Int64? { snapshot.tracks.first { $0.kind == .subtitle && $0.selected }?.id }

    /// The player does what it is told, as the session would.
    private func look() {
        for _ in 0..<2 {
            memory.observe(.init(snapshot: snapshot, selected: selected, sidecars: sidecars, film: film, preferred: preferred)) {
                sent.append($0)
                switch $0 {
                case .selectTrack(.subtitle, let id): pick(id)
                case .setSubtitleDelay(let seconds): snapshot.subtitleDelay = seconds
                default: XCTFail("\($0)")
                }
                return true
            }
        }
    }

    private func pick(_ id: Int64?) {
        for index in snapshot.tracks.indices { snapshot.tracks[index].selected = snapshot.tracks[index].id == id }
    }

    private func choose(_ id: Int64?) {
        memory.viewerChose()
        pick(id)
        look()
    }

    /// A new address every time. `embedded` are the file's own languages, the first one selected.
    private func open(embedded: [String] = []) {
        opened += 1
        sent = []
        sidecars = []
        snapshot = SessionSnapshot(status: .playing, source: MediaSource(kind: .url, location: "okpjellyfin://\(opened)/Film.mkv"))
        snapshot.tracks = embedded.enumerated().map {
            Track(id: Int64($0.offset + 1), kind: .subtitle, selected: $0.offset == 0, external: false, default: false, title: nil, lang: $0.element)
        }
        look()
    }

    private func arrive(_ track: JellyfinSubtitleTrack) {
        sidecars.append(track)
        snapshot.tracks.append(Track(id: Int64(snapshot.tracks.count + 1), kind: .subtitle, selected: false, external: true,
                                     default: false, title: "Jellyfin", lang: track.language))
        look()
    }

    func testAChosenServerTrackComesBackWhenItHasArrived() {
        open()
        arrive(hebrew)
        arrive(russian)
        XCTAssertNil(selected, "nothing is chosen for the viewer")
        choose(2)
        open()
        arrive(hebrew)
        XCTAssertNil(selected, "the other language does not take its place")
        arrive(russian)
        XCTAssertEqual(selected, 2)
        XCTAssertEqual(sent, [.selectTrack(kind: .subtitle, id: 2)])
        film = "another"
        open()
        arrive(hebrew)
        arrive(russian)
        XCTAssertNil(selected)
    }

    func testOffIsStrongerThanThePreferredLanguageAndTheFilesOwnTrack() {
        preferred = "ru,rus"
        open()
        arrive(hebrew)
        arrive(russian)
        XCTAssertEqual(selected, 2, "as with a local file")
        choose(nil)
        open(embedded: ["eng"])
        arrive(russian)
        XCTAssertNil(selected)
    }

    func testOffAndAChoiceMadeWhileTracksArriveStay() {
        preferred = "ru,rus"
        open()
        arrive(hebrew)
        choose(nil)
        arrive(russian)
        XCTAssertNil(selected)
        film = "second"
        open()
        arrive(hebrew)
        choose(1)
        arrive(russian)
        XCTAssertEqual(selected, 1)
    }

    func testThePreferredLanguageLeavesASubtitleThatIsOn() {
        preferred = "ru,rus"
        open(embedded: ["eng"])
        arrive(russian)
        XCTAssertEqual(selected, 1)
        XCTAssertEqual(sent, [])
        XCTAssertNil(memory.choice(for: "film"), "what the player chose is no choice of the viewer")
    }

    func testAnEmbeddedTrackComesBackOnlyInTheSameFile() {
        open(embedded: ["eng", "rus"])
        choose(2)
        open(embedded: ["eng", "rus"])
        XCTAssertEqual(selected, 2)
        open(embedded: ["eng", "fre"])
        XCTAssertEqual(selected, 1)
    }

    func testTheDelayComesBackAndCanBeTakenAway() {
        open()
        snapshot.subtitleDelay = -2.4
        look()
        open()
        XCTAssertEqual(snapshot.subtitleDelay, -2.4)
        XCTAssertNil(selected)
        snapshot.subtitleDelay = 0
        look()
        open()
        XCTAssertEqual(snapshot.subtitleDelay, 0)
        XCTAssertEqual(sent, [])
    }

    func testNothingOfAPrivateSessionIsKept() {
        film = nil
        open()
        arrive(russian)
        choose(1)
        snapshot.subtitleDelay = 1
        look()
        film = "film" // the private session ends while the film goes on
        look()
        XCTAssertNil(memory.choice(for: "film"))
        open()
        arrive(russian)
        choose(1)
        film = nil
        choose(nil)
        film = "film"
        look()
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 7, language: "rus"))
    }

    func testAFileAddedByHandIsNotTakenForAServerTrack() {
        open()
        arrive(russian)
        choose(1)
        snapshot.tracks.append(Track(id: 2, kind: .subtitle, selected: false, external: true, default: false, title: "mine.srt", lang: "rus"))
        choose(2)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 7, language: "rus"))
        open()
        snapshot.tracks.append(Track(id: 1, kind: .subtitle, selected: false, external: true, default: false, title: "mine.srt", lang: "rus"))
        arrive(russian)
        XCTAssertEqual(selected, 2, "the server's track, not the file that came first")
    }

    func testATrackThePlayerCouldNotReadIsNotReplacedByTheNextOne() {
        open()
        arrive(hebrew)
        choose(1)
        open()
        sidecars = [hebrew]
        arrive(russian) // the only one the player has
        XCTAssertNil(selected)
    }

    func testChoicesAreOnDiskWithoutTheFilmAndGoWithTheHistory() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: folder) }
        let file = folder.appendingPathComponent("data/choices.json")
        memory.file = file
        film = JellyfinSubtitleMemory.digest(item: "26d0a6ed", version: nil)
        XCTAssertNotEqual(film, JellyfinSubtitleMemory.digest(item: "26d0a6ed", version: "4K"))
        open()
        arrive(russian)
        choose(1)
        XCTAssertFalse(String(decoding: try Data(contentsOf: file), as: UTF8.self).contains("26d0a6ed"))
        XCTAssertEqual(try FileManager.default.attributesOfItem(atPath: file.path)[.posixPermissions] as? Int, 0o600)
        memory = JellyfinSubtitleMemory()
        memory.file = file
        open()
        arrive(russian)
        XCTAssertEqual(selected, 1, "after a restart")
        memory.clear()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        choose(nil)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path), "the open film is kept when it is opened anew")
        open()
        arrive(russian)
        XCTAssertNil(selected)
        choose(1)
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
    }

    func testTheOldestChoicesMakeRoom() {
        for number in 0...JellyfinSubtitleMemory.limit {
            film = "\(number)"
            open()
            choose(nil)
        }
        XCTAssertNil(memory.choice(for: "0"))
        XCTAssertNotNil(memory.choice(for: "1"))
        XCTAssertNotNil(memory.choice(for: "\(JellyfinSubtitleMemory.limit)"))
    }

    func testGetSubtitlesBeginsWithThePreferredLanguage() {
        for (setting, code) in [("ru,rus", "rus"), ("he,heb", "heb"), ("fr,fre,fra", "fre"), ("de,ger,deu", "ger"),
                                ("RUS", "rus"), ("en,eng", "eng"), ("uk,ukr", "eng"), ("", "eng")] {
            XCTAssertEqual(SubtitleServicesModel.language(preferred: setting), code, setting)
        }
        XCTAssertEqual(SubtitleServicesModel.language(preferred: nil), "eng")
    }
}
