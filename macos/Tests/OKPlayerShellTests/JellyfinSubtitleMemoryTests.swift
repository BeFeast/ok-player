import Foundation
import XCTest
@testable import OKPlayerShell

/// The subtitles of a Jellyfin film from one opening to the next, over a player that answers when
/// the test says so.
@MainActor
final class JellyfinSubtitleMemoryTests: XCTestCase {
    private var memory = JellyfinSubtitleMemory()
    /// nil in a private session.
    private var film: String? = "film"
    /// The account of the film is known.
    private var account = true
    /// The number of the opening, when one address opens twice.
    private var turn: UInt64 = 0
    /// The session brought the track on from the row before.
    private var carried = false
    /// The number of the queue, as the session counts them.
    private var run: UInt64 = 0
    private var preferred: String?
    private var opened = 0
    private var snapshot = SessionSnapshot()
    private var sidecars: [JellyfinSubtitleFile] = []
    /// The files of the player's external tracks.
    private var files: [Int64: String] = [:]
    private var delay = 0.0
    /// What the open film says of its subtitles.
    private var listing: JellyfinSubtitleReply? = JellyfinSubtitleReply(tracks: [])
    private var failed: Set<Int32> = []
    private var loads = true
    private var sent: [Command] = []
    /// What the player was told and has not done yet.
    private var waiting: [Command] = []
    private var answersAtOnce = true
    /// The server's own list, in its order.
    private var server = [JellyfinSubtitleTrack(index: 4, language: "heb"), JellyfinSubtitleTrack(index: 7, language: "rus")]
    private var hebrew: JellyfinSubtitleFile!
    private var russian: JellyfinSubtitleFile!

    override func setUp() async throws {
        hebrew = try await server(4, "heb")
        russian = try await server(7, "rus")
    }

    private func server(_ index: Int32, _ language: String) async throws -> JellyfinSubtitleFile {
        let file = await JellyfinSubtitleFile.write("1\n", for: .init(index: index, language: language))
        return try XCTUnwrap(file)
    }

    /// What the session says before the snapshot has it.
    private var early: Int64?
    private var selected: Int64? { early ?? snapshot.tracks.first { $0.kind == .subtitle && $0.selected }?.id }
    private var now: JellyfinSubtitleMemory.Playing {
        .init(snapshot: snapshot, opening: turn, selected: selected, selectedFile: selected.flatMap { files[$0] }, sidecars: sidecars,
              listing: listing, loads: loads, failed: failed, carried: carried, run: run, delay: delay, film: account ? film.map { .film($0) } ?? .nobody : .unknown, preferred: preferred)
    }

    private func send(_ command: Command) -> Bool {
        var command = command
        // What it does to the player.
        if case .subtitles(.restore(let id, let path, _)) = command {
            if let path, !files.values.contains(path) { return false }
            command = path.map { .addSubtitle(path: $0) } ?? .selectTrack(kind: .subtitle, id: id)
        }
        sent.append(command)
        tell(command)
        return true
    }

    private func tell(_ command: Command) {
        if case .setSubtitleDelay(let seconds) = command { delay = seconds }
        waiting.append(command)
        if answersAtOnce { answer() }
    }

    /// The player does what it was told.
    private func answer() {
        for command in waiting {
            switch command {
            case .selectTrack(.subtitle, let id): pick(id)
            case .setSubtitleDelay(let seconds): snapshot.subtitleDelay = seconds
            case .addSubtitle(let path):
                if !files.values.contains(path) { add(path, title: "added", language: nil) }
                pick(files.first { $0.value == path }?.key)
            default: XCTFail("\(command)")
            }
        }
        waiting = []
    }

    private func look() { for _ in 0..<2 { memory.observe(now, send: send) } }

    private func pick(_ id: Int64?) {
        for index in snapshot.tracks.indices { snapshot.tracks[index].selected = snapshot.tracks[index].id == id }
    }

    private func add(_ path: String, title: String, language: String?) {
        let id = Int64(snapshot.tracks.count + 1)
        files[id] = path
        snapshot.tracks.append(Track(id: id, kind: .subtitle, selected: false, external: true, default: false, title: title, lang: language))
    }

    /// The viewer sends `command`, and the session takes it.
    private func ask(_ command: Command) {
        tell(command)
        memory.asked(for: command.subtitleRequest!, now, send: send)
        look()
    }

    private func choose(_ id: Int64?) { ask(.selectTrack(kind: .subtitle, id: id)) }

    /// A new address every time. `embedded` are the file's own languages, the first one selected.
    /// `rus!` is a forced one, and `rus~` one for the hard of hearing.
    /// `step`: as the next row of the same queue.
    private func open(embedded: [String] = [], page chosen: JellyfinSubtitleReply.Chosen? = nil, listed: Bool = true, step: Bool = false) {
        opened += 1
        if !step { run += 1 }
        failed = []
        listing = listed ? JellyfinSubtitleReply(tracks: server, chosen: chosen) : nil
        (sent, waiting, sidecars, files, delay) = ([], [], [], [:], 0)
        snapshot = SessionSnapshot(status: .playing, source: MediaSource(kind: .url, location: "okpjellyfin://\(opened)/Film.mkv"))
        snapshot.tracks = embedded.enumerated().map {
            Track(id: Int64($0.offset + 1), kind: .subtitle, selected: $0.offset == 0, external: false, default: false, title: nil, lang: $0.element.trimmingCharacters(in: ["!", "~"]),
                  forced: $0.element.hasSuffix("!"), hearingImpaired: $0.element.hasSuffix("~"))
        }
        look()
    }

    /// The preloader hands the server's track over, and the player loads it.
    private func arrive(_ file: JellyfinSubtitleFile) {
        sidecars.append(file)
        add(file.url.path, title: "Jellyfin", language: file.language)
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
        XCTAssertEqual(sent, [.addSubtitle(path: russian.url.path)])
        film = "another"
        open()
        arrive(hebrew)
        arrive(russian)
        XCTAssertNil(selected)
    }

    func testTwoTracksOfALanguageAreToldByTheirFiles() async throws {
        let first = try await server(1, "rus"), second = try await server(2, "rus")
        server = [.init(index: 1, language: "rus"), .init(index: 2, language: "rus")]
        open()
        sidecars.append(first) // the player could not read this one
        arrive(second)
        choose(1)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 2, language: "rus"))
        open()
        arrive(first)
        XCTAssertNil(selected)
        arrive(second)
        XCTAssertEqual(selected, 2)
    }

    func testAServerTrackTakenThroughGetSubtitlesIsKept() {
        open()
        ask(.addSubtitle(path: russian.url.path))
        sidecars.append(russian) // the window hands its file over a moment later
        look()
        XCTAssertEqual(memory.choice(for: "film")?.pick, nil)
        // The player had it before the window did, so nothing more comes from there.
        ask(.addSubtitle(path: russian.url.path))
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 7, language: "rus"))
        film = "late"
        answersAtOnce = false
        open()
        ask(.addSubtitle(path: russian.url.path))
        sidecars.append(russian)
        answer()
        look()
        XCTAssertEqual(memory.choice(for: "late")?.pick, .sidecar(index: 7, language: "rus"))
    }

    func testOffIsStrongerThanThePreferredLanguageAndTheFilesOwnTrack() {
        preferred = "ru,rus"
        open()
        arrive(hebrew)
        arrive(russian)
        XCTAssertEqual(selected, 2, "as with a local file")
        XCTAssertNil(memory.choice(for: "film"), "what the player chose is no choice of the viewer")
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

    func testAChoiceIsKeptWhenThePlayerHasItAndOnlyOnce() {
        answersAtOnce = false
        open(embedded: ["eng", "rus"])
        choose(2)
        XCTAssertNil(memory.choice(for: "film"), "the old track is still on the screen")
        answer()
        look()
        XCTAssertEqual(memory.choice(for: "film")?.pick, .embedded(id: 2, language: "rus"))
        pick(1) // the player's own doing
        look()
        XCTAssertEqual(memory.choice(for: "film")?.pick, .embedded(id: 2, language: "rus"))
    }

    func testAChoiceThePlayerNeverTookIsNotKept() {
        answersAtOnce = false
        open(embedded: ["eng", "rus"])
        choose(2)
        waiting = []
        look()
        film = "another"
        open(embedded: ["eng", "rus"])
        pick(2)
        look()
        XCTAssertNil(memory.choice(for: "film"))
        XCTAssertNil(memory.choice(for: "another"))
    }

    func testATrackTheFileTurnedOnGivesWayToThePreferredLanguageOnlyWhenItsOwnIsKnownAndAnother() {
        preferred = "ru,rus"
        open(embedded: ["eng"])
        XCTAssertEqual(selected, 1, "until the better one is there")
        arrive(russian)
        XCTAssertEqual(selected, 2)
        XCTAssertNil(memory.choice(for: "film"), "it is no choice of the viewer")
        for own in ["rus", "ru", "RU-ru", "und", ""] {
            open(embedded: [own])
            arrive(russian)
            XCTAssertEqual(selected, 1, own)
            XCTAssertEqual(sent, [], own)
        }
        // A track the viewer turned on himself stays, in any language.
        open(embedded: ["eng"])
        choose(1)
        arrive(russian)
        XCTAssertEqual(selected, 1)
    }

    func testATrackCarriedOnFromTheRowBeforeStaysUnlessTheFilmHasAChoiceOfItsOwn() {
        preferred = "ru,rus"
        for name in ["film", nil] { // nil: in a private session too
            film = name
            carried = true
            open(embedded: ["eng"])
            arrive(russian)
            XCTAssertEqual(selected, 1)
            open()
            arrive(russian)
            XCTAssertNil(selected, "Off is carried on as well")
            XCTAssertEqual(sent, [])
            carried = false
            open(embedded: ["eng"])
            arrive(russian)
            XCTAssertEqual(selected, 2, "the file's own gives way")
        }
        XCTAssertNil(memory.choice(for: "film"))
        film = "own"
        open(embedded: ["eng"])
        arrive(russian)
        choose(2)
        carried = true
        open(embedded: ["eng"])
        arrive(russian)
        XCTAssertEqual(selected, 2)
    }

    func testARememberedTrackThatIsGoneLeavesItsLanguageAndThenThatOfSettings() async throws {
        let renumbered = try await server(9, "heb")
        preferred = "ru,rus"
        open()
        arrive(hebrew)
        choose(1)
        server = [.init(index: 7, language: "rus"), .init(index: 9, language: "heb")]
        open(embedded: ["eng"])
        arrive(russian)
        XCTAssertEqual(selected, 1, "Hebrew is still to come")
        arrive(renumbered)
        XCTAssertEqual(selected, 3, "the same language by another number")
        server = [.init(index: 7, language: "rus")]
        open(embedded: ["eng"])
        arrive(russian)
        XCTAssertEqual(selected, 2, "removed from the server")
        server = [.init(index: 4, language: "heb"), .init(index: 7, language: "rus")]
        open()
        arrive(russian)
        XCTAssertNil(selected)
        failed = [4]
        look()
        XCTAssertEqual(selected, 1, "it could not be loaded")
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 4, language: "heb"), "and is still the viewer's")
        // A track in the file, when the file is another one now.
        film = "file"
        server = [.init(index: 7, language: "rus")]
        open(embedded: ["eng", "heb"])
        choose(2)
        open(embedded: ["eng", "fra", "heb"])
        XCTAssertEqual(selected, 3)
        open(embedded: ["eng"])
        arrive(russian)
        XCTAssertEqual(selected, 2)
    }

    func testAForcedTrackDoesNotReplaceTheDialogueOfAnotherLanguage() async throws {
        let forced = try await server(1, "rus"), deaf = try await server(2, "rus")
        preferred = "ru,rus"
        server = [.init(index: 1, language: "rus", forced: true)]
        open(embedded: ["eng"])
        arrive(forced)
        XCTAssertEqual(selected, 1)
        XCTAssertEqual(sent, [])
        server.append(.init(index: 2, language: "rus", hearingImpaired: true))
        open(embedded: ["eng"])
        arrive(forced)
        XCTAssertEqual(selected, 1)
        arrive(deaf)
        XCTAssertEqual(selected, 3, "the one for the hard of hearing has it")
    }

    func testTheFullTrackOfALanguageGoesBeforeTheOthersWhateverComesFirst() async throws {
        let forced = try await server(1, "rus"), deaf = try await server(2, "rus"), full = try await server(3, "rus")
        server = [.init(index: 1, language: "rus", forced: true), .init(index: 2, language: "rus", hearingImpaired: true),
                  .init(index: 3, language: "rus")]
        preferred = "ru,rus"
        open()
        arrive(forced)
        arrive(deaf)
        XCTAssertNil(selected, "the full one is still to come")
        arrive(full)
        XCTAssertEqual(selected, 3)
        // A track that cannot be loaded leaves its place to the next one.
        open()
        arrive(forced)
        arrive(deaf)
        failed = [3]
        look()
        XCTAssertEqual(selected, 2)
        open()
        arrive(forced)
        failed = [2, 3]
        look()
        XCTAssertEqual(selected, 1)
    }

    func testTheChoiceOnThePageGoesBeforeEverything() {
        open()
        arrive(hebrew)
        choose(1)
        ask(.setSubtitleDelay(seconds: -1))
        preferred = "he,heb"
        /// The film opens with what the page asked for already on the screen.
        func page(_ chosen: JellyfinSubtitleReply.Chosen, embedded: [String] = [], on: Int64?) {
            open(embedded: embedded, page: chosen, listed: false)
            if case .file(let path, _, let language) = chosen { add(path, title: "page", language: language) }
            pick(on)
            look()
            arrive(hebrew)
            XCTAssertEqual(selected, on, "nothing is decided before the choice is known")
            listing = JellyfinSubtitleReply(tracks: server, chosen: chosen)
            look()
            XCTAssertEqual(selected, on)
            XCTAssertEqual(sent, [.setSubtitleDelay(seconds: -1)])
        }
        page(.file(path: "/tmp/page.srt", index: 7, language: "rus"), on: 1)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 7, language: "rus"), "the page is a choice of the viewer")
        page(.track(id: 2), embedded: ["eng", "fre"], on: 2)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .embedded(id: 2, language: "fre"))
        page(.off, embedded: ["eng"], on: nil)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .off)
        // In a private session it holds as well, and nothing is kept.
        film = nil
        open(page: .off)
        arrive(hebrew)
        XCTAssertNil(selected)
        film = "private"
        look()
        XCTAssertNil(selected)
        XCTAssertNil(memory.choice(for: "private"))
    }

    func testAFilmThatPlaysBeforeItsAccountIsKnownWaitsForItsOwnChoice() {
        preferred = "ru,rus"
        open()
        arrive(hebrew)
        choose(nil)
        ask(.setSubtitleDelay(seconds: -1))
        account = false
        open()
        arrive(hebrew)
        arrive(russian)
        XCTAssertEqual(sent, [], "neither the language of Settings nor anything else")
        account = true
        look()
        XCTAssertNil(selected)
        XCTAssertEqual(snapshot.subtitleDelay, -1)
        // What the viewer does meanwhile is kept as soon as the account is known.
        account = false
        open()
        arrive(hebrew)
        choose(1)
        account = true
        look()
        XCTAssertEqual(selected, 1)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 4, language: "heb"))
    }

    /// The next episode opens at the address `open` gives it.
    private func next(_ name: String, embedded: [String] = []) {
        film = name
        memory.follow(at: "okpjellyfin://\(opened + 1)/Film.mkv")
        open(embedded: embedded)
    }

    func testTheNextEpisodeTakesOverTheLanguageOrOffAndNeverTheDelay() {
        open()
        arrive(hebrew)
        arrive(russian)
        choose(1)
        ask(.setSubtitleDelay(seconds: -2))
        preferred = "ru,rus"
        for episode in ["two", "three"] {
            next(episode, embedded: ["eng"])
            arrive(russian)
            XCTAssertEqual(selected, 1, "Hebrew is still to come")
            arrive(hebrew)
            XCTAssertEqual(selected, 3, episode)
            XCTAssertEqual(snapshot.subtitleDelay, 0)
            XCTAssertNil(memory.choice(for: episode), "it is not chosen for this one")
        }
        choose(nil)
        next("four", embedded: ["eng"])
        arrive(russian)
        XCTAssertNil(selected)
        // Its own choice goes first, and is what the next one takes over.
        next("film")
        arrive(hebrew)
        arrive(russian)
        XCTAssertEqual(selected, 1)
        server = []
        next("five", embedded: ["rus", "he-IL"])
        XCTAssertEqual(selected, 2, "a track in the file, by another name of the language, when the server has none")
    }

    /// #1765: Next, Previous, a click on a row and the end of a row, with nothing said by an offer.
    func testAStepAlongTheQueueTakesOverTheLanguageOrOffAndNeverTheDelay() {
        func step(to name: String, embedded: [String] = []) {
            film = name
            open(embedded: embedded, step: true)
        }
        open()
        arrive(hebrew)
        arrive(russian)
        choose(1)
        ask(.setSubtitleDelay(seconds: -2))
        preferred = "ru,rus"
        for episode in ["two", "three"] {
            step(to: episode, embedded: ["eng"])
            arrive(russian)
            arrive(hebrew)
            XCTAssertEqual(selected, 3, episode)
            XCTAssertEqual(snapshot.subtitleDelay, 0)
            XCTAssertNil(memory.choice(for: episode), "it is not chosen for this one")
        }
        choose(nil)
        step(to: "four", embedded: ["eng"])
        arrive(russian)
        XCTAssertNil(selected)
        // Its own choice goes first, and is what the next one takes over.
        step(to: "film")
        arrive(hebrew)
        arrive(russian)
        XCTAssertEqual(selected, 1)
        step(to: "five", embedded: ["eng"])
        arrive(russian)
        arrive(hebrew)
        XCTAssertEqual(selected, 3)
        // Opened by hand, it takes nothing over.
        film = "six"
        open(embedded: ["eng"])
        arrive(hebrew)
        arrive(russian)
        XCTAssertEqual(selected, 3, "the language of Settings")
    }

    /// #1769: each of these by the offer of the next episode and by a step along the queue. The
    /// viewer chose track `id` among `languages`, and nothing comes from the server.
    private func eachWay(_ languages: [String], choose id: Int64, _ body: ((String, [String]) -> Void) -> Void) {
        for steps in [false, true] {
            memory = JellyfinSubtitleMemory()
            film = "film"
            server = []
            open(embedded: languages)
            choose(id)
            body { name, embedded in
                if steps {
                    film = name
                    open(embedded: embedded, step: true)
                } else {
                    next(name, embedded: embedded)
                }
            }
        }
    }

    func testTheLanguageComesBackAsTheFullTrackWhateverStandsFirst() {
        eachWay(["eng", "rus"], choose: 2) { go in
            for (languages, on, why) in [
                (["eng", "rus!", "rus"], 3, "the forced one stands first"),
                (["eng", "rus!", "rus~", "rus"], 4, "all three kinds"),
                (["eng", "rus!", "rus~"], 3, "no full one"),
                (["eng", "rus!"], 1, "a forced one replaces nothing"),
                (["rus!", "rus"], 2, "the player began with the forced one"),
                (["rus!"], 1, "there is nothing else"),
                (["rus", "rus!"], 1, "the player began with the full one"),
            ] as [([String], Int64, String)] {
                go(why, languages)
                XCTAssertEqual(selected, on, why)
                XCTAssertNil(memory.choice(for: why), "it is not chosen for this one")
            }
        }
    }

    func testAFullTrackOfTheServerGoesBeforeAForcedOneInsideTheFilm() {
        eachWay(["eng", "rus"], choose: 2) { go in
            server = [.init(index: 7, language: "rus")]
            for languages in [["eng", "rus!"], ["rus!", "eng"], ["eng", "rus~"]] {
                go("two", languages)
                arrive(russian)
                XCTAssertEqual(selected, 3, "\(languages)")
            }
            go("three", ["rus!", "eng"])
            failed = [7]
            look()
            XCTAssertEqual(selected, 1, "it cannot be loaded")
        }
    }

    /// The automatic loading of external subtitles is off, and the server still names its files.
    func testNothingWaitsForAFileThatNothingLoads() {
        loads = false
        let named = [JellyfinSubtitleTrack(index: 7, language: "rus"), JellyfinSubtitleTrack(index: 9, language: "rus", forced: true)]
        eachWay(["eng", "rus"], choose: 2) { go in
            server = named
            go("two", ["eng", "rus~"])
            XCTAssertEqual(selected, 2)
        }
        eachWay(["eng", "rus!"], choose: 2) { go in
            server = named
            go("two", ["rus"])
            XCTAssertNil(selected, "there is no forced one")
        }
    }

    func testAForcedTrackThatTheViewerChoseGoesOnAsAForcedOne() async throws {
        let forced = try await server(9, "rus")
        preferred = "ru,rus"
        eachWay(["eng", "rus", "rus!"], choose: 3) { go in
            for (languages, on, why) in [
                (["eng", "rus", "rus!"], 3, "the forced one stands last"),
                (["rus", "rus!"], 2, "the player began with the full one"),
                (["rus"], nil, "there is only the full one"),
                (["eng", "rus"], 1, "the film's own in another language"),
                (["rus~", "rus!"], 2, "it is not forgotten on the way"),
            ] as [([String], Int64?, String)] {
                go(why, languages)
                XCTAssertEqual(selected, on, why)
            }
            // That of the server as well, and never its full one.
            server = [.init(index: 7, language: "rus"), .init(index: 9, language: "rus", forced: true)]
            go("both", ["eng"])
            arrive(russian)
            XCTAssertEqual(selected, 1, "the forced one is still to come")
            arrive(forced)
            XCTAssertEqual(selected, 3)
            server = [.init(index: 7, language: "rus")]
            go("full", [])
            arrive(russian)
            XCTAssertNil(selected)
        }
    }

    func testATrackForTheHardOfHearingGoesOnAsOne() {
        eachWay(["eng", "eng~"], choose: 2) { go in
            for (languages, on) in [(["eng", "eng!", "eng~"], 3), (["rus", "eng!", "eng"], 3), (["rus", "eng", "eng~"], 3)] as [([String], Int64)] {
                go("next", languages)
                XCTAssertEqual(selected, on, "\(languages)")
            }
        }
    }

    func testAChosenTrackThatIsGoneLeavesItsKindAndAnOldFileIsRead() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: folder) }
        let file = folder.appendingPathComponent("choices.json")
        func restart() {
            memory = JellyfinSubtitleMemory()
            memory.file = file
        }
        restart()
        server = []
        open(embedded: ["eng", "rus", "rus!"])
        choose(3)
        restart()
        open(embedded: ["eng", "rus", "rus!"])
        XCTAssertEqual(selected, 3, "the choice for this very film")
        open(embedded: ["eng", "rus!"])
        XCTAssertEqual(selected, 2)
        // A file of before says nothing of the kind.
        var films = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: file)) as? [String: [String: Any]])
        XCTAssertEqual(films["film"]?["rank"] as? Int, 2)
        films["film"]?["rank"] = nil
        try JSONSerialization.data(withJSONObject: films).write(to: file)
        restart()
        open(embedded: ["heb", "rus!", "eng", "eng", "rus"])
        XCTAssertEqual(selected, 5, "the full one")
    }

    /// The session has brought the track itself where the rows have the same ones. With two of one
    /// language that one stays, and not the first of its language.
    func testAStepLeavesTheTrackThatTheSessionBroughtAlong() {
        open(embedded: ["eng", "heb", "heb"])
        choose(3)
        for name in ["two", "three"] {
            film = name
            carried = true
            open(embedded: ["eng", "heb", "heb"], listed: false, step: true)
            pick(3)
            listing = JellyfinSubtitleReply(tracks: server)
            look()
            arrive(hebrew)
            XCTAssertEqual(selected, 3, name)
            XCTAssertNil(memory.choice(for: name))
        }
        // The rows differ from here on, and the language goes along all the same.
        film = "four"
        carried = false
        open(embedded: ["eng"], step: true)
        arrive(russian)
        arrive(hebrew)
        XCTAssertEqual(selected, 3)
    }

    func testAStepTakesNothingFromAPrivateSessionAndTheFirstFilmBeginsWithNothing() {
        open(embedded: ["eng", "heb"], step: true)
        XCTAssertEqual(selected, 1, "the first film after the start")
        film = nil
        open(embedded: ["eng", "heb"])
        choose(2)
        film = "two"
        open(embedded: ["eng", "heb"], step: true)
        XCTAssertEqual(selected, 1, "a private session")
    }

    func testAnEpisodeWithoutTheLanguageGoesBackToThatOfSettingsAndAnotherFilmTakesNothingOver() {
        server = [.init(index: 7, language: "rus")]
        preferred = "ru,rus"
        open(embedded: ["rus", "heb"])
        choose(2)
        next("two", embedded: ["eng"])
        arrive(russian)
        XCTAssertEqual(selected, 2, "no Hebrew here, so Russian")
        next("three", embedded: ["heb"])
        film = "film"
        open(embedded: ["rus", "heb"])
        XCTAssertEqual(selected, 2)
        memory.follow(at: "okpjellyfin://never/Film.mkv") // the offer was not taken after all
        film = "another"
        open(embedded: ["eng", "heb"])
        XCTAssertEqual(selected, 1)
    }

    func testTheNextEpisodeTakesNothingFromAPrivateSessionOrAClearedHistory() {
        film = nil
        open(embedded: ["eng", "heb"])
        choose(2)
        next("two", embedded: ["eng", "heb"])
        XCTAssertEqual(selected, 1)
        film = "film"
        open(embedded: ["eng", "heb"])
        choose(2)
        XCTAssertTrue(memory.clear())
        next("three", embedded: ["eng", "heb"])
        XCTAssertEqual(selected, 1)
    }

    func testALanguageHasOneNameWhateverTheFileOrTheServerCallsIt() async throws {
        preferred = "fr,fra"
        server = [.init(index: 7, language: "fre")]
        open()
        arrive(try await server(7, "fre"))
        XCTAssertEqual(selected, 1)
    }

    func testAFilmThatCameBackHasNoOwnerUntilTheLibrarySignsIn() {
        let library = JellyfinLibrary(send: { _, _ in })
        let listing = JellyfinSubtitleReply(tracks: [], item: "film", edition: "edition")
        XCTAssertEqual(library.subtitleFilm(listing), .unknown)
        XCTAssertEqual(library.subtitleFilm(nil), .unknown)
    }

    func testAChoiceOnThePageThatCouldNotBeReadAtOnceStillWins() {
        let page = JellyfinSubtitleReply.Chosen.missing(index: 7, language: "rus")
        preferred = "he,heb"
        open()
        arrive(hebrew)
        choose(1)
        open(embedded: ["eng"], page: page)
        arrive(hebrew)
        XCTAssertEqual(selected, 1, "neither the remembered one nor that of Settings")
        arrive(russian)
        XCTAssertEqual(selected, 3)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 7, language: "rus"), "it is the viewer's")
        choose(2)
        // It does not come at all, or nothing loads it.
        open(page: page)
        arrive(hebrew)
        XCTAssertNil(selected)
        failed = [7]
        look()
        XCTAssertEqual(selected, 1, "the remembered one")
        choose(nil)
        loads = false
        open(embedded: ["eng"], page: page)
        XCTAssertNil(selected, "the remembered Off")
        loads = true
        // What the viewer picks meanwhile stays.
        open(embedded: ["eng"], page: page)
        choose(1)
        arrive(russian)
        XCTAssertEqual(selected, 1)
    }

    func testATrackIsTurnedOnOnlyOnceThePlayerHasItsFile() {
        preferred = "ru,rus"
        open()
        sidecars = [russian]
        look()
        XCTAssertEqual(sent, [], "it is still loading")
        add(russian.url.path, title: "Jellyfin", language: "rus")
        look()
        XCTAssertEqual(selected, 1)
        XCTAssertEqual(sent, [.addSubtitle(path: russian.url.path)], "once")
    }

    func testAChoiceOfATrackThatTheSnapshotDoesNotHaveYetIsKept() {
        open()
        arrive(russian)
        let tracks = snapshot.tracks
        snapshot.tracks = []
        early = 1
        snapshot.subtitleDelay = -2
        delay = -2
        memory.asked(for: .track(1), now, send: send)
        memory.asked(for: .delay, now, send: send)
        look()
        XCTAssertNil(memory.choice(for: "film"))
        early = nil
        snapshot.tracks = tracks
        pick(1)
        look()
        XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 7, language: "rus"))
        XCTAssertEqual(memory.choice(for: "film")?.delay, -2)
        XCTAssertEqual(sent, [])
    }

    func testARowThatOpensAgainAtTheSameAddressBeginsAnew() {
        preferred = "ru,rus"
        open()
        arrive(hebrew)
        arrive(russian)
        choose(nil)
        // Repeat One: the file is loaded again, with a track of its own turned on.
        turn = 1
        let address = snapshot.source
        opened -= 1
        open(embedded: ["eng"])
        XCTAssertEqual(snapshot.source, address)
        XCTAssertNil(selected, "the remembered Off")
        film = "another"
        turn = 2
        opened -= 1
        open()
        arrive(russian)
        XCTAssertEqual(selected, 1, "nothing is left of the choice before")
    }

    func testADelayStaysWithItsOwnFile() {
        open()
        arrive(russian)
        choose(1)
        ask(.addSubtitle(path: "/m/mine.srt"))
        ask(.setSubtitleDelay(seconds: -3))
        open()
        arrive(russian)
        XCTAssertEqual(selected, 1)
        XCTAssertEqual(snapshot.subtitleDelay, 0, "the time of the added file is not that of the server's")
        ask(.setSubtitleDelay(seconds: 1.5))
        ask(.addSubtitle(path: "/m/mine.srt"))
        ask(.setSubtitleDelay(seconds: -3))
        open()
        arrive(russian)
        XCTAssertEqual(snapshot.subtitleDelay, 1.5)
        // A file of the server chosen on the page is the server's.
        film = "page"
        let chosen = JellyfinSubtitleReply.Chosen.file(path: "/tmp/page.srt", index: 7, language: "rus")
        open(page: chosen)
        add("/tmp/page.srt", title: "page", language: "rus")
        pick(1)
        look()
        ask(.setSubtitleDelay(seconds: 2))
        XCTAssertEqual(memory.choice(for: "page")?.delay, 2)
    }

    func testAChoiceMadeBeforeTheFilmIsKnownStays() {
        open()
        arrive(hebrew)
        choose(1)
        ask(.setSubtitleDelay(seconds: -1))
        open(embedded: ["eng"], listed: false)
        ask(.setSubtitleDelay(seconds: 2))
        choose(nil)
        listing = JellyfinSubtitleReply(tracks: server)
        arrive(hebrew)
        XCTAssertNil(selected)
        XCTAssertEqual(snapshot.subtitleDelay, 2)
        XCTAssertEqual(sent, [])
    }

    /// Ask until there is an answer, as the events of the player do.
    private func answer(_ listing: JellyfinSubtitleListing, _ source: String) async -> JellyfinSubtitleReply? {
        for _ in 0...JellyfinSubtitleListing.attempts {
            let arrived = expectation(description: source)
            if let reply = listing.reply(for: source, arrived: { arrived.fulfill() }) {
                arrived.fulfill()
                await fulfillment(of: [arrived], timeout: 1)
                return reply
            }
            // Everything that happens meanwhile asks as well, and starts no second reading.
            XCTAssertNil(listing.reply(for: source) { XCTFail("only one waits") })
            await fulfillment(of: [arrived], timeout: 2)
        }
        return nil
    }

    func testTheListingIsAskedForAgainUntilTheFilmAnswersAndNoLonger() async {
        var reads: [String: Int] = [:]
        let listing = JellyfinSubtitleListing(pause: .milliseconds(1)) { source in
            reads[source, default: 0] += 1
            if source == "late", reads[source]! < 3 { return nil }
            return source == "never" ? nil : JellyfinSubtitleReply(tracks: [], chosen: .off)
        }
        for (source, count) in [("at once", 1), ("late", 3)] {
            let reply = await answer(listing, source)
            XCTAssertEqual(reply?.chosen, .off, source)
            XCTAssertNotNil(listing.reply(for: source) { XCTFail("read after the answer") })
            XCTAssertEqual(reads[source], count)
        }
        XCTAssertNil(listing.reply(for: "late", opening: 1) {}, "the same address, opened again")
        await Task.yield()
        let reply = await answer(listing, "never")
        XCTAssertNotNil(reply, "nobody waits for ever")
        XCTAssertNil(reply?.tracks, "which is not the same as no tracks")
        _ = await answer(listing, "never")
        XCTAssertEqual(reads["never"], JellyfinSubtitleListing.attempts)
    }

    func testWithoutAListTheTracksThatAreThereAreStillUsed() {
        open()
        arrive(hebrew)
        choose(1)
        film = "another"
        preferred = "ru,rus"
        open(embedded: ["eng"], listed: false)
        arrive(hebrew)
        arrive(russian)
        XCTAssertEqual(selected, 1, "it may still come")
        listing = JellyfinSubtitleReply()
        look()
        XCTAssertEqual(selected, 3)
        film = "film"
        open(listed: false)
        listing = JellyfinSubtitleReply()
        arrive(hebrew)
        XCTAssertEqual(selected, 1, "and so is the remembered choice")
    }

    func testTheReplyOfTheCoreIsUnderstood() throws {
        func read(_ json: String) throws -> JellyfinSubtitleReply { try JSONDecoder().decode(JellyfinSubtitleReply.self, from: Data(json.utf8)) }
        XCTAssertEqual(try read(#"{"tracks":[],"chosen":{"off":{}}}"#).chosen, .off)
        XCTAssertEqual(try read(#"{"tracks":[],"chosen":{"track":{"id":2}}}"#).chosen, .track(id: 2))
        XCTAssertEqual(try read(#"{"tracks":[],"chosen":{"file":{"path":"/a","index":3,"language":"rus"}}}"#).chosen,
                       .file(path: "/a", index: 3, language: "rus"))
        let tracks = try read(#"{"tracks":[{"index":1,"language":"rus","forced":true},{"index":2,"language":"rus","hearingImpaired":true},{"index":3,"language":"rus"}]}"#).tracks
        XCTAssertEqual(tracks?.map(\.rank), [2, 1, 0])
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
        ask(.setSubtitleDelay(seconds: -2.4))
        open()
        XCTAssertEqual(snapshot.subtitleDelay, -2.4)
        XCTAssertNil(selected)
        ask(.setSubtitleDelay(seconds: 0))
        open()
        XCTAssertEqual(snapshot.subtitleDelay, 0)
        XCTAssertEqual(sent, [])
    }

    func testARestoredDelayThatIsOvertakenDoesNotStopTheKeeping() {
        open()
        ask(.setSubtitleDelay(seconds: -2.4))
        answersAtOnce = false
        open()
        waiting = [] // the player never gets to the restored one
        ask(.setSubtitleDelay(seconds: 1))
        answer()
        look()
        XCTAssertEqual(memory.choice(for: "film")?.delay, 1)
        ask(.setSubtitleDelay(seconds: 1.5))
        answer()
        look()
        XCTAssertEqual(memory.choice(for: "film")?.delay, 1.5)
    }

    func testOnlyTheViewerTurnsSubtitlesOffAndMovesTheDelay() {
        func lose() { // what a snapshot shows for a moment while files change
            (snapshot.tracks, snapshot.subtitleDelay, delay) = ([], 0, 0)
            look()
        }
        func check(_ moment: String, _ happen: () -> Void) {
            memory = JellyfinSubtitleMemory()
            film = "film"
            open()
            arrive(hebrew)
            arrive(russian)
            choose(2)
            ask(.setSubtitleDelay(seconds: -2.4))
            happen()
            XCTAssertEqual(memory.choice(for: "film")?.pick, .sidecar(index: 7, language: "rus"), moment)
            XCTAssertEqual(memory.choice(for: "film")?.delay, -2.4, moment)
        }
        check("the end of the file") {
            lose()
            snapshot.status = .paused
            look()
            snapshot.status = .ended
            look()
        }
        check("another film begins") {
            lose()
            film = "another"
            open()
            lose()
            XCTAssertNil(memory.choice(for: "another"))
        }
        check("the same address loads once more") {
            let tracks = snapshot.tracks
            lose()
            snapshot.status = .opening
            look()
            snapshot.status = .playing
            look()
            snapshot.tracks = tracks
            pick(1)
            look()
        }
        check("a private session and back") {
            film = nil
            lose()
            film = "film"
            look()
        }
        check("a file added by hand") {
            ask(.addSubtitle(path: "/m/mine.srt"))
            lose()
        }
    }

    func testNothingOfAPrivateSessionIsKept() {
        film = nil
        open()
        arrive(russian)
        choose(1)
        ask(.setSubtitleDelay(seconds: 1))
        film = "film" // the private session ends while the film goes on
        look()
        XCTAssertNil(memory.choice(for: "film"))
        answersAtOnce = false
        choose(nil)
        film = nil // and one begins before the player has answered
        answer()
        look()
        film = "film"
        look()
        XCTAssertNil(memory.choice(for: "film"))
    }

    func testAChoiceMadeBeforeTheFilmWasSeenIsNotTakenBack() {
        open()
        arrive(russian)
        choose(1)
        opened += 1
        snapshot.source = MediaSource(kind: .url, location: "okpjellyfin://\(opened)/Film.mkv")
        choose(nil)
        XCTAssertNil(selected)
        XCTAssertEqual(memory.choice(for: "film")?.pick, .off)
    }

    func testAnotherAccountAndAnotherEditionHaveTheirOwnChoices() {
        let keys = [("anna", "a1", nil), ("boris", "a1", nil), ("anna", "a1", "4K"), ("anna", "a2", nil)]
            .map { JellyfinSubtitleMemory.digest(account: $0.0, item: $0.1, version: $0.2) }
        XCTAssertEqual(Set(keys).count, keys.count)
    }

    func testChoicesAreOnDiskWithoutTheFilmAndGoWithTheHistory() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: folder) }
        let file = folder.appendingPathComponent("data/choices.json")
        memory.file = file
        film = JellyfinSubtitleMemory.digest(account: "account", item: "26d0a6ed", version: nil)
        open()
        arrive(russian)
        choose(1)
        let saved = String(decoding: try Data(contentsOf: file), as: UTF8.self)
        XCTAssertFalse(saved.contains("26d0a6ed") || saved.contains("account"))
        XCTAssertEqual(try FileManager.default.attributesOfItem(atPath: file.path)[.posixPermissions] as? Int, 0o600)
        memory = JellyfinSubtitleMemory()
        memory.file = file
        open()
        arrive(russian)
        XCTAssertEqual(selected, 1, "after a restart")
        XCTAssertTrue(memory.clear())
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        choose(nil)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path), "the open film is kept when it is opened anew")
        open()
        arrive(russian)
        XCTAssertNil(selected)
        choose(1)
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
    }

    func testTheHistoryIsClearedBeforeAnyFilmWasOpenedAndAFailureIsTold() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: folder.path)
            try? FileManager.default.removeItem(at: folder)
        }
        // The app as it starts: no film, only its folders.
        let app = PlayerApp()
        app.connectViewing(SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos), dataDir: folder.path,
                                         configDir: folder.path, cacheDir: folder.path))
        let file = folder.appendingPathComponent("jellyfin-subtitles.json")
        try Data("{}".utf8).write(to: file)
        XCTAssertTrue(app.jellyfinSubtitleMemory.clear())
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        try Data("{}".utf8).write(to: file)
        try FileManager.default.setAttributes([.posixPermissions: 0o400], ofItemAtPath: file.path)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: folder.path)
        XCTAssertFalse(app.jellyfinSubtitleMemory.clear())
    }

    func testAFileThatIsTooLargeIsNotRead() throws {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: file) }
        let one = try JSONEncoder().encode(["film": JellyfinSubtitleMemory.Choice(pick: .off)])
        for (padding, kept) in [(0, true), (JellyfinSubtitleMemory.largestFile, false)] {
            try (one + Data(repeating: 0x20, count: padding)).write(to: file)
            memory = JellyfinSubtitleMemory()
            memory.file = file
            XCTAssertEqual(memory.choice(for: "film") != nil, kept)
        }
    }

    func testDownloadedFilesAreNoTracksOfTheServer() async throws {
        let files = JellyfinSubtitleFiles()
        let downloaded = try await server(files.newTrack(language: "rus").index, "rus")
        for file in [russian!, downloaded, hebrew!] { files.keep(file, index: file.index, at: "film") }
        XCTAssertEqual(files.sidecars(at: "film").map(\.index), [4, 7])
        XCTAssertTrue(files.sidecars(at: "another").isEmpty)
    }

    func testTheOldestChoicesMakeRoom() {
        for number in 0...JellyfinSubtitleMemory.limit {
            film = "\(number)"
            open(embedded: ["eng"])
            choose(nil)
        }
        XCTAssertNil(memory.choice(for: "0"))
        XCTAssertNotNil(memory.choice(for: "1"))
        XCTAssertNotNil(memory.choice(for: "\(JellyfinSubtitleMemory.limit)"))
    }

    func testAChoiceRightBeforeTheFilmGoesIsKeptAndThePlayerIsAskedOnlyThen() {
        var asked = 0
        /// `command` comes before the snapshot has seen what the player did.
        func leave(_ command: Command, _ change: (inout JellyfinSubtitleMemory.Playing) -> Void = { _ in }) {
            memory.settle(before: command) {
                asked += 1
                var now = self.now
                change(&now)
                return now
            }
        }
        answersAtOnce = false
        open(embedded: ["eng", "rus"])
        leave(.close)
        XCTAssertEqual(asked, 0, "nothing was chosen")
        choose(2)
        ask(.setSubtitleDelay(seconds: -2))
        for command: Command in [.togglePause, .setSubtitleDelay(seconds: 1), .selectTrack(kind: .subtitle, id: 1),
                                 .playlist(action: .setShuffle(enabled: true)), .history(action: .setPrivate(enabled: false))] {
            leave(command)
        }
        XCTAssertEqual(asked, 0, "the film stays")
        leave(.playlist(action: .next)) { $0.opening += 1; $0.selected = 2; $0.snapshot.subtitleDelay = -2 }
        XCTAssertNil(memory.choice(for: "film"), "another film is there already")
        leave(.history(action: .setPrivate(enabled: true))) { $0.selected = 2; $0.snapshot.subtitleDelay = -2 }
        XCTAssertEqual(memory.choice(for: "film")?.pick, .embedded(id: 2, language: "rus"))
        XCTAssertEqual(memory.choice(for: "film")?.delay, -2)
        XCTAssertEqual(asked, 2)
        leave(.close)
        XCTAssertEqual(asked, 2, "all is kept")
        let source = MediaSource(kind: .local, location: "/a.mkv")
        for command: Command in [.close, .closeForQuit(), .invokeCommand(id: "close-media"), .open(source: source), .restoreQueue,
                                 .playlist(action: .previous), .playlist(action: .jump(index: 1)), .playlist(action: .openTitle(source: source))] {
            XCTAssertTrue(command.leavesFilm, "\(command)")
        }
    }

    func testOffCarriedAlongTheQueueGivesWayToTheFilmsOwnChoiceThatArrivesLater() {
        open()
        arrive(hebrew)
        choose(1)
        (carried, preferred) = (true, "ru,rus")
        open()
        arrive(russian)
        XCTAssertNil(selected, "Hebrew is still to come")
        arrive(hebrew)
        XCTAssertEqual(selected, 2)
    }

    func testTheAnswerOfThePlayerIsUnderstood() throws {
        func answer(_ text: String) throws -> QueryResult {
            try SessionJSON.makeDecoder().decode(QueryReply.self, from: Data(text.utf8)).result
        }
        let now = #"{"source_generation":4,"track_id":2,"path":"/a.srt","delay":-0.5}"#
        XCTAssertEqual(try answer(#"{"schema_version":1,"result":{"subtitle_now":{"answer":\#(now)}}}"#),
                       .subtitleNow(answer: SubtitleNow(sourceGeneration: 4, trackId: 2, path: "/a.srt", delay: -0.5)))
        XCTAssertEqual(try answer(#"{"schema_version":1,"result":{"subtitle_now":{"answer":null}}}"#), .subtitleNow(answer: nil))
    }

    func testEveryCommandForSubtitlesOrTheirDelayIsKnown() {
        let context = SubtitleCueContext(sourceGeneration: 1, trackId: 1)
        XCTAssertEqual(Command.selectTrack(kind: .subtitle, id: nil).subtitleRequest, .track(nil))
        XCTAssertEqual(Command.addSubtitle(path: "/a").subtitleRequest, .file("/a"))
        for command: Command in [.setSubtitleDelay(seconds: 1), .invokeCommand(id: "subtitle-delay-forward"),
                                 .invokeCommand(id: "subtitle-delay-back"), .subtitles(action: .syncCue(cueIndex: 1, context: context)),
                                 .subtitles(action: .undoCueSync(context: context))] {
            XCTAssertEqual(command.subtitleRequest, .delay, "\(command)")
        }
        for command: Command in [.selectTrack(kind: .audio, id: 1), .invokeCommand(id: "subtitle-size-up"), .togglePause] {
            XCTAssertNil(command.subtitleRequest, "\(command)")
        }
    }

    func testGetSubtitlesBeginsWithThePreferredLanguage() {
        for (setting, code) in [("ru,rus", "rus"), ("he,heb", "heb"), ("fr,fre,fra", "fre"), ("de,ger,deu", "ger"),
                                ("RUS", "rus"), ("en,eng", "eng"), ("uk,ukr", "eng"), ("", "eng")] {
            XCTAssertEqual(SubtitleServicesModel.language(preferred: setting), code, setting)
        }
        XCTAssertEqual(SubtitleServicesModel.language(preferred: nil), "eng")
    }
}
