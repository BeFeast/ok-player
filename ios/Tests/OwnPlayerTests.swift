import XCTest
@testable import RemoteKit

/// The player inside the app, as the link sees it.
private actor FakeOwn: PlayerCalls {
    private(set) var commands: [PlayerAction] = []
    private(set) var plays: [PlayRequest] = []
    var status = PlaybackStatus.playing
    /// Jellyfin takes its time to open a film.
    private var isSlow = false
    private var waiting: CheckedContinuation<Void, Never>?
    private var refusal: PlayerFault?

    func beSlow() { isSlow = true }
    func answer(_ refusal: PlayerFault? = nil) {
        self.refusal = refusal
        isSlow = false
        waiting?.resume()
        waiting = nil
    }

    func state() async throws -> PlayerState { PlayerState(status: status, item: NowPlayingItem(title: "Own film"), position: 5, duration: 100) }
    func browse(node: String?, cursor: String?) async throws -> BrowsePage {
        BrowsePage(title: node ?? "top", layout: .list, items: [BrowseItem(id: "v", kind: .video, title: "Own film")])
    }
    func search(source: String, text: String, cursor: String?) async throws -> BrowsePage {
        throw PlayerFault(status: 503, code: "unavailable", message: "Choose the libraries first.")
    }
    func artwork(path: String) async throws -> Data { Data(path.utf8) }
    func command(_ command: PlayerCommand) async throws -> PlayerState {
        commands.append(command.action)
        if command.action == .stop { status = .idle }
        return try await state()
    }
    func play(_ request: PlayRequest) async throws -> PlayerState {
        plays.append(request)
        if isSlow { await withCheckedContinuation { waiting = $0 } }
        if let refusal { throw refusal }
        return try await state()
    }
}

/// It shows a picture and plays a film only when it listed them since it started.
private actor Forgetful: PlayerCalls {
    private var hasListed = false
    private(set) var plays: [String] = []
    private(set) var lists = 0
    private var gate: Gate?

    /// With a gate the next list stays on its way until that opens.
    func startsAgain(_ gate: Gate? = nil) {
        hasListed = false
        self.gate = gate
    }
    private func check() throws { if !hasListed { throw PlayerFault(status: 404, code: "not_found", message: "This list is out of date. Open it again.") } }

    func state() async throws -> PlayerState { PlayerState(status: .idle, position: 0) }
    func browse(node: String?, cursor: String?) async throws -> BrowsePage {
        lists += 1
        await gate?.wait()
        hasListed = true
        return BrowsePage(title: "Movies", layout: .posters, items: [
            BrowseItem(id: "film", kind: .video, title: "Film", artwork: "/v1/artwork?id=film"),
            BrowseItem(id: "other", kind: .video, title: "Other"),
        ])
    }
    func search(source: String, text: String, cursor: String?) async throws -> BrowsePage { try await browse(node: nil, cursor: nil) }
    func artwork(path: String) async throws -> Data { try check(); return Data(path.utf8) }
    func command(_ command: PlayerCommand) async throws -> PlayerState { try await state() }
    func play(_ request: PlayRequest) async throws -> PlayerState {
        try check()
        plays.append(request.item)
        return try await state()
    }
}

/// Holds an answer back.
private actor Gate {
    private var isOpen = false
    private var waiting: [CheckedContinuation<Void, Never>] = []
    func wait() async { if !isOpen { await withCheckedContinuation { waiting.append($0) } } }
    func open() {
        isOpen = true
        waiting.forEach { $0.resume() }
        waiting = []
    }
}

@MainActor
final class OwnPlayerTests: XCTestCase {
    private let desk = RememberedPlayer(id: "p1", name: "Desk", addresses: [PlayerAddress(host: "192.0.2.10")])

    func testAFilmThatWasGivenUpWhileItsListWasReadDoesNotStart() async throws {
        let calls = Forgetful()
        let own = OwnPlayer(calls: calls)
        let link = PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), secrets: PlayerSecrets(MemoryItems()), own: own)
        link.choose(own.player)
        _ = await eventually { link.phase == .connected }
        let films = try await link.browse(node: "movies").items
        let gate = Gate()
        await calls.startsAgain(gate)
        link.play(films[0])
        for _ in 0..<500 where await calls.lists < 2 { try await Task.sleep(for: .milliseconds(10)) }
        link.play(films[1])
        await gate.open()
        for _ in 0..<500 where await calls.plays.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        let plays = await calls.plays
        XCTAssertEqual(plays, ["other"])
        XCTAssertNil(link.notice)
        link.suspend()
    }

    func testCoversAndFilmsOfAListOutliveANewStartOfThePlayer() async throws {
        let calls = Forgetful()
        let own = OwnPlayer(calls: calls)
        let link = PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), secrets: PlayerSecrets(MemoryItems()), own: own)
        link.choose(own.player)
        _ = await eventually { link.phase == .connected }
        let film = try await link.browse(node: "movies").items[0]
        await calls.startsAgain()
        link.resume()
        _ = await eventually { link.connections == 2 }
        let cover = try await link.artwork(path: film.artwork!, turns: Turns(1))
        XCTAssertEqual(cover, Data("/v1/artwork?id=film".utf8))
        await calls.startsAgain()
        link.play(film)
        for _ in 0..<500 where await calls.plays.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        let plays = await calls.plays
        XCTAssertEqual(plays, ["film"])
        XCTAssertNil(link.notice)
        link.suspend()
    }

    func testChangingBetweenThisPhoneAndAComputerStopsNothingAndKeepsThePairing() async {
        let memory = PlayerMemory(defaults: freshDefaults())
        memory.save(desk)
        let items = MemoryItems(tokens: ["p1": "secret"])
        let kept = items.values
        let transport = ScriptedTransport { request, _ in
            request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request))) : json(stateJSON())
        }
        let own = FakeOwn()
        let link = PlayerLink(memory: memory, secrets: PlayerSecrets(items), own: OwnPlayer(calls: own), transport: transport,
                              sleep: { _ in try await Task.sleep(for: .milliseconds(10)) })
        link.choose(desk)
        let atDesk = await eventually { link.phase == .connected }
        XCTAssertTrue(atDesk)
        XCTAssertFalse(link.isOwn)
        let players = memory.players

        link.choose(OwnPlayer(calls: own).player)
        let atHome = await eventually { link.phase == .connected && link.state?.item?.title == "Own film" }
        XCTAssertTrue(atHome)
        XCTAssertTrue(link.isOwn)
        XCTAssertNil(link.advice, "there is nobody to pair with")
        XCTAssertFalse(link.controlsVolume)
        XCTAssertFalse(link.controlsFullscreen)
        XCTAssertEqual(memory.chosenID, "this-iphone")
        // The computer is left alone from here on.
        let asked = transport.requests.count
        link.play(BrowseItem(id: "v", kind: .video, title: "Own film"))
        var plays = 0
        for _ in 0..<500 where plays == 0 {
            try? await Task.sleep(for: .milliseconds(10))
            plays = await own.plays.count
        }
        XCTAssertEqual(plays, 1)
        try? await Task.sleep(for: .milliseconds(60))
        XCTAssertEqual(transport.requests.count, asked)

        link.choose(desk)
        let back = await eventually { link.phase == .connected && link.info?.id == "p1" }
        XCTAssertTrue(back)
        let commands = await own.commands
        XCTAssertEqual(commands, [], "the film on the phone goes on")
        XCTAssertFalse(transport.requests.contains { $0.request.method == "POST" }, "and nothing was asked of the computer")
        XCTAssertEqual(items.values, kept)
        XCTAssertEqual(memory.players, players, "this phone is not in the list of paired players")
        link.suspend()
    }

    /// The film was chosen on this phone, and then a computer that is off or on.
    private func lateAnswer(_ refusal: PlayerFault?, computerIsOn: Bool) async -> (PlayerLink, ScriptedTransport, FakeOwn) {
        let memory = PlayerMemory(defaults: freshDefaults())
        memory.save(desk)
        let transport = ScriptedTransport { request, _ in
            guard computerIsOn else { throw ConnectionFailure.refused }
            return request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request))) : json(stateJSON())
        }
        let own = FakeOwn()
        let link = PlayerLink(memory: memory, secrets: PlayerSecrets(MemoryItems(tokens: ["p1": "secret"])), own: OwnPlayer(calls: own),
                              transport: transport, sleep: { _ in try await Task.sleep(for: .milliseconds(10)) })
        link.choose(OwnPlayer(calls: own).player)
        let atHome = await eventually { link.phase == .connected }
        XCTAssertTrue(atHome)
        await own.beSlow()
        link.play(BrowseItem(id: "v", kind: .video, title: "Own film"))
        link.play(BrowseItem(id: "w", kind: .video, title: "Another"))
        var plays = 0
        for _ in 0..<500 where plays == 0 {
            try? await Task.sleep(for: .milliseconds(10))
            plays = await own.plays.count
        }
        XCTAssertEqual(plays, 1)
        link.choose(desk)
        let away = await eventually { computerIsOn ? link.phase == .connected : link.phase != .connecting }
        XCTAssertTrue(away)
        await own.answer(refusal)
        try? await Task.sleep(for: .milliseconds(100))
        return (link, transport, own)
    }

    func testALateAnswerOfThisPhoneIsNotTakenForTheComputerChosenMeanwhile() async {
        for refusal in [nil, PlayerFault(status: 409, code: "refused", message: "This list is out of date.")] {
            let (link, _, own) = await lateAnswer(refusal, computerIsOn: false)
            XCTAssertEqual(link.player?.id, "p1")
            XCTAssertNil(link.state, "nobody has heard of the computer yet")
            XCTAssertNil(link.notice)
            let plays = await own.plays.map(\.item)
            XCTAssertEqual(plays, ["v"])
            link.suspend()
        }
    }

    func testAChoiceThatStillWaitsIsNotSentToTheComputerChosenMeanwhile() async {
        let (link, transport, _) = await lateAnswer(nil, computerIsOn: true)
        XCTAssertEqual(link.phase, .connected)
        XCTAssertNotEqual(link.state?.item?.title, "Own film")
        // Commands keep their order, so once this one is there nothing before it still waits.
        link.send(.pause)
        let posts = { transport.requests.filter { $0.request.method == "POST" }.map { $0.request.target } }
        let paused = await eventually { !posts().isEmpty }
        XCTAssertTrue(paused)
        XCTAssertEqual(posts(), ["/v1/command"])
        link.suspend()
    }

    func testAVolumeThatStillWaitsIsNotSentToThePlayerChosenMeanwhile() async {
        let memory = PlayerMemory(defaults: freshDefaults())
        let couch = RememberedPlayer(id: "p2", name: "Couch", addresses: [PlayerAddress(host: "192.0.2.20")])
        memory.save(desk)
        memory.save(couch)
        let gate = Gate()
        let transport = ScriptedTransport { request, endpoint in
            let isDesk = endpoint == PlayerEndpoint(PlayerAddress(host: "192.0.2.10"))
            if request.target == "/v1/info" { return json(infoJSON(id: isDesk ? "p1" : "p2", paired: Signature(request) != nil)) }
            if request.method == "POST", isDesk { await gate.wait() }
            return json(stateJSON())
        }
        let link = PlayerLink(memory: memory, secrets: PlayerSecrets(MemoryItems(tokens: ["p1": "secret", "p2": "other"])), transport: transport,
                              sleep: { _ in try await Task.sleep(for: .milliseconds(10)) })
        link.choose(desk)
        let atDesk = await eventually { link.phase == .connected }
        XCTAssertTrue(atDesk)
        link.setVolume(20)
        let asked = await eventually { transport.requests.contains { $0.request.method == "POST" } }
        XCTAssertTrue(asked)
        link.setVolume(50)
        link.choose(couch)
        let atCouch = await eventually { link.phase == .connected && link.info?.id == "p2" }
        XCTAssertTrue(atCouch)
        await gate.open()
        link.send(.pause)
        let couchPosts = {
            transport.requests.filter { $0.request.method == "POST" && $0.endpoint == PlayerEndpoint(PlayerAddress(host: "192.0.2.20")) }
        }
        let paused = await eventually { !couchPosts().isEmpty }
        XCTAssertTrue(paused)
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(couchPosts().count, 1, "only the pause")
        XCTAssertEqual(link.volume, 80, "the slider shows what this player says")
        link.suspend()
    }

    func testAnAnswerOfThisPhoneIsShownAsThatOfAnyPlayer() async throws {
        let own = FakeOwn()
        let link = PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), secrets: PlayerSecrets(MemoryItems()), own: OwnPlayer(calls: own),
                              transport: ScriptedTransport { _, _ in throw ConnectionFailure.refused },
                              sleep: { _ in try await Task.sleep(for: .seconds(60)) })
        link.choose(OwnPlayer(calls: own).player)
        _ = await eventually { link.phase == .connected }
        let page = try await link.browse(node: "jellyfin.movies")
        XCTAssertEqual(page.title, "jellyfin.movies")
        do {
            _ = try await link.search(source: "jellyfin", text: "tide")
            XCTFail("It was refused")
        } catch { XCTAssertEqual(error as? RemoteProblem, .unavailable("Choose the libraries first.")) }
        link.send(.stop)
        let stopped = await eventually { link.state?.status == .idle }
        XCTAssertTrue(stopped)
        link.suspend()
    }

    func testAPhoneThatNeverHadItsOwnPlayerIsAsBefore() {
        let link = PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), secrets: PlayerSecrets(MemoryItems()))
        link.choose(RememberedPlayer(id: "this-iphone", name: "x"))
        XCTAssertFalse(link.isOwn)
        link.suspend()
    }
}

final class PhoneVideoTests: XCTestCase {
    func testPictureInPictureDoesNotCloseTheVideoAndClosingItDoes() {
        var video = VideoPresence()
        XCTAssertFalse(video.isClosed(isShown: false, isMoving: false, isFloating: false), "it has not been there yet")
        XCTAssertFalse(video.isClosed(isShown: false, isMoving: false, isFloating: false))
        XCTAssertFalse(video.isClosed(isShown: true, isMoving: false, isFloating: false))
        // To the Home Screen, with one look between the two.
        XCTAssertFalse(video.isClosed(isShown: false, isMoving: false, isFloating: false))
        for _ in 0..<100 { XCTAssertFalse(video.isClosed(isShown: false, isMoving: false, isFloating: true)) }
        // Back into the app.
        XCTAssertFalse(video.isClosed(isShown: false, isMoving: true, isFloating: false))
        XCTAssertFalse(video.isClosed(isShown: true, isMoving: false, isFloating: false))
        // Closed.
        XCTAssertFalse(video.isClosed(isShown: false, isMoving: true, isFloating: false))
        XCTAssertFalse(video.isClosed(isShown: false, isMoving: false, isFloating: false))
        XCTAssertTrue(video.isClosed(isShown: false, isMoving: false, isFloating: false))
    }

    func testTheFloatingWindowThatIsClosedEndsTheVideo() {
        var video = VideoPresence()
        _ = video.isClosed(isShown: false, isMoving: false, isFloating: true)
        _ = video.isClosed(isShown: false, isMoving: false, isFloating: false)
        XCTAssertTrue(video.isClosed(isShown: false, isMoving: false, isFloating: false))
    }

    func testOnlyAPausedVideoOutOfSightGivesItsStreamBack() {
        let start = Date(timeIntervalSince1970: 1000)
        func due(after seconds: TimeInterval, background: Bool = true, floating: Bool = false, paused: Bool = true) -> Bool {
            var rest = VideoRest()
            _ = rest.isDue(inBackground: background, isFloating: floating, isPaused: paused, at: start)
            return rest.isDue(inBackground: background, isFloating: floating, isPaused: paused, at: start + seconds)
        }
        XCTAssertFalse(due(after: 19))
        XCTAssertTrue(due(after: 20))
        XCTAssertFalse(due(after: 3600, paused: false), "behind the locked screen the sound goes on")
        XCTAssertFalse(due(after: 3600, floating: true))
        XCTAssertFalse(due(after: 3600, background: false))
        // Play in between starts the time anew.
        var rest = VideoRest()
        _ = rest.isDue(inBackground: true, isFloating: false, isPaused: true, at: start)
        _ = rest.isDue(inBackground: true, isFloating: false, isPaused: false, at: start + 15)
        XCTAssertFalse(rest.isDue(inBackground: true, isFloating: false, isPaused: true, at: start + 25))
        XCTAssertFalse(rest.isDue(inBackground: true, isFloating: false, isPaused: true, at: start + 44))
        XCTAssertTrue(rest.isDue(inBackground: true, isFloating: false, isPaused: true, at: start + 45))
    }

    func testAFilmThatStandsStillSaysSoAfterASecond() {
        let start = Date(timeIntervalSince1970: 1000)
        func told(after seconds: TimeInterval, waiting: Bool = true, picture: Bool = true, away: Bool = false, controls: Bool = false) -> Bool {
            var wait = VideoWait()
            _ = wait.isTold(isWaiting: waiting, hadPicture: picture, isOutOfSight: away, controlsShown: controls, at: start)
            return wait.isTold(isWaiting: waiting, hadPicture: picture, isOutOfSight: away, controlsShown: controls, at: start + seconds)
        }
        XCTAssertFalse(told(after: 0.9), "a jump on a quick server")
        XCTAssertTrue(told(after: 1))
        XCTAssertFalse(told(after: 60, waiting: false), "it plays or is paused")
        XCTAssertFalse(told(after: 60, picture: false), "the panel says that it opens")
        XCTAssertFalse(told(after: 60, away: true))
        XCTAssertFalse(told(after: 60, controls: true))

        // The buttons go away while it still waits: at once then.
        var wait = VideoWait()
        XCTAssertFalse(wait.isTold(isWaiting: true, hadPicture: true, isOutOfSight: false, controlsShown: true, at: start))
        XCTAssertTrue(wait.isTold(isWaiting: true, hadPicture: true, isOutOfSight: false, controlsShown: false, at: start + 2))
        // It went on for a moment: the time starts anew.
        XCTAssertFalse(wait.isTold(isWaiting: false, hadPicture: true, isOutOfSight: false, controlsShown: false, at: start + 3))
        XCTAssertFalse(wait.isTold(isWaiting: true, hadPicture: true, isOutOfSight: false, controlsShown: false, at: start + 3.5))
        XCTAssertTrue(wait.isTold(isWaiting: true, hadPicture: true, isOutOfSight: false, controlsShown: false, at: start + 4.5))
    }

    func testOutOfSightOnlySoundNeedsNoTime() {
        XCTAssertEqual(VideoErrand(isPaused: false, isOpening: true, isAsleep: false), .takesTime, "Play on the lock screen after a rest")
        XCTAssertEqual(VideoErrand(isPaused: true, isOpening: false, isAsleep: false), .takesTime)
        XCTAssertEqual(VideoErrand(isPaused: false, isOpening: false, isAsleep: false), .givesItBack, "a later pause needs all of it")
        XCTAssertEqual(VideoErrand(isPaused: false, isOpening: true, isAsleep: true), .finishes)
    }

    func testAStreamIsAskedForOnceAndAgainAfterARestThatNobodySaw() {
        var turns = VideoTurns()
        XCTAssertTrue(turns.isDue(attempt: 0, isAsleep: false))
        XCTAssertFalse(turns.isDue(attempt: 0, isAsleep: false))
        XCTAssertTrue(turns.isDue(attempt: 1, isAsleep: false), "after a failure")
        // The stream is given back, and Play comes before the next look.
        turns.rested()
        XCTAssertTrue(turns.isDue(attempt: 1, isAsleep: false))
        XCTAssertFalse(turns.isDue(attempt: 1, isAsleep: false))
        turns.rested()
        XCTAssertTrue(turns.isDue(attempt: 1, isAsleep: true))
        XCTAssertFalse(turns.isDue(attempt: 1, isAsleep: true))
        XCTAssertTrue(turns.isDue(attempt: 1, isAsleep: false))
    }

    private func card(series: String? = nil, position: Double = 60, playing: Bool = true, isPrivate: Bool = false) -> LockScreenCard {
        LockScreenCard(title: "Arrival", series: series, season: series == nil ? nil : 1, episode: series == nil ? nil : 3, year: 2025,
                       artwork: "/v1/artwork?id=jellyfin.1", position: position, duration: 5400, isPlaying: playing, isPrivate: isPrivate)
    }

    func testTheLockScreenOfAPrivateSessionNamesNothing() {
        XCTAssertEqual(card().detail, "2025")
        XCTAssertEqual(card(series: "Space").detail, "Space · S1 E3")
        let hidden = card(series: "Space", isPrivate: true)
        XCTAssertEqual(hidden.title, "OK Player")
        XCTAssertNil(hidden.detail)
        XCTAssertNil(hidden.artwork)
        XCTAssertEqual(hidden.duration, 5400, "the buttons still need it")
    }

    func testTheLockScreenHearsOfChangesAndJumpsOnly() {
        let shown = card()
        XCTAssertTrue(shown.says(moreThan: nil, after: 0))
        XCTAssertFalse(card(position: 70).says(moreThan: shown, after: 10))
        XCTAssertTrue(card(position: 200).says(moreThan: shown, after: 10))
        XCTAssertTrue(card(position: 60, playing: false).says(moreThan: shown, after: 0))
        XCTAssertFalse(card(position: 60, playing: false).says(moreThan: card(position: 60, playing: false), after: 500))
    }
}
