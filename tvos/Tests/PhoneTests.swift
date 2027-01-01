import XCTest
@testable import TVSession

@MainActor
private final class FakeTransport: TVTransport {
    var position = 0.0
    var duration: Double? = 5400
    var paused = false
    func setPaused(_ paused: Bool) { self.paused = paused }
    func seek(to seconds: Double) { position = seconds }
}

private final class MemoryStore: TVStore {
    var grant: TVGrant?
    let source = TVGrantSource.quickConnect
    func save(_ grant: TVGrant?) throws { self.grant = grant }
    func load() throws -> TVGrant? { grant }
}

/// The session on a phone, which keeps places and shows chosen libraries only.
@MainActor
final class PhoneTests: XCTestCase {
    private var asked: [[String: Any]] = []
    private var keepsPlaces = true
    /// What reached the core, and when it was done with a place. It takes its time for one.
    private var order: [String] = []
    /// The server does not answer the question for the libraries.
    private var isAway = false
    /// Jellyfin has ended the sign-in.
    private var isRevoked = false
    /// So many times the core says that the server still copies the film that was closed.
    private var endings = 0
    private let store = MemoryStore()

    private func actions(_ name: String) -> [[String: Any]] { asked.filter { $0["action"] as? String == name } }

    private func makeSession(own: Bool = true) -> TVSession {
        let device = own ? TVDevice(name: "iPhone", own: .init(places: URL(fileURLWithPath: "/places"))) : TVDevice()
        return TVSession(store: store, address: "https://example.org", device: device, waitForPoll: {}) { [self] request in
            asked.append(request)
            order.append(request["action"] as? String ?? "")
            switch request["action"] as? String {
            case "observe":
                for _ in 0..<20 { await Task.yield() }
                order.append("kept")
                return TVReply()
            case "connect", "restore": return TVReply(user: "Ada")
            case "credential": return TVReply(server: "https://example.org", credential: "opaque")
            case "tvtimes" where isRevoked: return TVReply(error: "Sign in to Jellyfin again.", expired: true)
            case "tvtimes" where endings > 0 && !actions("tvstop").isEmpty:
                endings -= 1
                return TVReply(ending: true)
            case "visibility" where isAway: return TVReply(error: "Jellyfin did not answer.")
            case "visibility":
                let allowed = request["allowed_libraries"] as? [String] ?? []
                return TVReply(libraries: [], choices: ["films", "lectures"].map {
                    TVLibraryChoice(id: $0, title: $0, shown: allowed.contains($0))
                })
            case "row": return TVReply(items: [TVRow(id: "film", title: "Last Local", kind: "Movie")])
            case "tvplay":
                let from = request["resume"] as? Bool == true ? 1500 : request["start"] as? Double
                return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", copied: true, place: keepsPlaces ? "key\(actions("tvplay").count)" : nil,
                               start: keepsPlaces ? from : nil, captions: TVCaptions(pictures: 2), sounds: 1)
            default: return TVReply()
            }
        }
    }

    /// Signed in, with a film on the screen that has a picture.
    private func playing(resumes: Bool = true) async throws -> (TVSession, TVPresentation, FakeTransport) {
        let session = makeSession()
        await session.pair()
        await session.show(["films"])
        let (request, player) = try await film(session, resumes: resumes)
        return (session, request, player)
    }

    private func film(_ session: TVSession, resumes: Bool = true) async throws -> (TVPresentation, FakeTransport) {
        await session.playChosen("film", from: 0, resumes: resumes, wanted: { true }) { XCTFail($0) }
        let request = try XCTUnwrap(session.presentation)
        return (request, await open(session, request))
    }

    private func open(_ session: TVSession, _ request: TVPresentation) async -> FakeTransport {
        let url = await session.stream(request)
        XCTAssertNotNil(url)
        let player = FakeTransport()
        player.position = session.place
        session.attach(player, for: request)
        session.reached(.picture, request)
        session.report(request, phase: .playing, seconds: 1, hasVideo: true)
        return player
    }

    private func settled(_ action: String, _ count: Int) async {
        for _ in 0..<200 where actions(action).count < count { await Task.yield() }
    }

    func testNothingIsShownBeforeTheLibrariesWereChosenAndTheChoiceIsKept() async throws {
        let session = makeSession()
        await session.pair()
        XCTAssertEqual(session.user, "Ada")
        XCTAssertFalse(session.isOpen)
        XCTAssertEqual(session.choices.map(\.shown), [false, false])
        XCTAssertEqual(actions("visibility").last?["allowed_libraries"] as? [String], [])
        let before = session.policies
        await session.show(["films"])
        XCTAssertTrue(session.isOpen)
        XCTAssertGreaterThan(session.policies, before, "an older answer is void")
        XCTAssertEqual(actions("visibility").last?["allowed_libraries"] as? [String], ["films"])
        XCTAssertEqual((actions("visibility").last?["viewing"] as? [String: String])?["directory"], "/places")
        XCTAssertTrue(actions("children").isEmpty, "the lists come from the core")

        // The next launch.
        let later = makeSession()
        await later.start()
        XCTAssertTrue(later.isOpen)
        XCTAssertEqual(later.choices.map(\.shown), [true, false])
        await later.signOut()
        XCTAssertFalse(later.isOpen)
        XCTAssertTrue(later.choices.isEmpty)
        XCTAssertNil(store.grant)
        // Somebody else signs in: nobody was asked yet.
        await later.pair()
        XCTAssertFalse(later.isOpen)
    }

    func testAFilmGoesOnWhereTheCoreSaysAndItsPlaceGoesThereBeforeTheStreamEnds() async throws {
        let (session, request, player) = try await playing()
        XCTAssertEqual(actions("tvplay").last?["iphone"] as? Bool, true)
        XCTAssertEqual(actions("tvplay").last?["resume"] as? Bool, true)
        XCTAssertEqual(session.place, 1500)
        XCTAssertEqual(session.lacks.captions?.pictures, 2)
        XCTAssertFalse(session.lacks.sounds)
        player.position = 2000
        session.rememberPlace(request)
        session.keepPlace(playing: true)
        XCTAssertTrue(session.stop())
        await settled("tvstop", 1)
        let samples = actions("observe")
        XCTAssertEqual(samples.map { $0["position"] as? Double }, [2000, 2000])
        XCTAssertEqual(samples.map { $0["stopped"] as? Bool }, [false, true])
        XCTAssertEqual(samples.map { $0["finished"] as? Bool }, [false, false])
        XCTAssertEqual(Set(samples.map { $0["stream"] as? String }), ["key1"])
        XCTAssertEqual(asked.suffix(2).map { $0["action"] as? String }, ["observe", "tvstop"])
        XCTAssertNil(session.lacks.captions)
    }

    func testTheChosenSubtitlesComeBackWithTheSameFilmAndOnlyWithIt() async throws {
        let (session, first, _) = try await playing()
        XCTAssertNil(session.subtitles(of: first))
        session.keepSubtitles(.track("English · Commentary"), of: first)
        XCTAssertTrue(session.stop())
        // A late answer of the player that has gone.
        session.keepSubtitles(.off, of: first)
        let (again, _) = try await film(session)
        XCTAssertNotEqual(again.id, first.id)
        XCTAssertEqual(session.subtitles(of: again), .track("English · Commentary"))
        let other = TVPresentation(item: TVItem(id: "another", title: "Another", kind: "Movie", folder: false, collection: nil))
        XCTAssertNil(session.subtitles(of: other))
        session.keepSubtitles(.off, of: again)
        XCTAssertEqual(session.subtitles(of: again), .off, "switched off stays off")
        session.keepSubtitles(.track("English"), of: again)
        await session.setPrivate(true)
        XCTAssertNil(session.subtitles(of: again))
    }

    /// The core forgets a stream with `tvstop` and refuses a place that comes after it.
    func testTheLastPlaceIsKeptBeforeTheStreamIsGivenBackHoweverAFilmEnds() async throws {
        let ends: [(String, @MainActor (TVSession, TVPresentation) async -> Void)] = [
            ("closed", { session, _ in XCTAssertTrue(session.stop()) }),
            ("seen to its end", { session, request in session.closeVideo(request, phase: .ended) }),
            ("asleep", { session, _ in session.setAsleep(true) }),
            ("its address is gone", { session, request in session.lostStream(request) }),
            ("another film", { session, _ in
                await session.playChosen("film", from: 0, resumes: true, wanted: { true }) { XCTFail($0) }
            }),
        ]
        for (name, end) in ends {
            asked = []
            let (session, request, player) = try await playing()
            player.position = 2000
            session.rememberPlace(request)
            session.keepPlace(playing: true)
            order = []
            await end(session, request)
            // The next stream is asked for at once, and has to wait for both.
            if let next = session.presentation, !session.asleep {
                let url = await session.stream(next)
                XCTAssertNotNil(url, name)
            }
            await settled("tvstop", 1)
            let steps = order.filter { ["observe", "kept", "tvstop", "tvplay"].contains($0) }
            XCTAssertEqual(Array(steps.prefix(5)), ["observe", "kept", "observe", "kept", "tvstop"], name)
            XCTAssertTrue(steps.dropFirst(5).allSatisfy { $0 == "tvplay" }, name)
            XCTAssertEqual(actions("observe").last?["stopped"] as? Bool, true, name)
            XCTAssertEqual(actions("observe").last?["stream"] as? String, "key1", name)
        }
    }

    func testSigningOutKeepsTheLastPlaceOfAFilmFirst() async throws {
        let (session, request, player) = try await playing()
        player.position = 2000
        session.rememberPlace(request)
        order = []
        await session.signOut()
        XCTAssertEqual(order.filter { ["observe", "kept", "logout"].contains($0) }, ["observe", "kept", "logout"])
        XCTAssertEqual(actions("observe").last?["position"] as? Double, 2000)
        XCTAssertEqual(actions("observe").last?["stopped"] as? Bool, true)
        XCTAssertNil(session.user)
        XCTAssertNil(session.presentation)
        XCTAssertFalse(session.isOpen)
        XCTAssertNil(session.status)
        XCTAssertNil(store.grant)
    }

    func testAClosedFilmIsSettledOnceTheCoreHasItsPlaceAndItsStream() async throws {
        let (session, request, player) = try await playing()
        player.position = 2000
        session.rememberPlace(request)
        order = []
        XCTAssertTrue(session.stop())
        await session.settled()
        // The times of the opening are asked for with the picture, and that can come late.
        XCTAssertEqual(order.filter { $0 != "tvtimes" }, ["observe", "kept", "tvstop"])
    }

    /// The app may sleep then: the word to the server would stay in it.
    func testAClosedFilmIsSettledOnceTheServerHasEndedItAndNothingElseWaits() async throws {
        let (session, _, _) = try await playing()
        endings = 3
        XCTAssertTrue(session.stop())
        await session.settled()
        XCTAssertEqual(endings, 0)

        // A server that does not answer. The next film opens meanwhile.
        _ = try await film(session)
        endings = .max
        XCTAssertTrue(session.stop())
        let begun = ContinuousClock.now
        let waits = Task { await session.settled() }
        _ = try await film(session)
        XCTAssertLessThan(ContinuousClock.now - begun, .seconds(2))
        await waits.value
        XCTAssertLessThan(ContinuousClock.now - begun, .seconds(10))
        endings = 0
    }

    func testASignInIsKeptAlsoWhenTheLibrariesCameOnlyAtTheSecondTry() async throws {
        let session = makeSession()
        isAway = true
        await session.pair()
        XCTAssertEqual(session.user, "Ada")
        XCTAssertNotNil(session.error)
        XCTAssertNil(store.grant)
        await session.refresh()
        XCTAssertNil(store.grant, "it failed again")
        isAway = false
        await session.refresh() // Try again
        XCTAssertNotNil(store.grant)
        await session.show(["films"])
        XCTAssertEqual(store.grant?.allowedLibraries, ["films"])
        XCTAssertEqual(actions("credential").count, 1)

        let later = makeSession()
        await later.start()
        XCTAssertEqual(later.user, "Ada")
        XCTAssertTrue(later.isOpen)
    }

    func testARefusedListFindsOutThatJellyfinHasEndedTheSignIn() async throws {
        let (session, _, _) = try await playing()
        await session.checkSignIn()
        XCTAssertTrue(session.isOpen, "something else was wrong")
        XCTAssertNotNil(session.presentation)
        isRevoked = true
        await session.checkSignIn()
        XCTAssertNil(session.user)
        XCTAssertFalse(session.isOpen)
        XCTAssertFalse(session.saved)
        XCTAssertNil(store.grant)
        XCTAssertNil(session.presentation)
        XCTAssertNil(session.status, "the form is there")
        XCTAssertEqual(session.error, "Sign in to Jellyfin again.")
        let count = asked.count
        await session.checkSignIn()
        XCTAssertEqual(asked.count, count, "nobody is signed in")
    }

    func testAFilmThatEndedIsSaidToBeFinished() async throws {
        let (session, request, player) = try await playing()
        player.position = 5399
        session.rememberPlace(request)
        session.closeVideo(request, phase: .ended)
        await settled("observe", 1)
        XCTAssertEqual(actions("observe").last?["finished"] as? Bool, true)
        XCTAssertEqual(actions("observe").last?["position"] as? Double, 5400)
    }

    func testAStreamThatWasGivenBackOrLostOpensAgainAtItsPlace() async throws {
        let (session, request, player) = try await playing()
        player.position = 2400
        // Paused behind the locked screen for too long.
        player.setPaused(true)
        session.setAsleep(true)
        session.attach(nil, for: request)
        await settled("tvstop", 1)
        XCTAssertEqual(actions("observe").last?["position"] as? Double, 2400)
        session.setAsleep(false)
        let next = await open(session, request)
        XCTAssertEqual(actions("tvplay").last?["resume"] as? Bool, false)
        XCTAssertEqual(actions("tvplay").last?["start"] as? Double, 2400)
        XCTAssertTrue(next.paused, "a viewer who comes back starts it")

        // The app was suspended, and its server is gone. The film played or it did not.
        for paused in [false, true] {
            session.release()
            let old = try XCTUnwrap(session.transport as? FakeTransport)
            old.setPaused(paused)
            old.position = 3000
            session.lostStream(request)
            session.attach(nil, for: request)
            XCTAssertEqual(session.presentation?.id, request.id)
            let again = await open(session, request)
            XCTAssertEqual(actions("tvplay").last?["start"] as? Double, 3000)
            XCTAssertEqual(again.paused, paused)
        }
    }

    func testAPrivateSessionTellsTheCoreAndKeepsNoPlace() async throws {
        let (session, old, _) = try await playing()
        session.rememberPlace(old)
        keepsPlaces = false // as the core answers then
        await session.setPrivate(true)
        XCTAssertNil(session.presentation, "the film of before is over")
        XCTAssertEqual(actions("visibility").last?["private_session"] as? Bool, true)
        let last = asked.lastIndex { $0["action"] as? String == "visibility" }!
        XCTAssertTrue(asked[..<last].contains { $0["action"] as? String == "observe" }, "its place was kept before")
        let count = actions("observe").count
        let (request, player) = try await film(session)
        player.position = 3000
        session.rememberPlace(request)
        session.keepPlace(playing: true)
        XCTAssertTrue(session.stop())
        await settled("tvstop", 2)
        XCTAssertEqual(actions("observe").count, count)
        await session.setPrivate(false)
        XCTAssertEqual(actions("visibility").last?["private_session"] as? Bool, false)
        XCTAssertTrue(session.isOpen)
    }

    /// A report of the viewer has these times.
    func testTheTimesOfAFilmFromAPrivateSessionOrAnotherAccountAreForgotten() async throws {
        let (session, _, _) = try await playing()
        XCTAssertNotNil(session.opening.picture)
        XCTAssertTrue(session.stop())
        XCTAssertNotNil(session.opening.picture, "those of the last film stay")
        await session.setPrivate(true)
        XCTAssertEqual(session.opening, TVOpening())
        _ = try await film(session)
        XCTAssertNotNil(session.opening.picture)
        await session.setPrivate(false)
        XCTAssertEqual(session.opening, TVOpening(), "of the film in the private session")
        _ = try await film(session)
        await session.signOut()
        XCTAssertEqual(session.opening, TVOpening())
    }

    func testAFilmThatOpensAgainCountsFromThatAttempt() async throws {
        let session = makeSession()
        let start = ContinuousClock.now
        var now = start
        session.clock = { now }
        await session.pair()
        await session.show(["films"])
        await session.playChosen("film", from: 0, resumes: true, wanted: { true }) { XCTFail($0) }
        let request = try XCTUnwrap(session.presentation)

        // A copy fails and the encoded stream follows: the viewer waits for both.
        now = start + .seconds(1)
        _ = await session.stream(request)
        now = start + .seconds(9)
        XCTAssertEqual(session.answer(.player, request, safe: false), .encode)
        session.releaseStream(request)
        _ = await session.stream(request, safe: true)
        now = start + .seconds(12)
        session.reached(.picture, request)
        XCTAssertEqual(session.opening.url, 9000)
        XCTAssertEqual(session.opening.picture, 12_000)

        // Hours later it goes on, after a sleep, and then with a stream that was lost.
        for (hours, leave) in [(2, { session.setAsleep(true); session.setAsleep(false) }), (5, { session.lostStream(request) })] {
            now = start + .seconds(hours * 3600)
            leave()
            now += .seconds(600)
            _ = await session.stream(request)
            now += .seconds(2)
            session.reached(.picture, request)
            XCTAssertEqual(session.opening.url, 0)
            XCTAssertEqual(session.opening.picture, 2000)
        }

        // It fails, the viewer reads that, and tries again.
        session.reportFailure(request, at: .player)
        session.releaseStream(request)
        now += .seconds(60)
        _ = await session.stream(request)
        now += .seconds(3)
        session.reached(.picture, request)
        XCTAssertEqual(session.opening.picture, 3000)
    }

    func testAnAppleTVSaysNothingOfAllThat() async throws {
        let session = makeSession(own: false)
        await session.pair()
        XCTAssertEqual(Set(actions("visibility")[0].keys), ["action", "private_libraries", "show_adult", "libraries"])
        let (request, player) = try await film(session, resumes: false)
        XCTAssertEqual(Set(actions("tvplay")[0].keys), ["action", "id", "start", "hdr", "safe"])
        XCTAssertEqual(session.place, 0)
        player.position = 2000
        session.rememberPlace(request)
        session.keepPlace(playing: true)
        XCTAssertTrue(session.stop())
        await settled("tvstop", 1)
        XCTAssertTrue(actions("observe").isEmpty)
        XCTAssertFalse(session.isOpen)
    }

    /// How long the viewer has waited after these looks, a quarter of a second apart.
    private func waited(_ looks: Int, visible: Bool, playing: Bool = true, paused: Bool = false, away: Bool,
                        position: (Int) -> Double) -> Duration {
        var watch = TVWatch()
        var waiting = TVWaiting()
        var now = ContinuousClock.now
        for look in 0..<looks {
            let moves = watch.moves(to: position(look), playing: playing)
            waiting.observe(TVWatch.waits(visible: visible, playing: playing, paused: paused, away: away, moves: moves), at: now)
            now += .milliseconds(250)
        }
        return waiting.time
    }

    func testBehindTheLockedScreenAFilmThatMovesOnIsNotTakenForAFailure() {
        XCTAssertLessThan(waited(4000, visible: false, away: true) { Double($0) / 4 }, .seconds(1))
        XCTAssertLessThan(waited(4000, visible: false, playing: false, paused: true, away: true) { _ in 60 }, .seconds(1))
    }

    func testASoundThatStandsStillIsAFailureThereToo() {
        XCTAssertGreaterThan(waited(200, visible: false, away: true) { _ in 60 }, .seconds(45))
        XCTAssertGreaterThan(waited(200, visible: false, playing: false, away: true) { _ in 60 }, .seconds(45), "it loads for ever")
        XCTAssertGreaterThan(waited(200, visible: false, away: true) { min(Double($0) / 4, 2) }, .seconds(45), "it stopped after two seconds")
    }

    func testOnTheScreenThePictureDecidesAsBefore() {
        XCTAssertGreaterThan(waited(200, visible: false, away: false) { Double($0) / 4 }, .seconds(45), "sound without a picture")
        XCTAssertLessThan(waited(200, visible: true, away: false) { _ in 60 }, .seconds(1))
        XCTAssertGreaterThan(waited(200, visible: true, playing: false, away: false) { _ in 60 }, .seconds(45))
        XCTAssertLessThan(waited(200, visible: true, playing: false, paused: true, away: false) { _ in 60 }, .seconds(1))
        XCTAssertFalse(TVWatch.begins(visible: false, away: false, moves: true))
        XCTAssertTrue(TVWatch.begins(visible: false, away: true, moves: true))
    }
}
