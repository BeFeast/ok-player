import AppKit
import XCTest
@testable import OKPlayerShell

final class RemoteHostStateTests: XCTestCase {
    private let film = MediaSource(kind: .local, location: "/m/film.mkv")

    func testTheStateFollowsTheSnapshot() {
        var snapshot = SessionSnapshot(status: .paused, source: film, timePos: 12.5, duration: 90, volume: 60)
        var state = RemoteHostState(snapshot: snapshot, display: .clear, title: "film.mkv")
        XCTAssertEqual(state, RemoteHostState(status: .paused, title: "film.mkv", media: "/m/film.mkv", position: 12.5,
                                              duration: 90, volume: 60, canSeek: true))
        snapshot.duration = nil
        snapshot.timePos = .nan
        state = RemoteHostState(snapshot: snapshot, display: .clear, title: "film.mkv")
        XCTAssertEqual(state.position, 0)
        XCTAssertNil(state.duration)
        XCTAssertFalse(state.canSeek)
        state = RemoteHostState(snapshot: SessionSnapshot(), display: .clear, title: "old")
        XCTAssertEqual(state.status, .idle)
        XCTAssertNil(state.title)
    }

    func testBothKindsOfMuteAndABoostStayWithinTheContract() {
        func volume(_ level: Double?, mute: Bool = false) -> (Double, Bool) {
            let state = RemoteHostState(snapshot: SessionSnapshot(status: .playing, source: film, volume: level, mute: mute),
                                        display: .clear, title: nil)
            return (state.volume, state.muted)
        }
        XCTAssertTrue(volume(0) == (0, true), "muting is a level of zero")
        XCTAssertTrue(volume(40, mute: true) == (40, true))
        XCTAssertTrue(volume(130) == (100, false))
        XCTAssertTrue(volume(nil) == (100, false))
    }

    func testAFailureIsOneSentenceWithoutAnAddress() {
        func state(_ message: String) -> RemoteHostState {
            let card = FailureCard(kind: FailureKind.allCases[0], title: "Failed", message: message, detail: "", source: film,
                                   actions: [])
            return RemoteHostState(snapshot: SessionSnapshot(status: .ended, source: film), display: .failure(card), title: nil)
        }
        XCTAssertEqual(state("The file is gone.\nMore").message, "The file is gone.")
        XCTAssertEqual(state("The file is gone.").status, .error)
        XCTAssertEqual(state("Could not open https://example.com/?token=1").message, RemoteControl.openFailure)
        XCTAssertEqual(state("").message, RemoteControl.openFailure)
    }

    func testEventsOfThisVersionDecodeAndOthersAreSkipped() throws {
        let json = #"""
        [{"command":{"action":"skip","value":-10.0}},{"command":{"action":"mute","value":true}},{"later":{}},
         {"play":{"id":"r","title":"Film","media":{"source":"jellyfin","item":"x","position":30.0},"resume":true}},
         {"show_pairing":{"pairing_id":"p","client_name":"Phone","code":"012345","expires_in":60}},
         {"hide_pairing":{"pairing_id":"p"}}]
        """#
        let entries = try SessionJSON.makeDecoder().decode([RemoteEvent.Entry].self, from: Data(json.utf8))
        XCTAssertEqual(entries.compactMap(\.event), [
            .command(.skip(-10)), .command(.mute(true)),
            .play(PhonePlay(id: "r", title: "Film", media: .init(source: .jellyfin, item: "x", position: 30), resume: true)),
            .showPairing(PairingPrompt(pairingId: "p", clientName: "Phone", code: "012345", expiresIn: 60)),
            .hidePairing("p"),
        ])
    }
}

/// A phone's choice through the library's own play path, over scripted server replies.
final class JellyfinPhonePlayTests: XCTestCase {
    private static let row = JellyfinTitle(id: "film", title: "Film", kind: "Movie", series: nil, overview: nil, year: 2025,
                                           season: nil, episode: nil, duration: 90, position: 30, progress: 0.3, artwork: false)
    private var requests: [[String: Any]] = []
    private var answer: ([String: Any]) -> JellyfinReply = { _ in JellyfinReply() }
    private var opened: (source: MediaSource, start: Double)?
    private var failure: String?
    private lazy var library = JellyfinLibrary { [unowned self] request, reply in
        requests.append(request)
        switch request["action"] as? String {
        case "login": reply(JellyfinReply(user: "Viewer"))
        case "visibility": reply(JellyfinReply(viewing: true, writable: true))
        case "row": reply(JellyfinReply(items: [Self.row]))
        case "play": reply(answer(request))
        default: reply(JellyfinReply())
        }
    }

    private func choose(fromStart: Bool = false, wanted: @escaping () -> Bool = { true }) {
        library.playChosen("film", fromStart: fromStart, wanted: wanted, failed: { self.failure = $0 }) {
            self.opened = ($0, $1)
        }
    }

    private var plays: [[String: Any]] { requests.filter { $0["action"] as? String == "play" } }

    func testAChosenFilmOpensWithItsTitleWhereItStopped() {
        choose()
        XCTAssertEqual(failure, "Sign in to Jellyfin on the player.")
        failure = nil
        library.connect(password: "fixture")
        answer = { _ in JellyfinReply(stream: "okpjellyfin://1/Film.mkv", canResume: true) }
        choose()
        XCTAssertEqual(opened?.start, 30)
        XCTAssertEqual(library.playbackTitle(for: opened?.source), Self.row, "the title and history of a click")
        choose(fromStart: true)
        XCTAssertEqual(opened?.start, 0)
        XCTAssertNil(failure)
    }

    private func twoVersions() throws -> JellyfinReply {
        JellyfinReply(versions: try JSONDecoder().decode(
            [JellyfinVersion].self, from: Data(#"[{"id":"a","label":"4K"},{"id":"b","label":"HD"}]"#.utf8)))
    }

    func testSeveralVersionsPlayTheFirstOneWhereItStoppedItself() throws {
        library.connect(password: "fixture")
        let two = try twoVersions()
        var place: Double? = 12
        answer = { $0["version"] == nil ? two : JellyfinReply(stream: "okpjellyfin://1/Film.mkv", resumeAt: place) }
        choose()
        XCTAssertEqual(plays.last?["version"] as? String, "a")
        XCTAssertEqual(opened?.start, 12)
        XCTAssertEqual(library.playbackEdition(for: opened?.source)?.version, "a")
        choose(fromStart: true)
        XCTAssertEqual(opened?.start, 0)
        // The 30 seconds of the list belong to a file that is gone (#1795).
        for unknown in [0, nil] as [Double?] {
            place = unknown
            opened = nil
            choose()
            XCTAssertEqual(opened?.start, 0)
        }
        XCTAssertNil(failure)
    }

    func testAPlaceClearedWhileTheVersionOpensDoesNotComeBack() throws {
        library.connect(password: "fixture")
        let two = try twoVersions()
        answer = { [unowned self] request in
            guard request["version"] != nil else { return two }
            library.clearViewingHistory()
            return JellyfinReply(stream: "okpjellyfin://1/Film.mkv", resumeAt: 30)
        }
        choose()
        XCTAssertEqual(opened?.start, 0)
        XCTAssertNil(failure)
    }

    func testAFailureReachesThePhoneAndLeavesTheOpenPage() {
        library.connect(password: "fixture")
        answer = { _ in JellyfinReply(error: "The file is gone.") }
        choose()
        XCTAssertEqual(failure, "The file is gone.")
        XCTAssertNil(library.selection)
        XCTAssertNil(opened)
        failure = nil
        choose(wanted: { false })
        XCTAssertNotNil(failure)
        XCTAssertEqual(plays.count, 1, "a replaced choice asks the server nothing")
    }
}

/// The real player, session, library client and server against the synthetic Jellyfin,
/// with a phone on loopback. No window, no sound, no network.
@MainActor
final class RemotePlayerEndToEndTests: XCTestCase {
    /// An account that only counts how often its cookies are read.
    private final class CountedAccount: YouTubeWebAccessing {
        var playbackAuthorized = true
        var exports = 0
        func exportCookies(completion: @escaping ([WebCookie]) -> Void) { exports += 1; completion([]) }
        func mintPoToken(videoId: String, completion: @escaping (MintedPoToken?) -> Void) { completion(nil) }
        func store(cookies: [WebCookie], completion: @escaping () -> Void) { completion() }
        func accountChannel(completion: @escaping (String?) -> Void) { completion(nil) }
        func store(accountChannel: String?, completion: @escaping () -> Void) { completion() }
        func presentSignIn(completion: @escaping (Bool) -> Void) { completion(false) }
        func signOut(completion: @escaping () -> Void) { completion() }
    }

    /// The YouTube page's own list of what was watched.
    private final class WatchedPage: YouTubePageServing {
        var operations: [String] = []
        func send(_ request: [String: Any], reply: @escaping (Data?) -> Void) {
            operations.append(request["op"] as? String ?? "")
            reply(nil)
        }
    }

    private var root: URL!
    private var client: SessionClient!
    private var app: PlayerApp!
    private var jellyfin: Process?
    private let jellyfinInput = Pipe()

    override func setUp() async throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-remote-e2e-\(UUID().uuidString)")
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        client = try SessionClient(config: config)
        app = PlayerApp()
        app.remotePresentsWindows = false
        app.settings = PlayerSettings(updateDefaults: nil)
        app.window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: true)
        app.window.contentView = app.makeDropTarget(content: NSView())
        app.system = SystemIntegration(session: { _ in .noOp }, open: { _ in }, nowPlayingCenter: RecordingNowPlayingCenter(),
                                       remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                       recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
        app.client = client
        client.onBatch = { [weak app] batch in app?.sessionChanged(batch) }
        app.jellyfinLibrary.configureHistory(directory: root.appendingPathComponent("config"),
                                             dataDirectory: root.appendingPathComponent("data"),
                                             cacheDirectory: root.appendingPathComponent("cache"))
        app.connectRemoteControl(config, options: .loopback)
        XCTAssertNil(app.remote.setEnabled(true))
    }

    override func tearDown() async throws {
        app.shutdown()
        app = nil
        client = nil
        try? jellyfinInput.fileHandleForWriting.close()
        jellyfin?.waitUntilExit()
        try? FileManager.default.removeItem(at: root)
    }

    private func wait(_ what: String, _ done: () async -> Bool) async throws {
        let end = Date().addingTimeInterval(15)
        while !(await done()) {
            guard Date() < end else {
                let now = client.store.snapshot
                XCTFail("\(what); the player is \(now.status) at \(now.timePos ?? -1), \(app.statusLayer.display)")
                throw CancellationError()
            }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
    }

    func testThePhonesHearOfAReplacedAccountWithThePage() async throws {
        let account = CountedAccount()
        app.youTubeAccess = YouTubeAccessController(web: account)
        app.connectYouTubePage(SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos),
                                             dataDir: root.appendingPathComponent("data").path,
                                             configDir: root.appendingPathComponent("config").path,
                                             cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
                                             mpvOptions: []))
        XCTAssertNotNil(app.remote.port)
        let before = account.exports
        try XCTUnwrap(app.youTubeAccess.onAccountReplaced)()
        XCTAssertEqual(account.exports, before + 1)
    }

    private func pair() async throws -> LoopbackPhone {
        let phone = LoopbackPhone(port: try XCTUnwrap(app.remote.port))
        _ = await phone.startPairing(name: "Phone")
        try await wait("the code shows") { app.remote.pairingPanel != nil }
        let panel = try XCTUnwrap(app.remote.pairingPanel as? RemotePairingPanel)
        XCTAssertFalse(panel.window.isVisible)
        let reply = await phone.enter(panel.codeLabel.stringValue)
        XCTAssertEqual(reply?.status, 200)
        return phone
    }

    /// Silence of `seconds`, which every decoder reads.
    private func makeMedia(seconds: UInt32) throws -> URL {
        let samples = seconds * 8_000
        func field(_ value: UInt32) -> Data { withUnsafeBytes(of: value.littleEndian) { Data($0) } }
        var wave = Data("RIFF".utf8) + field(36 + samples) + Data("WAVEfmt ".utf8) + field(16)
        wave += Data([1, 0, 1, 0]) + field(8_000) + field(8_000) + Data([1, 0, 8, 0]) + Data("data".utf8) + field(samples)
        wave += Data(repeating: 128, count: Int(samples))
        let file = root.appendingPathComponent("silence.wav")
        try wave.write(to: file)
        return file
    }

    /// `delay`: how long the server takes to say which files a film has.
    private func signIn(_ media: URL, seconds: UInt32, delay: Double = 0) async throws {
        let script = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../scripts/tests/serve-fake-jellyfin.py").standardizedFileURL
        let server = Process(), output = Pipe()
        server.executableURL = URL(fileURLWithPath: "/usr/bin/python3")
        server.arguments = [script.path, media.path, "\(seconds)", "\(delay)"]
        server.standardInput = jellyfinInput
        server.standardOutput = output
        try server.run()
        jellyfin = server
        let port = String(decoding: output.fileHandleForReading.availableData, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        app.jellyfinLibrary.server = "http://127.0.0.1:\(port)"
        try await signIn(as: "Viewer")
    }

    private func signIn(as name: String) async throws {
        app.jellyfinLibrary.username = name
        app.jellyfinLibrary.connect(password: "fixture", allowLANHTTP: true)
        try await wait("the library signs in: \(app.jellyfinLibrary.problem ?? "")") {
            app.jellyfinLibrary.user != nil && !app.jellyfinLibrary.applyingVisibility
        }
    }

    func testAFilmKeepsItsSubtitlesAndDelayUntilItIsOpenedAgain() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        var subtitles: [TrackChoice] {
            guard case .tracks(let view)? = client.query(.tracks) else { return [] }
            return view.subtitles
        }
        func film(_ id: String = "c30fc5b63d8e4a96a5a930e70298a452") async throws {
            let before = client.store.snapshot.source
            app.jellyfinLibrary.playChosen(id, fromStart: true, wanted: { true },
                                           failed: { XCTFail($0) }) { [app] in _ = app?.play($0, resumeFrom: $1) }
            try await wait("both server tracks are in the menu") {
                client.store.snapshot.source != before && subtitles.count == 3
            }
        }
        app.tracks.dispatch = { [client] in client!.dispatch($0) }
        app.followSubtitleCommands(of: client)
        try await film()
        XCTAssertEqual(subtitles.first(where: \.selected)?.id, nil)
        let russian = try XCTUnwrap(subtitles.last)
        XCTAssertTrue(russian.label.contains("Русский"), russian.label)
        app.tracks.choose(.select(kind: .subtitle, id: russian.id))
        for _ in 0..<40 { app.tracks.run(TrackMenus.delayBack) }
        try await wait("both are taken") { subtitles.last?.selected == true && abs(client.store.snapshot.subtitleDelay + 2) < 0.001 }
        try await film()
        XCTAssertEqual(subtitles.count, 3, "the file the player has is taken, not loaded again")
        try await wait("both are back") { subtitles.last?.selected == true && abs(client.store.snapshot.subtitleDelay + 2) < 0.001 }
        // Something else in another film, so that the last choice is not the one of this film.
        let library = app.jellyfinLibrary
        library.openLibrary(try XCTUnwrap(library.libraries.first { $0.title == "Shows" }))
        for title in ["Midnight Line", "Season 1"] {
            try await wait(title) { library.directory?.entries.contains { $0.title == title } == true }
            library.openFolder(try XCTUnwrap(library.directory?.entries.first { $0.title == title }))
        }
        try await wait("the episode") { library.directory?.entries.first?.id == "5f7f511162bd420abe5bf5d3d76b28fb" }
        try await film("5f7f511162bd420abe5bf5d3d76b28fb")
        let other = subtitles[1]
        XCTAssertNotEqual(other.label, russian.label)
        app.tracks.choose(.select(kind: .subtitle, id: other.id))
        try await wait("the other language") { subtitles[1].selected }
        app.jellyfinLibrary.signOut()
        try await wait("the film leaves with its account") { app.jellyfinLibrary.user == nil }
        try await signIn(as: "Another")
        try await film()
        try await Task.sleep(nanoseconds: 500_000_000)
        XCTAssertEqual(subtitles.first(where: \.selected)?.label, other.label,
                       "the last choice belongs to the player, the choice for a film to its account")
        XCTAssertEqual(client.store.snapshot.subtitleDelay, 0)
        client.dispatch(.selectTrack(kind: .subtitle, id: russian.id)) // as Settings does
        try await wait("Russian") { subtitles.last?.selected == true }
        client.dispatch(.selectTrack(kind: .subtitle, id: nil))
        try await wait("Off") { subtitles.first?.selected == true }
        client.dispatch(.subtitles(action: .updateSettings(defaultLanguage: "ru,rus")))
        try await film()
        try await Task.sleep(nanoseconds: 500_000_000)
        XCTAssertEqual(subtitles.first(where: \.selected)?.label, "Off")
        app.jellyfinLibrary.signOut()
        try await wait("the third account") { app.jellyfinLibrary.user == nil }
        try await signIn(as: "Third")
        try await film()
        try await wait("the preferred language") { subtitles.last?.selected == true }
        let listing = await JellyfinSubtitleReply.read(try XCTUnwrap(client.store.snapshot.source?.location), -1)
        let key = try XCTUnwrap(app.jellyfinLibrary.subtitleFilm(listing).key)
        XCTAssertNil(app.jellyfinSubtitleMemory.choice(for: key), "what the player chose is no choice of the viewer")
        let folder = root.appendingPathComponent("choices")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let file = folder.appendingPathComponent("film.json")
        app.jellyfinSubtitleMemory.file = file
        client.dispatch(.selectTrack(kind: .subtitle, id: russian.id))
        try await wait("it is on the disk") { FileManager.default.fileExists(atPath: file.path) }
        let saved = String(decoding: try Data(contentsOf: file), as: UTF8.self)
        XCTAssertTrue(saved.contains("rus"), saved)
    }

    func testTheChoiceOnThePageOfAFilmGoesBeforeTheRememberedOneAndTheLanguageOfSettings() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        app.tracks.dispatch = { [client] in client!.dispatch($0) }
        app.followSubtitleCommands(of: client)
        let library = app.jellyfinLibrary
        var shown: String? {
            guard case .tracks(let view)? = client.query(.tracks) else { return nil }
            return view.subtitles.first(where: \.selected)?.label
        }
        var count: Int {
            guard case .tracks(let view)? = client.query(.tracks) else { return 0 }
            return view.subtitles.count
        }
        /// What is on the screen once every track of the server is in the menu.
        func settled(after source: MediaSource?) async throws -> String? {
            try await wait("the film opens with its tracks") { client.store.snapshot.source != source && count == 3 }
            try await Task.sleep(nanoseconds: 500_000_000)
            return shown
        }
        var before = client.store.snapshot.source
        library.playChosen("c30fc5b63d8e4a96a5a930e70298a452", fromStart: true, wanted: { true },
                           failed: { XCTFail($0) }) { [app] in _ = app?.play($0, resumeFrom: $1) }
        _ = try await settled(after: before)
        guard case .tracks(let view)? = client.query(.tracks) else { return XCTFail("no tracks") }
        app.tracks.choose(.select(kind: .subtitle, id: view.subtitles[1].id))
        try await wait("Hebrew is taken") { shown?.contains("עברית") == true }
        let id = try XCTUnwrap(library.playbackTitle(for: client.store.snapshot.source)).id
        /// Open the page, choose there (nil is Automatic) and play.
        func play(_ choice: Int?, next: Bool = false) async throws -> String? {
            before = client.store.snapshot.source
            // Its place moves on while it plays, and a page belongs to the row that is listed now.
            let film = try XCTUnwrap((library.viewingHistory + library.items).first { $0.id == id })
            library.selection = nil
            library.selection = film
            try await wait("the page knows the file") {
                library.loadDetails(film) // as the page does when it appears
                return library.chosen?.revision != nil
            }
            library.subtitleIndex = choice
            if next {
                library.playNext = { [app] in app?.queueNext(fromLibrary: $0) }
                library.queueNext(film)
                try await wait("it is queued: \(library.problem ?? "")") { library.isUpNext(film) }
                client.dispatch(.playlist(action: .next))
            } else {
                library.play(film, fromStart: true) { [app] in _ = app?.play($0, resumeFrom: $1) }
            }
            return try await settled(after: before)
        }
        var now = try await play(1)
        XCTAssertFalse(now == "Off" || now?.contains("עברית") == true, "Russian of the page, not the remembered Hebrew: \(now ?? "-")")
        now = try await play(nil)
        XCTAssertEqual(now?.contains("Русский"), true, "it is remembered as a choice of the viewer: \(now ?? "-")")
        client.dispatch(.subtitles(action: .updateSettings(defaultLanguage: "ru,rus")))
        now = try await play(-1)
        XCTAssertEqual(now, "Off", "Off of the page, not the language of Settings")
        now = try await play(nil)
        XCTAssertEqual(now, "Off", "and it is remembered")
        now = try await play(0, next: true)
        XCTAssertFalse(now == "Off" || now?.contains("Русский") == true, "Play Next has the choice of its page: \(now ?? "-")")
    }

    private var subtitles: [TrackChoice] {
        guard case .tracks(let view)? = client.query(.tracks) else { return [] }
        return view.subtitles
    }

    /// A row of a playlist is opened by the decoder itself, which asks the server first. The film is
    /// `opening` all that time and says nothing of its subtitles yet.
    func testAFilmThatTakesLongToOpenStillGetsTheLanguageOfSettings() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120, delay: 0.7)
        client.dispatch(.subtitles(action: .updateSettings(defaultLanguage: "ru,rus")))
        app.followSubtitleCommands(of: client)
        let item = try XCTUnwrap(UUID(uuidString: "c30fc5b6-3d8e-4a96-a5a9-30e70298a452"))
        let film = SavedPlaylistSource.jellyfin(profile: try XCTUnwrap(app.jellyfinLibrary.playlistProfile), item: item,
                                                edition: "911e248912bd4b6698692c0fc76d6bb8")
        for row in 0..<2 {
            let before = client.store.snapshot.source
            try await app.playSavedPlaylist(SavedPlaylist(id: UUID(), label: "Evening", content: .snapshot(entries: [.init(label: "Film", source: film)])))
            // `opening` passes, and a busy Mac can miss it, so what stays is waited for.
            try await wait("its tracks are in the menu") {
                client.store.snapshot.source != before && client.store.snapshot.status == .playing && subtitles.count == 3
            }
            try await wait("Russian plays, row \(row)") { subtitles.last?.selected == true }
        }
        // The same row again, at the same address.
        let address = client.store.snapshot.source
        client.dispatch(.setPlaybackSettings(repeat: .one))
        // A busy Mac can miss the last second, so the middle is what is seen before the end.
        client.dispatch(.seek(seconds: 60, mode: .absolute, precision: .exact))
        try await wait("it is in the middle") { (client.store.snapshot.timePos ?? 0) >= 60 }
        client.dispatch(.seek(seconds: 119, mode: .absolute, precision: .exact))
        try await wait("it begins again") { client.store.snapshot.status == .playing && (client.store.snapshot.timePos ?? 99) < 60 }
        XCTAssertEqual(client.store.snapshot.source, address)
        try await wait("its tracks are there again") { subtitles.count == 3 }
        try await wait("and Russian plays") { subtitles.last?.selected == true }
    }

    /// The film before is still closing when the next one is announced, and until libmpv asks for
    /// its stream nobody knows of it.
    func testTheChoiceOnAPageIsNotLostWhileAnotherFilmGivesWay() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        client.dispatch(.subtitles(action: .updateSettings(defaultLanguage: "ru,rus")))
        app.followSubtitleCommands(of: client)
        let store = client.store
        var early = 0
        app.jellyfinSubtitleListing = JellyfinSubtitleListing { @MainActor source in
            guard store.snapshot.status != .opening else { early += 1; return nil }
            return await JellyfinSubtitleReply.read(source, -1)
        }
        let library = app.jellyfinLibrary, id = "c30fc5b63d8e4a96a5a930e70298a452"
        library.playChosen(id, fromStart: true, wanted: { true }, failed: { XCTFail($0) }) { [app] in _ = app?.play($0, resumeFrom: $1) }
        try await wait("the first film plays in Russian") { subtitles.count == 3 && subtitles.last?.selected == true }
        for choice in [-1, 0] {
            let before = client.store.snapshot.source
            let film = try XCTUnwrap((library.viewingHistory + library.items).first { $0.id == id })
            library.selection = nil
            library.selection = film
            try await wait("the page knows the file") {
                library.loadDetails(film)
                return library.chosen?.revision != nil
            }
            library.subtitleIndex = choice
            library.play(film, fromStart: true) { [app] in _ = app?.play($0, resumeFrom: $1) }
            try await wait("the next one opens with its tracks") { client.store.snapshot.source != before && subtitles.count == 3 }
            try await Task.sleep(nanoseconds: 500_000_000)
            let shown = subtitles.first(where: \.selected)?.label
            XCTAssertEqual(shown, choice == -1 ? "Off" : "עברית · Jellyfin")
        }
        // The one from the page has the name of the server's tracks wherever it is seen.
        let names: Set = ["Off", "עברית · Jellyfin", "Русский · Jellyfin"]
        XCTAssertEqual(Set(subtitles.map(\.label)), names)
        app.tracks.query = { [client] in if case .tracks(let view)? = client!.query(.tracks) { return view }; return nil }
        let menu = app.tracks.menuItems(.subtitle).map(\.title)
        XCTAssertTrue(names.isSubset(of: menu), "\(menu)")
        XCTAssertFalse(menu.contains { $0.contains(".srt") }, "\(menu)")
        guard case .subtitleSettings(let settings)? = client.query(.subtitleSettings) else { return XCTFail("no settings") }
        XCTAssertEqual(Set(settings.primaryTracks.map(\.label)), names)
        let source = try XCTUnwrap(store.snapshot.source)
        let services = SubtitleServicesModel(source: source, duration: 120, page: .search, current: { source.location }, privacy: { false },
                                             attach: { _ in false }, playbackFiles: app.jellyfinSubtitleFiles, playbackStore: store,
                                             send: { _ in .init() })
        await services.loadServerTracks()
        XCTAssertEqual(services.serverTrackStatus.inMenu.map(\.label), ["עברית", "Русский"])
        XCTAssertEqual(services.serverTrackStatus.onServer, [])
        XCTAssertEqual(early, 0, "a film that opens is not asked")
    }

    /// The private session begins before the player has told of the choice.
    func testAChoiceRightBeforeAPrivateSessionIsKept() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        app.followSubtitleCommands(of: client)
        app.jellyfinLibrary.playChosen("c30fc5b63d8e4a96a5a930e70298a452", fromStart: true, wanted: { true },
                                       failed: { XCTFail($0) }) { [app] in _ = app?.play($0, resumeFrom: $1) }
        try await wait("both server tracks are in the menu") { subtitles.count == 3 }
        try await Task.sleep(nanoseconds: 500_000_000)
        let listing = await JellyfinSubtitleReply.read(try XCTUnwrap(client.store.snapshot.source?.location), -1)
        let key = try XCTUnwrap(app.jellyfinLibrary.subtitleFilm(listing).key)
        client.dispatch(.selectTrack(kind: .subtitle, id: subtitles[2].id))
        client.dispatch(.setSubtitleDelay(seconds: -2))
        client.dispatch(.history(action: .setPrivate(enabled: true)))
        XCTAssertEqual(app.jellyfinSubtitleMemory.choice(for: key)?.pick, .sidecar(index: 1, language: "rus"))
        XCTAssertEqual(app.jellyfinSubtitleMemory.choice(for: key)?.delay, -2)
    }

    /// Nothing is loaded by itself, and the film begins again at the same address.
    func testAFileThatTheViewerTookComesBackWhenTheFilmRepeats() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        client.dispatch(.subtitles(action: .updateSettings(autoLoadExternal: false)))
        app.followSubtitleCommands(of: client)
        // A row of a playlist keeps its address.
        let item = try XCTUnwrap(UUID(uuidString: "c30fc5b6-3d8e-4a96-a5a9-30e70298a452"))
        let film = SavedPlaylistSource.jellyfin(profile: try XCTUnwrap(app.jellyfinLibrary.playlistProfile), item: item,
                                                edition: "911e248912bd4b6698692c0fc76d6bb8")
        try await app.playSavedPlaylist(SavedPlaylist(id: UUID(), label: "Evening", content: .snapshot(entries: [.init(label: "Film", source: film)])))
        try await wait("the film plays") { client.store.snapshot.status == .playing && client.store.snapshot.duration != nil }
        let address = try XCTUnwrap(client.store.snapshot.source?.location)
        // As Get Subtitles does.
        let reply = await JellyfinSubtitleReply.read(address, 1)
        let written = await JellyfinSubtitleFile.write(try XCTUnwrap(reply?.srt), for: .init(index: 1, language: "rus"))
        let file = try XCTUnwrap(written)
        app.jellyfinSubtitleFiles.keep(file, index: 1, at: address)
        client.dispatch(.addSubtitle(path: file.url.path))
        try await wait("it is on") { subtitles.count == 2 && subtitles[1].selected }
        client.dispatch(.setPlaybackSettings(repeat: .one))
        client.dispatch(.seek(seconds: 60, mode: .absolute, precision: .exact))
        try await wait("it is in the middle") { (client.store.snapshot.timePos ?? 0) >= 60 }
        client.dispatch(.seek(seconds: 119, mode: .absolute, precision: .exact))
        try await wait("it begins again") { client.store.snapshot.status == .playing && (client.store.snapshot.timePos ?? 99) < 60 }
        XCTAssertEqual(client.store.snapshot.source?.location, address)
        try await wait("Russian is on again") { subtitles.count == 2 && subtitles[1].selected }
    }

    func testASavedPlaylistAndTheLibraryShareTheChoiceOfAFilm() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        app.tracks.dispatch = { [client] in client!.dispatch($0) }
        app.followSubtitleCommands(of: client)
        let library = app.jellyfinLibrary, id = "c30fc5b63d8e4a96a5a930e70298a452"
        func opened(after source: MediaSource?) async throws {
            try await wait("the film opens with its tracks") { client.store.snapshot.source != source && subtitles.count == 3 }
        }
        func fromLibrary() async throws {
            let before = client.store.snapshot.source
            library.playChosen(id, fromStart: true, wanted: { true }, failed: { XCTFail($0) }) { [app] in _ = app?.play($0, resumeFrom: $1) }
            try await opened(after: before)
        }
        func fromPlaylist() async throws {
            let before = client.store.snapshot.source
            let uuid = try XCTUnwrap(UUID(uuidString: "c30fc5b6-3d8e-4a96-a5a9-30e70298a452"))
            let film = SavedPlaylistSource.jellyfin(profile: try XCTUnwrap(library.playlistProfile), item: uuid,
                                                    edition: "911e248912bd4b6698692c0fc76d6bb8")
            try await app.playSavedPlaylist(SavedPlaylist(id: UUID(), label: "Evening", content: .snapshot(entries: [.init(label: "Film", source: film)])))
            try await opened(after: before)
        }
        try await fromLibrary()
        app.tracks.choose(.select(kind: .subtitle, id: subtitles[2].id))
        app.tracks.run(TrackMenus.delayBack)
        try await wait("Russian and the delay are taken") { subtitles[2].selected && client.store.snapshot.subtitleDelay < 0 }
        try await fromPlaylist()
        try await wait("both are back in the playlist") { subtitles[2].selected && client.store.snapshot.subtitleDelay < 0 }
        client.dispatch(.subtitles(action: .updateSettings(defaultLanguage: "he,heb")))
        app.tracks.choose(.select(kind: .subtitle, id: nil))
        try await wait("Off is taken") { subtitles[0].selected }
        for opening in [fromPlaylist, fromLibrary] {
            try await opening()
            try await Task.sleep(nanoseconds: 500_000_000)
            XCTAssertEqual(subtitles.first(where: \.selected)?.label, "Off", "not the language of Settings")
        }
    }

    func testTheRememberedChoiceOfOneRowLeavesWhatTheViewerPickedForTheOthers() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        app.tracks.dispatch = { [client] in client!.dispatch($0) }
        app.followSubtitleCommands(of: client)
        let profile = try XCTUnwrap(app.jellyfinLibrary.playlistProfile)
        func play(_ films: [String]) async throws {
            let before = client.store.snapshot.source
            let rows = try films.map {
                SavedPlaylistEntry(label: "Film", source: .jellyfin(profile: profile, item: try XCTUnwrap(UUID(uuidString: $0)),
                                                                    edition: "911e248912bd4b6698692c0fc76d6bb8"))
            }
            try await app.playSavedPlaylist(SavedPlaylist(id: UUID(), label: "Evening", content: .snapshot(entries: rows)))
            try await opened(after: before)
        }
        func opened(after before: MediaSource?) async throws {
            try await wait("the row opens with its tracks") { client.store.snapshot.source != before && subtitles.count == 3 }
        }
        let film = "c30fc5b6-3d8e-4a96-a5a9-30e70298a452"
        try await play([film])
        app.tracks.choose(.select(kind: .subtitle, id: subtitles[2].id))
        try await wait("Russian is remembered") { subtitles[2].selected }
        client.dispatch(.subtitles(action: .updateSettings(defaultLanguage: "he,heb")))
        try await play(["5f7f5111-62bd-420a-be5b-f5d3d76b28fb", film, "6f7f5111-62bd-420a-be5b-f5d3d76b28fb"])
        try await wait("Hebrew of Settings") { subtitles[1].selected }
        app.tracks.choose(.select(kind: .subtitle, id: nil))
        let row = await JellyfinSubtitleReply.read(try XCTUnwrap(client.store.snapshot.source?.location), -1)
        let key = try XCTUnwrap(app.jellyfinLibrary.subtitleFilm(row).key)
        try await wait("Off, which is remembered") { subtitles[0].selected && app.jellyfinSubtitleMemory.choice(for: key)?.pick == .off }
        for (name, track) in [("Russian, its own", 2), ("Off, as in the first row", 0)] {
            let before = client.store.snapshot.source
            client.dispatch(.playlist(action: .next))
            try await opened(after: before)
            try await Task.sleep(nanoseconds: 700_000_000)
            XCTAssertEqual(subtitles.firstIndex(where: \.selected), track, name)
        }
        // Played again: the Off remembered for the first row is what the viewer wants of the others.
        try await play(["5f7f5111-62bd-420a-be5b-f5d3d76b28fb", "6f7f5111-62bd-420a-be5b-f5d3d76b28fb"])
        try await Task.sleep(nanoseconds: 700_000_000)
        XCTAssertTrue(subtitles[0].selected)
        let first = client.store.snapshot.source
        client.dispatch(.playlist(action: .next))
        try await opened(after: first)
        try await Task.sleep(nanoseconds: 700_000_000)
        XCTAssertTrue(subtitles[0].selected, "not the language of Settings")
    }

    func testAFileOfTheViewerHasItsNameAlsoWhenACueOfItIsLeftOut() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        app.tracks.dispatch = { [client] in client!.dispatch($0) }
        let good = "1\n00:00:01,000 --> 00:00:02,000\nA line\n\n", damaged = good + "2\n00:00:04,000 --> 00:00:03,000\nBack\n"
        // A name that tells the language, and one that does not.
        for name in ["Episode.rus.srt", "My lines.srt"] {
            var labels: [String?] = []
            for text in [good, damaged] {
                let before = client.store.snapshot.source
                app.jellyfinLibrary.playChosen("c30fc5b63d8e4a96a5a930e70298a452", fromStart: true, wanted: { true },
                                               failed: { XCTFail($0) }) { [app] in _ = app?.play($0, resumeFrom: $1) }
                try await wait("the film opens with its tracks") { client.store.snapshot.source != before && subtitles.count == 3 }
                let folder = root.appendingPathComponent(UUID().uuidString), file = folder.appendingPathComponent(name)
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
                try Data(text.utf8).write(to: file)
                let source = try XCTUnwrap(client.store.snapshot.source)
                let service = SubtitleServicesClient(stream: source.location)
                let model = SubtitleServicesModel(source: source, duration: 120, page: .search, current: { source.location }, privacy: { false },
                                                  attach: { [app] in if case .accepted? = app?.tracks.addSubtitle($0) { true } else { false } },
                                                  playbackFiles: app.jellyfinSubtitleFiles, playbackStore: client.store,
                                                  send: { await service.request($0) })
                await model.local(file)
                XCTAssertEqual(model.preview?.count, 1, model.problem ?? "")
                await model.save()
                XCTAssertNil(model.problem)
                try await wait("it is on") { subtitles.count == 4 && subtitles[3].selected }
                labels.append(subtitles[3].label)
            }
            XCTAssertEqual(labels[0], labels[1])
            XCTAssertTrue(labels[1]?.contains(name == "My lines.srt" ? "My lines" : "Russian") == true, "\(labels)")
        }
    }

    func testTheOfferedEpisodeOpensInTheLanguageOfTheOneBefore() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        app.tracks.dispatch = { [client] in client!.dispatch($0) }
        app.followSubtitleCommands(of: client)
        client.dispatch(.subtitles(action: .updateSettings(defaultLanguage: "he,heb")))
        let library = app.jellyfinLibrary
        let phone = try await pair()
        var row: [String: Any] = [:]
        for _ in ["the show", "its season", "the episode"] {
            let reply = await phone.get(row["id"].map { "/v1/browse?node=\($0)" } ?? "/v1/search?source=jellyfin&q=midnight")
            row = try XCTUnwrap((reply?.json["items"] as? [[String: Any]])?.first)
        }
        XCTAssertEqual(row["title"] as? String, "The Signal")
        _ = await phone.post("/v1/play", ["id": "a", "item": try XCTUnwrap(row["id"]), "start": "beginning"])
        try await wait("Hebrew of Settings") { subtitles.count == 3 && subtitles[1].selected }
        app.tracks.choose(.select(kind: .subtitle, id: subtitles[2].id))
        app.tracks.run(TrackMenus.delayBack)
        try await wait("Russian and the delay are taken") { subtitles[2].selected && client.store.snapshot.subtitleDelay < 0 }
        let before = client.store.snapshot.source
        client.dispatch(.seek(seconds: 119, mode: .absolute, precision: .exact))
        try await wait("the next one is offered") { library.nextEpisode?.title == "The Answer" }
        library.playNextEpisode { [app] in _ = app?.play($0, resumeFrom: $1) }
        try await wait("it opens") { client.store.snapshot.source != before && subtitles.count == 3 }
        try await wait("in Russian") { subtitles[2].selected }
        XCTAssertEqual(client.store.snapshot.subtitleDelay, 0)
    }

    func testAPhoneBrowsesTheLibraryAndItsChoicePlaysAsIfClicked() async throws {
        let media = try makeMedia(seconds: 120)
        try await signIn(media, seconds: 120)
        let phone = try await pair()
        let movies = await phone.get("/v1/browse?node=jellyfin.movies")
        let items = try XCTUnwrap(movies?.json["items"] as? [[String: Any]])
        let film = try XCTUnwrap(items.first { $0["title"] as? String == "Last Local" })

        let found = await phone.get("/v1/search?source=jellyfin&q=midnight")
        let show = try XCTUnwrap((found?.json["items"] as? [[String: Any]])?.first)
        XCTAssertEqual(show["title"] as? String, "Midnight Line")
        XCTAssertEqual(show["subtitle"] as? String, "TV show")
        let seasons = await phone.get("/v1/browse?node=\(try XCTUnwrap(show["id"] as? String))")
        XCTAssertEqual((seasons?.json["items"] as? [[String: Any]])?.first?["title"] as? String, "Season 1")

        app.navigation.browse(.library)
        let answer = await phone.post("/v1/play", ["id": "a", "item": try XCTUnwrap(film["id"]), "start": "resume"])
        XCTAssertEqual(answer?["status"], "opening")
        try await wait("the film plays") { client.store.snapshot.status == .playing && client.store.snapshot.duration != nil }
        XCTAssertNil(app.navigation.section, "the video shows, not the library over it")
        XCTAssertEqual(app.jellyfinLibrary.playbackTitle(for: client.store.snapshot.source)?.title, "Last Local")
        XCTAssertNil(app.jellyfinLibrary.selection)
        XCTAssertGreaterThanOrEqual(client.store.snapshot.timePos ?? 0, 29, "resumed")
        var state = await phone.get("/v1/state")
        XCTAssertEqual(state?["status"], "playing")
        XCTAssertEqual((state?.json["item"] as? [String: Any])?["title"] as? String, "Last Local")

        state = await phone.post("/v1/command", ["id": "b", "action": "pause"])
        XCTAssertEqual(state?["status"], "paused")
        state = await phone.post("/v1/command", ["id": "c", "action": "seek", "value": 60])
        XCTAssertEqual(try XCTUnwrap(state?.json["position"] as? Double), 60, accuracy: 3)
        state = await phone.post("/v1/command", ["id": "d", "action": "skip", "value": -20])
        XCTAssertEqual(try XCTUnwrap(state?.json["position"] as? Double), 40, accuracy: 3)
        _ = await phone.post("/v1/command", ["id": "e", "action": "volume", "value": 35])
        state = await phone.post("/v1/command", ["id": "f", "action": "mute", "value": true])
        XCTAssertEqual(state?.json["muted"] as? Bool, true)
        XCTAssertEqual(state?.json["volume"] as? Int, 35)
        state = await phone.post("/v1/command", ["id": "g", "action": "mute", "value": false])
        XCTAssertEqual(state?.json["muted"] as? Bool, false)
        try await wait("the level comes back") { client.store.snapshot.volume == 35 }

        // Again from the beginning: a new source although it is the same film.
        _ = await phone.post("/v1/play", ["id": "h", "item": try XCTUnwrap(film["id"]), "start": "beginning"])
        try await wait("the film starts over") {
            client.store.snapshot.status == .playing && (client.store.snapshot.timePos ?? 99) < 20
        }
        state = await phone.post("/v1/command", ["id": "i", "action": "stop"])
        XCTAssertEqual(state?["status"], "idle")
        XCTAssertNotNil(app.navigation.section, "back in the library")
    }

    func testAPhoneFindsAShowAndItsEpisodePlaysWhereItStopped() async throws {
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        let phone = try await pair()
        func first(_ path: String) async throws -> [String: Any] {
            let reply = await phone.get(path)
            return try XCTUnwrap((reply?.json["items"] as? [[String: Any]])?.first, path)
        }
        let show = try await first("/v1/search?source=jellyfin&q=midnight")
        let season = try await first("/v1/browse?node=\(try XCTUnwrap(show["id"] as? String))")
        let episode = try await first("/v1/browse?node=\(try XCTUnwrap(season["id"] as? String))")
        XCTAssertEqual(episode["title"] as? String, "The Signal")
        XCTAssertEqual(episode["subtitle"] as? String, "S1 E2")

        let answer = await phone.post("/v1/play", ["id": "a", "item": try XCTUnwrap(episode["id"]), "start": "resume"])
        XCTAssertEqual(answer?["status"], "opening")
        try await wait("the episode plays") {
            client.store.snapshot.status == .playing && (client.store.snapshot.timePos ?? 0) >= 29
        }
        let title = app.jellyfinLibrary.playbackTitle(for: client.store.snapshot.source)
        XCTAssertEqual(title?.title, "The Signal")
        XCTAssertEqual(title?.series, "Midnight Line")
        let state = await phone.get("/v1/state")
        XCTAssertEqual(state?["status"], "playing")
        XCTAssertEqual((state?.json["item"] as? [String: Any])?["title"] as? String, "The Signal")
    }

    func testAPhonesFilmStopsWithTheAdultSettingThoughLibraryWasNeverOpen() async throws {
        app.configureJellyfinSignIn(directory: root.appendingPathComponent("config"))
        app.jellyfinLibrary.hintCache = { nil } // The launch names the cache of the installed app.
        try await signIn(try makeMedia(seconds: 120), seconds: 120)
        app.jellyfinLibrary.setShowAdult(true)
        try await wait("everything is listed") { !app.jellyfinLibrary.applyingVisibility }
        XCTAssertTrue(app.jellyfinLibrary.showAdult)
        let phone = try await pair()
        let movies = await phone.get("/v1/browse?node=jellyfin.movies")
        let film = try XCTUnwrap((movies?.json["items"] as? [[String: Any]])?.first)
        _ = await phone.post("/v1/play", ["id": "a", "item": try XCTUnwrap(film["id"]), "start": "beginning"])
        try await wait("the film plays") { client.store.snapshot.status == .playing }
        XCTAssertNil(app.jellyfinHost)

        app.jellyfinLibrary.setShowAdult(false)
        try await wait("the film is closed") { client.store.snapshot.source == nil }
        XCTAssertFalse(app.jellyfinLibrary.libraryVisible())
        app.navigation.browse(.library)
        XCTAssertTrue(app.jellyfinLibrary.libraryVisible())
    }

    func testSubscriptionsNeedTheAccountAndAPrivateSessionHangsUp() async throws {
        let phone = try await pair()
        let feed = await phone.get("/v1/browse?node=youtube.subscriptions")
        XCTAssertEqual(feed?.status, 503)
        XCTAssertEqual((feed?.json["error"] as? [String: Any])?["message"] as? String,
                       "Sign in to YouTube on the player to see subscriptions.")
        client.dispatch(.history(action: .setPrivate(enabled: true)))
        XCTAssertFalse(app.remote.running)
        let silent = await phone.get("/v1/info")
        XCTAssertNil(silent)
        client.dispatch(.history(action: .setPrivate(enabled: false)))
        XCTAssertTrue(app.remote.running)
    }

    /// One pass of the player over the event, with whatever the store was given to play.
    private func turnPrivateSession(_ enabled: Bool) {
        let batch = EventBatch(schemaVersion: 1, events: [.history(event: .privateSession(enabled: enabled))])
        client.store.apply(batch)
        app.sessionChanged(batch)
    }

    func testTheAlbumOfAPrivateSessionStopsBeforeThePhonesComeBack() throws {
        turnPrivateSession(true)
        XCTAssertFalse(app.remote.running)
        let song = try JSONDecoder().decode(JellyfinNode.self, from: Data(
            #"{"id":"song","title":"Private Song","kind":"Audio","folder":false}"#.utf8))
        let music = app.jellyfinLibrary.musicSession
        music.track = song
        client.store.replace(with: SessionSnapshot(status: .paused, source: MediaSource(kind: .local, location: "/m/film.mkv")))
        var reachable: Bool?
        let presence = music.onPresenceChange
        music.onPresenceChange = { [unowned self] playing in
            if !playing { reachable = app.remote.running }
            presence(playing)
        }
        turnPrivateSession(false)
        XCTAssertNil(app.jellyfinLibrary.musicTrack)
        XCTAssertEqual(reachable, false, "a phone could have read the song")
        XCTAssertTrue(app.remote.running)
    }

    func testAVideoThatPlaysWhenItsPrivateSessionEndsIsNotNotedAsWatched() {
        let page = WatchedPage()
        app.browser.chrome.youTube = YouTubePageModel(service: page, account: nil, isPrivate: false)
        turnPrivateSession(true)
        let video = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=vidLegacy01")
        let playing = SessionSnapshot(status: .playing, source: video, timePos: 50, duration: 100)
        var queue = PlaylistState(guest: true, items: [PlaylistEntry(source: video, title: "Video")], currentIndex: 0)
        client.store.replace(with: playing)
        client.store.replace(playlist: queue)
        turnPrivateSession(false)
        XCTAssertFalse(page.operations.contains("progress"), "\(page.operations)")
        // The same video, opened anew.
        queue.guest = nil
        client.store.replace(with: playing)
        client.store.replace(playlist: queue)
        app.sessionChanged(EventBatch(schemaVersion: 1, events: []))
        XCTAssertEqual(page.operations.filter { $0 == "progress" }.count, 1)
    }

    func testAnAddressTheSessionRefusesIsAFailureForThePhone() {
        var failure: String?
        let media = PhonePlay.Media(source: .youtube, item: nil, url: "not an address")
        app.play(PhonePlay(id: "r", title: "", media: media, resume: true), wanted: { true }) { failure = $0 }
        XCTAssertNotNil(failure)
        XCTAssertEqual(client.store.snapshot.status, .idle)
    }
}
