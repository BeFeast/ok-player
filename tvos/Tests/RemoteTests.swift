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

private final class NoStore: TVStore {
    let source = TVGrantSource.quickConnect
    func load() throws -> TVGrant? { nil }
    func save(_ grant: TVGrant?) throws {}
}

private final class MemoryVault: TVRemoteStore {
    var data: Data?
    var saves = 0
    func load() -> Data? { data }
    func save(_ data: Data) { self.data = data; saves += 1 }
}

/// What a phone does to the TV, without the server and without AVFoundation.
@MainActor
final class RemoteTests: XCTestCase {
    private var actions: [String] = []
    private var plays: [[String: Any]] = []
    private var refusals = 0
    private var policyReply: TVReply?
    private var onRefusal: () async -> Void = {}
    private var rows: [String: TVRow] = [
        "film": TVRow(id: "film", title: "Last Local", kind: "Movie", year: 2025),
        "episode": TVRow(id: "episode", title: "Arrival", kind: "Episode", series: "Space", season: 1, episode: 3),
    ]

    private func makeSession() async -> TVSession {
        let session = TVSession(store: NoStore(), address: "https://example.org", waitForPoll: {}) { [self] request in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "connect": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [])
            case "credential": return TVReply(server: "https://example.org", credential: "opaque")
            case "row", "tvrestore":
                guard let row = rows[request["id"] as? String ?? ""] else { return TVReply(error: "Unknown") }
                return TVReply(items: [row])
            case "tvplay":
                plays.append(request)
                if let policyReply { return policyReply }
                if refusals > 0 {
                    refusals -= 1
                    await onRefusal()
                    return TVReply(error: "Jellyfin does not answer.")
                }
                return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", copied: request["safe"] as? Bool == false)
            case "tvtimes": return TVReply(times: TVServerTimes(master: 12, playlist: 30, init: 5, segment: 700))
            default: return TVReply()
            }
        }
        await session.pair()
        return session
    }

    private func choose(_ session: TVSession, _ id: String, from start: Double = 0,
                        wanted: () -> Bool = { true }) async -> String? {
        var failure: String?
        await session.playChosen(id, from: start, wanted: wanted) { failure = $0 }
        return failure
    }

    func testUpdateStartsPausedAndChecksTheFirstPictureOnlyOnce() async throws {
        for play in [false, true] {
            let session = await makeSession()
            var decisions = 0
            policyReply = TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", fileRevision: "copy")
            await session.restoreUpdate(item: "episode", position: 400, wanted: { true }) { file, at, duration in
                decisions += 1
                XCTAssertEqual(file, "copy")
                XCTAssertEqual(at, 400)
                XCTAssertEqual(duration, 5400)
                return play
            }
            let video = try XCTUnwrap(session.presentation)
            XCTAssertEqual(video.start, 400)
            _ = await session.stream(video)
            let transport = FakeTransport()
            transport.position = 400
            session.attach(transport, for: video)
            XCTAssertTrue(transport.paused)
            session.checkUpdateAtPicture(video)
            XCTAssertEqual(transport.paused, !play)
            session.checkUpdateAtPicture(video)
            XCTAssertEqual(decisions, 1)
        }
    }

    func testUpdateRestoresTheEpisodeChosenByAPhone() async throws {
        let old = await makeSession()
        let player = TVRemotePlayer(session: old, household: TVHousehold(session: old)) { _ in }
        let json = """
        {"id":"1","title":"Arrival","resume":false,"media":{"source":"jellyfin","item":"episode"}}
        """
        let request = try JSONDecoder().decode(PhonePlay.self, from: Data(json.utf8))
        player.play(request, wanted: { true }) { XCTFail($0) }
        for _ in 0..<200 where old.presentation == nil { await Task.yield() }
        let first = try XCTUnwrap(old.presentation)
        policyReply = TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", fileRevision: "same")
        _ = await old.stream(first)
        let clock = FakeTransport()
        clock.position = 87
        old.attach(clock, for: first)
        old.reached(.picture, first)
        XCTAssertTrue(old.pause(true))
        old.rememberPlace(first)
        let item = try XCTUnwrap(old.standing.item)
        XCTAssertEqual(item, "episode")
        let fresh = await makeSession()
        await fresh.restoreUpdate(item: item, position: old.place, wanted: { true }) { file, at, _ in
            file == old.fileRevision && at == 87
        }
        let restored = try XCTUnwrap(fresh.presentation)
        XCTAssertEqual(restored.start, 87)
        _ = await fresh.stream(restored)
        let resumed = FakeTransport()
        resumed.position = restored.start
        fresh.attach(resumed, for: restored)
        XCTAssertTrue(resumed.paused)
        fresh.reached(.picture, restored)
        fresh.checkUpdateAtPicture(restored)
        XCTAssertFalse(resumed.paused)
        XCTAssertEqual(fresh.standing.item, item)
    }

    func testCancelledUpdateCannotReplaceAViewersChoice() async throws {
        let session = await makeSession()
        await session.restoreUpdate(item: "episode", position: 90, wanted: { false }) { _, _, _ in true }
        XCTAssertNil(session.presentation)
        _ = await choose(session, "film")
        await session.restoreUpdate(item: "episode", position: 90, wanted: { true }) { _, _, _ in true }
        XCTAssertEqual(session.presentation?.item.id, "film")
    }

    func testAPhonesChoiceOpensTheRowItWasGivenAtItsResumePoint() async throws {
        let session = await makeSession()
        let refused = await choose(session, "film", from: 1500)
        XCTAssertNil(refused)
        let shown = try XCTUnwrap(session.presentation)
        XCTAssertEqual(shown.item.title, "Last Local")
        XCTAssertEqual(shown.start, 1500)
        XCTAssertEqual(session.remoteState().status, .opening)
        XCTAssertEqual(session.remoteState().item, "film")
        let url = await session.stream(shown)
        XCTAssertNotNil(url)
        XCTAssertEqual(actions.last, "tvplay")

        let transport = FakeTransport()
        transport.position = 1500
        session.attach(transport, for: shown)
        XCTAssertEqual(session.remoteState().status, .opening, "no picture yet")
        session.report(shown, phase: .playing, seconds: 1, hasVideo: true)
        XCTAssertEqual(session.remoteState(), RemoteHostState(status: .playing, title: "Last Local", item: "film",
                                                              position: 1500, duration: 5400, canSeek: true))
        session.report(shown, phase: .loading, seconds: 2, hasVideo: true)
        XCTAssertEqual(session.remoteState().status, .playing, "loading more is not opening")
    }

    func testAChosenTrackOfPicturesComesWithTheNextStreamAtTheSamePlaceUntilOff() async throws {
        let session = await makeSession()
        _ = await choose(session, "film", from: 1500)
        let shown = try XCTUnwrap(session.presentation)
        _ = await session.stream(shown)
        XCTAssertNil(plays[0]["picture"])
        session.keepSubtitles(.picture(5), of: shown)
        session.lostStream(shown)
        _ = await session.stream(shown)
        XCTAssertEqual(plays[1]["picture"] as? Int, 5)
        XCTAssertEqual(plays[1]["start"] as? Double, 1500)
        session.keepSubtitles(.off, of: shown)
        session.lostStream(shown)
        _ = await session.stream(shown)
        XCTAssertEqual(plays.count, 3)
        XCTAssertNil(plays[2]["picture"])
    }

    func testTheStreamIsAskedForAtTheResumePointAndForTheScreenItGoesTo() async throws {
        let session = await makeSession()
        session.showsHDR = { true }
        _ = await choose(session, "film", from: 1500)
        let shown = try XCTUnwrap(session.presentation)
        _ = await session.stream(shown)
        XCTAssertEqual(plays[0]["start"] as? Double, 1500)
        XCTAssertEqual(plays[0]["hdr"] as? Bool, true)
        XCTAssertEqual(plays[0]["safe"] as? Bool, false)
        XCTAssertTrue(session.opening.copied)
        // A copy the player refuses is opened once more, encoded. The screen may have changed.
        session.reached(.ready, shown)
        session.releaseStream(shown)
        session.showsHDR = { false }
        _ = await session.stream(shown, safe: true)
        XCTAssertEqual(plays[1]["safe"] as? Bool, true)
        XCTAssertEqual(plays[1]["hdr"] as? Bool, false)
        XCTAssertNil(session.opening.ready, "that was the copy's")
        XCTAssertFalse(session.opening.copied)
        XCTAssertTrue(session.opening.retried)
    }

    func testTryAgainOpensWhereTheFilmStopped() async throws {
        let session = await makeSession()
        _ = await choose(session, "film", from: 1500)
        let shown = try XCTUnwrap(session.presentation)
        /// Opens the video as the screen does and returns the place the core was asked for.
        func open(_ transport: FakeTransport, safe: Bool = false) async -> Double? {
            _ = await session.stream(shown, safe: safe)
            session.attach(transport, for: shown)
            session.rememberPlace(shown)
            return plays.last?["start"] as? Double
        }
        func fail() {
            session.reportFailure(shown, at: .player)
            session.attach(nil, for: shown)
            session.releaseStream(shown)
        }
        let copy = FakeTransport()
        copy.position = 4
        let first = await open(copy)
        XCTAssertEqual(first, 1500)
        fail()
        // Nothing has played, so the resume point stays, for the encoded stream as well.
        let encoded = FakeTransport()
        let second = await open(encoded, safe: true)
        XCTAssertEqual(second, 1500)

        session.reached(.picture, shown)
        encoded.position = 2000
        session.rememberPlace(shown)
        encoded.position = 0
        session.rememberPlace(shown)
        fail()
        let again = FakeTransport()
        let third = await open(again)
        XCTAssertEqual(third, 2000, "a failed player says 0")
        XCTAssertEqual(session.place, 2000, "the player starts there too")
        fail()
        let retried = await open(again, safe: true)
        XCTAssertEqual(retried, 2000, "the automatic retry keeps it")

        // A seek counts as soon as it is asked for.
        session.report(shown, phase: .playing, seconds: 1, hasVideo: true)
        XCTAssertTrue(session.run(.seek(3000)))
        fail()
        let sought = await open(FakeTransport())
        XCTAssertEqual(sought, 3000)

        _ = await choose(session, "episode")
        XCTAssertEqual(session.place, 0, "another video has its own place")
    }

    func testAFilmComesBackFromSleepAtItsPlaceAndPaused() async throws {
        let session = await makeSession()
        _ = await choose(session, "film", from: 1500)
        XCTAssertFalse(session.holds, "a choice plays")
        let shown = try XCTUnwrap(session.presentation)
        _ = await session.stream(shown)
        let player = FakeTransport()
        session.attach(player, for: shown)
        session.reached(.picture, shown)
        XCTAssertFalse(player.paused, "the session starts a new player")
        XCTAssertEqual(session.answer(.player, shown, safe: false), .tell)
        player.position = 2400
        session.setAsleep(true)
        XCTAssertTrue(player.paused)
        XCTAssertEqual(session.answer(.player, shown, safe: false), .ignore, "the old player's last words")
        // What the screen does then.
        session.attach(nil, for: shown)
        for _ in 0..<50 where actions.last != "tvstop" { await Task.yield() }
        XCTAssertEqual(actions.last, "tvstop", "the stream is given back")
        let early = await session.stream(shown)
        XCTAssertNil(early, "nothing opens in the background")
        XCTAssertEqual(session.presentation?.id, shown.id)

        session.setAsleep(false)
        XCTAssertTrue(session.holds)
        // The network needs a moment.
        session.retryPause = .zero
        refusals = 3
        let url = await session.stream(shown)
        XCTAssertNotNil(url)
        XCTAssertEqual(plays.count, 5)
        XCTAssertEqual(plays.last?["start"] as? Double, 2400)
        XCTAssertEqual(session.remoteState().item, "film", "the phone still sees it")
        XCTAssertEqual(session.answer(.player, shown, safe: false), .encode, "a copy without a picture")
        XCTAssertEqual(session.answer(.player, shown, safe: true), .tell)
        XCTAssertEqual(session.answer(.audioSession, shown, safe: false), .tell)
        let next = FakeTransport()
        session.attach(next, for: shown)
        XCTAssertTrue(next.paused, "nothing plays by itself")
        // Play in the phone ends that, also for a retry with the encoded stream.
        XCTAssertTrue(session.run(.play))
        XCTAssertFalse(session.holds)
        XCTAssertFalse(next.paused)

        // Without sleep a refusal is told at once.
        session.releaseStream(shown)
        refusals = 1
        let refused = await session.stream(shown)
        XCTAssertNil(refused)
        XCTAssertEqual(session.playback.phase, .failed)
    }

    func testStopANewChoiceAndSignOutForgetTheFilmOfBeforeSleep() async throws {
        let session = await makeSession()
        func sleep() async {
            _ = await choose(session, "film", from: 1500)
            session.setAsleep(true)
            session.setAsleep(false)
            XCTAssertTrue(session.holds)
        }
        await sleep()
        XCTAssertTrue(session.run(.stop))
        XCTAssertNil(session.presentation)
        await sleep()
        _ = await choose(session, "episode")
        XCTAssertEqual(session.place, 0)
        XCTAssertFalse(session.holds, "a new choice plays")
        await sleep()
        session.setAsleep(true)
        _ = await choose(session, "episode")
        XCTAssertTrue(session.holds, "but not if it arrives while the app leaves the screen")
        await session.signOut()
        session.setAsleep(false)
        XCTAssertNil(session.presentation)
    }

    func testClosedTitleAfterSleepStopsAtTheFirstRefusal() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        session.setAsleep(true)
        session.setAsleep(false)
        session.retryPause = .milliseconds(5)
        session.retryLimit = .milliseconds(100)
        policyReply = try JSONDecoder().decode(TVReply.self, from: Data(#"{"error":"Closed","policyRefusal":true}"#.utf8))
        let url = await session.stream(shown)
        XCTAssertNil(url)
        XCTAssertEqual(plays.count, 1)
        XCTAssertEqual(session.remoteState().message, "Closed")
    }

    func testAServerThatStaysAwayAfterSleepIsReportedInTime() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        session.setAsleep(true)
        session.setAsleep(false)
        session.retryPause = .milliseconds(5)
        session.retryLimit = .milliseconds(200)
        refusals = .max
        // Play during an attempt does not end the attempts.
        onRefusal = { session.playPressed() }
        let begun = ContinuousClock.now
        let url = await session.stream(shown)
        XCTAssertNil(url)
        XCTAssertFalse(session.holds)
        XCTAssertGreaterThan(plays.count, 2)
        XCTAssertLessThan(begun.duration(to: .now), .seconds(2))
        XCTAssertEqual(session.playback.phase, .failed)

        // The first request counts as well: it can take longer than the limit.
        session.releaseStream(shown)
        session.setAsleep(true)
        session.setAsleep(false)
        onRefusal = { try? await Task.sleep(for: .milliseconds(250)) }
        let before = plays.count
        _ = await session.stream(shown)
        XCTAssertEqual(plays.count, before + 1)
    }

    func testPlayOnTheSiriRemoteCountsUntilThereIsAPicture() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        /// Leaves the screen with a picture on it, and comes back.
        func sleep() async {
            _ = await session.stream(shown)
            session.reached(.picture, shown)
            session.setAsleep(true)
            session.setAsleep(false)
            XCTAssertTrue(session.holds)
        }
        await sleep()
        // Before there is a stream, with the old picture long gone.
        session.playPressed()
        _ = await session.stream(shown)
        let first = FakeTransport()
        session.attach(first, for: shown)
        XCTAssertFalse(first.paused)

        session.releaseStream(shown)
        await sleep()
        _ = await session.stream(shown)
        let second = FakeTransport()
        session.attach(second, for: shown)
        XCTAssertTrue(second.paused)
        session.playPressed()
        XCTAssertFalse(second.paused, "a player without a picture starts")

        session.releaseStream(shown)
        await sleep()
        _ = await session.stream(shown)
        let third = FakeTransport()
        session.attach(third, for: shown)
        session.reached(.picture, shown)
        session.playPressed()
        XCTAssertTrue(third.paused, "the player itself answers now")
    }

    func testTimeAsleepIsNotWaiting() {
        var waited = TVWaiting()
        var now = ContinuousClock.now
        waited.observe(true, at: now)
        for _ in 0..<40 {
            now += .milliseconds(250)
            waited.observe(true, at: now)
        }
        XCTAssertEqual(waited.time, .seconds(10))
        now += .seconds(8 * 3600)
        waited.observe(true, at: now)
        XCTAssertEqual(waited.time, .seconds(11))
        waited.observe(false, at: now)
        XCTAssertEqual(waited.time, .zero)
    }

    func testTheReceiptGetsTheTimeOfEachStageAndNothingElse() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        _ = await session.stream(shown)
        session.reached(.ready, shown)
        session.reached(.picture, shown)
        let first = session.opening.picture
        session.reached(.picture, shown)
        XCTAssertEqual(session.opening.picture, first, "the first picture counts")
        for _ in 0..<50 where session.playback.opening?.server == nil { await Task.yield() }
        session.report(shown, phase: .playing, seconds: 1, hasVideo: true)
        let json = try JSONSerialization.jsonObject(with: JSONEncoder().encode(session.playback)) as? [String: Any]
        let opening = try XCTUnwrap(json?["opening"] as? [String: Any])
        XCTAssertEqual(Set(opening.keys), ["copied", "retried", "url", "ready", "picture", "server"])
        XCTAssertEqual(opening["server"] as? [String: Int], ["master": 12, "playlist": 30, "init": 5, "segment": 700])
        let url = try XCTUnwrap(session.opening.url), ready = try XCTUnwrap(session.opening.ready)
        XCTAssertLessThanOrEqual(url, ready)
        XCTAssertLessThanOrEqual(ready, try XCTUnwrap(first))
        _ = await choose(session, "episode")
        XCTAssertNil(session.opening.picture, "the next video starts its own clock")
    }

    func testAnotherChoiceReplacesWhatPlaysAndTheOldScreenCannotCloseIt() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let first = try XCTUnwrap(session.presentation)
        _ = await session.stream(first)
        let opens = session.opens
        let refused = await choose(session, "episode")
        XCTAssertNil(refused)
        let second = try XCTUnwrap(session.presentation)
        XCTAssertGreaterThan(session.opens, opens, "a new source for the phone")
        let url = await session.stream(second)
        XCTAssertNotNil(url, "the first stream was given back")
        XCTAssertEqual(Array(actions.suffix(3)), ["row", "tvstop", "tvplay"])
        session.attach(FakeTransport(), for: first)
        XCTAssertNil(session.transport, "a late player of the old video controls nothing")
        session.closeVideo(first)
        XCTAssertEqual(session.presentation?.id, second.id)
        XCTAssertEqual(session.remoteState().title, "Arrival")
    }

    func testPhoneLogDistinguishesRemoteCommandsFromLocalControls() async throws {
        let session = await makeSession()
        let player = TVRemotePlayer(session: session, household: TVHousehold(session: session)) { _ in }
        var lines: [String] = []
        player.logCommand = { lines.append($0) }
        XCTAssertFalse(player.run(.track("private-id")))
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        let transport = FakeTransport()
        session.attach(transport, for: shown)
        session.report(shown, phase: .playing, seconds: 1, hasVideo: true)
        XCTAssertTrue(player.run(.pause))
        XCTAssertTrue(player.run(.play))
        XCTAssertTrue(session.pause(true))
        XCTAssertEqual(lines, [
            "source=phone-remote action=track accepted=false before=idle after=idle",
            "source=phone-remote action=pause accepted=true before=playing after=paused",
            "source=phone-remote action=play accepted=true before=paused after=playing"
        ])
    }

    func testCommandsMoveThePlayerAndWhatATVLacksDoesNothing() async throws {
        let session = await makeSession()
        XCTAssertFalse(session.run(.pause))
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        let transport = FakeTransport()
        session.attach(transport, for: shown)
        session.report(shown, phase: .playing, seconds: 1, hasVideo: true)
        XCTAssertTrue(session.run(.pause))
        XCTAssertEqual(session.remoteState().status, .paused)
        XCTAssertTrue(session.run(.toggle))
        XCTAssertFalse(transport.paused)
        XCTAssertTrue(session.run(.seek(600)))
        XCTAssertTrue(session.run(.skip(-1000)))
        XCTAssertEqual(transport.position, 0)
        XCTAssertTrue(session.run(.seek(99_999)))
        XCTAssertEqual(transport.position, 5400)
        for command in [PhoneCommand.volume(20), .mute(true), .fullscreen(false), .next, .previous, .seek(.nan)] {
            XCTAssertFalse(session.run(command))
        }
        XCTAssertEqual(session.remoteState().volume, 100)
        XCTAssertTrue(session.run(.stop))
        XCTAssertNil(session.presentation)
        XCTAssertEqual(session.remoteState(), RemoteHostState())
    }

    /// #2052
    func testAPhonePressesSkipIntroOnlyWhileThatButtonIsThere() async throws {
        let session = await makeSession()
        var changes = 0, presses: [String] = []
        session.onPlaybackChange = { changes += 1 }
        _ = await choose(session, "episode")
        XCTAssertNil(session.remoteState().skipIntro)
        func button(_ name: String) -> TVSkipIntro { TVSkipIntro { presses.append(name); return true } }
        let first = button("first"), second = button("second")
        XCTAssertNotEqual(first.id, second.id)
        XCTAssertNotNil(first.id.wholeMatch(of: #/[0-9a-f]{16}/#), "what the core takes for an id")

        changes = 0
        session.skipIntro = first
        XCTAssertEqual(changes, 1, "a phone hears of it at once")
        XCTAssertEqual(session.remoteState().skipIntro, first.id)
        XCTAssertFalse(session.run(.skipIntro(second.id)))
        XCTAssertTrue(session.run(.skipIntro(first.id)))
        XCTAssertEqual(presses, ["first"])

        session.withdraw(skipIntro: second.id)
        XCTAssertEqual(session.remoteState().skipIntro, first.id, "another player has lost a button")
        XCTAssertEqual(changes, 1)
        session.withdraw(skipIntro: first.id)
        XCTAssertEqual(changes, 2)
        XCTAssertNil(session.remoteState().skipIntro)
        XCTAssertFalse(session.run(.skipIntro(first.id)), "a late press moves nothing")
        session.skipIntro = second
        XCTAssertFalse(session.run(.skipIntro(first.id)), "it was of another time")
        XCTAssertEqual(presses, ["first"])
    }

    func testTheDocumentsOfSkipIntroAndOfTheEpisodesAreThoseOfTheCore() throws {
        let command = try JSONDecoder().decode(PhoneCommand.self, from: Data(#"{"action":"skip_intro","value":"00ff00ff00ff00ff"}"#.utf8))
        XCTAssertEqual(command, .skipIntro("00ff00ff00ff00ff"))
        var state = RemoteHostState()
        XCTAssertFalse(try XCTUnwrap(RemoteJSON.encode(state)).contains("skip_intro"))
        state.skipIntro = "00ff00ff00ff00ff"
        XCTAssertTrue(try XCTUnwrap(RemoteJSON.encode(state)).contains(#""skip_intro":"00ff00ff00ff00ff""#))
        let features = try XCTUnwrap(RemoteJSON.encode(RemoteFeatures(skipIntro: true, episodes: true)))
        XCTAssertTrue(features.contains(#""skip_intro":true"#) && features.contains(#""episodes":true"#), features)
        XCTAssertFalse(RemoteFeatures().skipIntro || RemoteFeatures().episodes)
    }

    func testARefusedOrReplacedChoiceLeavesTheScreenAlone() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        let unknown = await choose(session, "gone")
        XCTAssertEqual(unknown, "This list is out of date. Open it again.")
        let late = await choose(session, "episode", wanted: { false })
        XCTAssertEqual(late, "Something else was chosen on the Apple TV.")
        XCTAssertEqual(session.presentation?.id, shown.id)
        await session.signOut()
        let signedOut = await choose(session, "film")
        XCTAssertEqual(signedOut, "Sign in to Jellyfin on the Apple TV.")
        XCTAssertNil(session.presentation)
    }

    func testAFailureIsOneSentenceWithoutTheServersText() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        session.reportFailure(shown, at: .timeout, error: NSError(domain: "https://example.org/secret", code: 1))
        XCTAssertEqual(session.remoteState().status, .error)
        XCTAssertEqual(session.remoteState().message, "The video took too long to load.")
        XCTAssertFalse(session.run(.play))
    }

    /// #1799
    func testAPhoneThatResumesSendsTheFileOfItsPlaceAndOneThatDoesNotSendsNone() async throws {
        let session = await makeSession()
        let player = TVRemotePlayer(session: session, household: TVHousehold(session: session)) { _ in }
        for resume in [true, false] {
            let text = """
            {"id":"1","title":"Last Local","resume":\(resume),
             "media":{"source":"jellyfin","item":"film","position":1500,"edition":"cut"}}
            """
            let request = try JSONDecoder().decode(PhonePlay.self, from: Data(text.utf8))
            let before = session.opens
            player.play(request, wanted: { true }) { XCTFail($0) }
            for _ in 0..<200 where session.opens == before { await Task.yield() }
            let shown = try XCTUnwrap(session.presentation)
            _ = await session.stream(shown)
            let listed = plays.last?["phoneResume"] as? [String: Any]
            XCTAssertEqual(listed?["position"] as? Double, resume ? 1500 : nil)
            XCTAssertEqual(listed?["edition"] as? String, resume ? "cut" : nil)
            XCTAssertEqual(plays.last?["start"] as? Double, resume ? 1500 : 0)
        }
    }

    func testPhonesAndTheSwitchSurviveEmptiedCaches() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = MemoryVault()
        var vault = TVRemoteVault(directory: root, store: store)
        vault.keep()
        XCTAssertEqual(store.saves, 0, "nothing to keep yet")
        let phones = root.appendingPathComponent("remote/phones.json")
        try FileManager.default.createDirectory(at: phones.deletingLastPathComponent(), withIntermediateDirectories: true)
        let identity = root.appendingPathComponent("remote/identity.json")
        try Data("list".utf8).write(to: phones)
        try Data("certificate".utf8).write(to: identity)
        try Data("switch".utf8).write(to: root.appendingPathComponent("settings.json"))
        vault.keep()
        vault.keep()
        XCTAssertEqual(store.saves, 1)
        try FileManager.default.removeItem(at: root)
        vault = TVRemoteVault(directory: root, store: store)
        XCTAssertEqual(try Data(contentsOf: phones), Data("list".utf8))
        XCTAssertEqual(try Data(contentsOf: identity), Data("certificate".utf8), "the phone sees the same Apple TV")
        let mode = try FileManager.default.attributesOfItem(atPath: identity.path)[.posixPermissions] as? Int
        XCTAssertEqual(mode, 0o600)
        XCTAssertEqual(try Data(contentsOf: root.appendingPathComponent("settings.json")), Data("switch".utf8))
        // A list that is there is newer than the copy.
        try Data("newer".utf8).write(to: phones)
        _ = TVRemoteVault(directory: root, store: store)
        XCTAssertEqual(try Data(contentsOf: phones), Data("newer".utf8))
    }
    func testACopyFromBeforeTheIdentityLoadsAndGetsIt() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = MemoryVault()
        store.data = try JSONEncoder().encode(["settings.json": Data("switch".utf8), "remote/phones.json": Data("list".utf8)])
        var vault = TVRemoteVault(directory: root, store: store)
        let identity = root.appendingPathComponent("remote/identity.json")
        XCTAssertEqual(try Data(contentsOf: root.appendingPathComponent("remote/phones.json")), Data("list".utf8))
        XCTAssertFalse(FileManager.default.fileExists(atPath: identity.path))
        // The server makes one when it starts. Neither the phones nor the switch change.
        try Data("certificate".utf8).write(to: identity)
        vault.keep()
        XCTAssertEqual(store.saves, 1)
        try FileManager.default.removeItem(at: root)
        vault = TVRemoteVault(directory: root, store: store)
        XCTAssertEqual(try Data(contentsOf: identity), Data("certificate".utf8))
    }
}
