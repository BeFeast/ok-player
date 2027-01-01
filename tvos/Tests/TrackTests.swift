import XCTest
@testable import TVSession

@MainActor
private final class FakeTransport: TVTransport {
    var position = 0.0
    var duration: Double? = 5400
    var paused = false
    /// Nil: as the player says.
    var viewer: Bool?
    var pausedByViewer: Bool { viewer ?? paused }
    func setPaused(_ paused: Bool) { self.paused = paused }
    func seek(to seconds: Double) { position = seconds }
}

private final class NoStore: TVStore {
    let source = TVGrantSource.none
    func load() throws -> TVGrant? { nil }
    func save(_ grant: TVGrant?) throws {}
}

/// The sounds and the subtitles of a film, chosen on the screen or on a phone.
@MainActor
final class TrackTests: XCTestCase {
    private var plays: [[String: Any]] = []
    /// Sounds that the server does not open.
    private var broken: Set<String> = []
    /// Runs while the server is asked for a stream.
    private var onPlay: (() async -> Void)?
    private var sounds = ["rus", "eng"]

    private func tracks(of film: String, on wanted: String?) -> TVTracks {
        let audio = sounds.map { TVTrack(id: "\(film)-\($0)", name: $0) }
        let subtitles = ["off", "heb", "sdh"].map { TVTrack(id: "\(film)-\($0)", name: $0) }
        return TVTracks(audio: audio, subtitles: subtitles, audioOn: audio.first { $0.id == wanted }?.id ?? audio.first?.id)
    }

    private func makeSession() async -> TVSession {
        let session = TVSession(store: NoStore(), address: "https://example.org", waitForPoll: {}) { [self] request in
            switch request["action"] as? String ?? "" {
            case "connect": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [])
            case "credential": return TVReply(server: "https://example.org", credential: "opaque")
            case "row", "tvrestore":
                let id = request["id"] as? String ?? ""
                return TVReply(items: [TVRow(id: id, title: id, kind: "Movie")])
            case "tvplay":
                plays.append(request)
                let (film, sound) = (request["id"] as? String ?? "", request["audio"] as? String)
                let act = onPlay
                onPlay = nil
                await act?()
                if let sound, broken.contains(sound) { return TVReply(error: "No.") }
                return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", copied: request["safe"] as? Bool == false,
                               tracks: tracks(of: film, on: sound))
            default: return TVReply()
            }
        }
        session.problemTime = .milliseconds(20)
        await session.pair()
        return session
    }

    /// Opens the stream as the screen does, up to its first picture.
    private func show(_ session: TVSession, _ player: FakeTransport, safe: Bool = false) async throws {
        let request = try XCTUnwrap(session.presentation)
        session.openAnew = {
            session.lostStream(request)
            session.attach(nil, for: request)
        }
        let url = await session.stream(request, safe: safe)
        _ = try XCTUnwrap(url)
        session.attach(player, for: request)
        player.position = session.place
        session.reached(.picture, request)
        session.report(request, phase: player.paused ? .paused : .playing, seconds: 1, hasVideo: true)
    }

    private func film(_ session: TVSession, _ id: String = "one") async throws -> FakeTransport {
        await session.playChosen(id, from: 0, wanted: { true }) { XCTFail($0) }
        let player = FakeTransport()
        try await show(session, player)
        return player
    }

    func testAnotherSoundGoesOnAtTheSameSecondPlayingOrPaused() async throws {
        let session = await makeSession()
        var player = try await film(session)
        XCTAssertNil(plays[0]["audio"])
        XCTAssertEqual(session.remoteState().tracks?.audioOn, "one-rus")
        for (sound, paused) in [("one-eng", false), ("one-rus", true), ("one-eng", true)] {
            player.setPaused(paused)
            player.position += 1234.5
            let place = player.position
            XCTAssertTrue(session.run(.track(sound)))
            let waiting = session.remoteState()
            XCTAssertEqual(waiting.tracks?.pending, sound)
            XCTAssertNotEqual(waiting.tracks?.audioOn, sound, "what is on, not what was asked for")
            XCTAssertEqual(waiting.status, .opening)
            XCTAssertEqual(waiting.position, place)
            XCTAssertEqual(waiting.duration, 5400)
            let next = FakeTransport()
            try await show(session, next)
            XCTAssertEqual(plays.last?["audio"] as? String, sound)
            XCTAssertEqual(plays.last?["start"] as? Double, place)
            XCTAssertEqual(next.paused, paused)
            XCTAssertEqual(session.remoteState().tracks?.audioOn, sound)
            XCTAssertNil(session.remoteState().tracks?.pending)
            player = next
        }
        // The one that is on needs no other stream.
        let count = plays.count
        XCTAssertTrue(session.run(.track("one-eng")))
        XCTAssertNotNil(session.transport)
        XCTAssertEqual(plays.count, count)
    }

    func testAChoiceDuringASeekCountsFromWhereItGoes() async throws {
        let session = await makeSession()
        _ = try await film(session)
        XCTAssertTrue(session.run(.seek(3000)))
        XCTAssertTrue(session.run(.track("one-eng")))
        try await show(session, FakeTransport())
        XCTAssertEqual(plays.last?["start"] as? Double, 3000)
    }

    func testALateChoiceDoesNothingInTheNextFilm() async throws {
        let session = await makeSession()
        _ = try await film(session)
        XCTAssertTrue(session.run(.track("one-heb")))
        _ = try await film(session, "two")
        let count = plays.count
        for late in ["one-eng", "one-heb", "one-off"] { XCTAssertFalse(session.run(.track(late)), late) }
        XCTAssertEqual(plays.count, count)
        XCTAssertNotNil(session.transport)
        XCTAssertNil(session.subtitles(of: try XCTUnwrap(session.presentation)))
        XCTAssertTrue(session.stop())
        XCTAssertFalse(session.run(.track("two-eng")))
        XCTAssertNil(session.remoteState().tracks)
    }

    func testASoundThatDoesNotOpenGivesWayToTheOneBeforeAndSaysSo() async throws {
        let session = await makeSession()
        let player = try await film(session)
        let request = try XCTUnwrap(session.presentation)
        player.position = 900
        player.setPaused(true)
        broken = ["one-eng"]
        XCTAssertTrue(session.run(.track("one-eng")))
        let url = await session.stream(request)
        XCTAssertNil(url)
        XCTAssertTrue(session.takeBackSound(request))
        session.releaseStream(request)
        XCTAssertEqual(session.remoteState().tracks?.problem, TVSession.soundFailed)
        session.problemTime = .seconds(60)
        let again = FakeTransport()
        try await show(session, again)
        XCTAssertNil(plays.last?["audio"], "as it was asked for before")
        XCTAssertEqual(plays.last?["start"] as? Double, 900)
        XCTAssertTrue(again.paused)
        XCTAssertEqual(session.remoteState().tracks?.audioOn, "one-rus")
        XCTAssertEqual(session.trackProblem, TVSession.soundFailed, "there is somebody to read it now")
        XCTAssertFalse(session.takeBackSound(request), "only once")
    }

    func testAStreamThatShowsNothingIsEncodedFirstAndThenTheEarlierSoundComesBack() async throws {
        let session = await makeSession()
        _ = try await film(session)
        let request = try XCTUnwrap(session.presentation)
        XCTAssertEqual(session.answer(.player, request, safe: false), .tell, "no sound was chosen")
        XCTAssertTrue(session.run(.track("one-eng")))
        _ = await session.stream(request)
        XCTAssertEqual(session.answer(.timeout, request, safe: false), .encode)
        session.releaseStream(request)
        _ = await session.stream(request, safe: true)
        XCTAssertEqual(plays.last?["audio"] as? String, "one-eng")
        XCTAssertEqual(session.answer(.timeout, request, safe: true), .earlierSound)
        session.releaseStream(request)
        try await show(session, FakeTransport())
        XCTAssertEqual(session.remoteState().tracks?.audioOn, "one-rus")
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertNil(session.trackProblem, "it was told for a while")
    }

    func testTheLastOfTwoChoicesWinsWhileTheFilmOpens() async throws {
        sounds = ["rus", "eng", "heb"]
        let session = await makeSession()
        let player = try await film(session)
        player.position = 700
        let request = try XCTUnwrap(session.presentation)
        XCTAssertTrue(session.run(.track("one-eng")))
        var attempt = 0
        session.openAnew = { attempt += 1; session.lostStream(request) }
        onPlay = { XCTAssertTrue(session.run(.track("one-rus"))) }
        let old = await session.stream(request, current: { attempt == 0 })
        XCTAssertNil(old, "the answer to the first choice opens nothing")
        XCTAssertEqual(session.remoteState().tracks?.pending, "one-rus")
        // A player that has no picture yet can stand still by itself.
        let waiting = FakeTransport()
        _ = await session.stream(request)
        session.attach(waiting, for: request)
        (waiting.paused, waiting.viewer) = (true, false)
        XCTAssertTrue(session.run(.track("one-eng")))
        let shown = FakeTransport()
        try await show(session, shown)
        XCTAssertFalse(shown.paused)
        XCTAssertEqual(plays.last?["audio"] as? String, "one-eng")
        XCTAssertEqual(plays.last?["start"] as? Double, 700)
    }

    func testSubtitlesChangeWithoutAnotherStreamAndThePhoneSeesWhatIsOn() async throws {
        let session = await makeSession()
        _ = try await film(session)
        let request = try XCTUnwrap(session.presentation)
        var shown: [TVSubtitleChoice] = []
        session.showSubtitles = { shown.append($0) }
        XCTAssertEqual(session.remoteState().tracks?.subtitlesOn, "one-off")
        XCTAssertTrue(session.run(.track("one-sdh")))
        XCTAssertEqual(shown, [.track("sdh")])
        XCTAssertEqual(session.subtitles(of: request), .track("sdh"))
        XCTAssertEqual(session.remoteState().tracks?.subtitlesOn, "one-off", "the player has not done it yet")
        session.shows(TVSubtitlesOn(name: "sdh", loading: true), request)
        XCTAssertEqual(session.remoteState().tracks?.subtitlesOn, "one-sdh")
        XCTAssertEqual(session.remoteState().tracks?.pending, "one-sdh")
        session.shows(TVSubtitlesOn(name: "sdh", problem: "No text."), request)
        XCTAssertNil(session.remoteState().tracks?.pending)
        XCTAssertEqual(session.remoteState().tracks?.problem, "No text.")
        XCTAssertTrue(session.run(.track("one-off")))
        XCTAssertEqual(shown.last, .off)
        XCTAssertEqual(plays.count, 1)
    }

    func testAChoiceIsKeptForTheFilmAndAPrivateSessionLeavesNone() async throws {
        let session = await makeSession()
        _ = try await film(session)
        XCTAssertTrue(session.run(.track("one-eng")))
        try await show(session, FakeTransport())
        _ = try await film(session, "two")
        XCTAssertNil(plays.last?["audio"])
        _ = try await film(session)
        XCTAssertEqual(plays.last?["audio"] as? String, "one-eng")
        await session.setPrivate(true)
        _ = try await film(session)
        XCTAssertNil(plays.last?["audio"])
        XCTAssertTrue(session.run(.track("one-eng")))
        await session.setPrivate(false)
        _ = try await film(session)
        XCTAssertNil(plays.last?["audio"])
        // Another file has come under the same film.
        XCTAssertTrue(session.run(.track("one-eng")))
        sounds = ["rus"]
        session.problemTime = .seconds(60)
        try await show(session, FakeTransport())
        XCTAssertEqual(session.trackProblem, TVSession.soundIsGone)
        XCTAssertEqual(session.remoteState().tracks?.audioOn, "one-rus")
        XCTAssertNil(session.remoteState().tracks?.pending)
    }

    func testAnUpdateBringsTheChosenTracksBackWithTheFilm() async throws {
        for (subtitles, kept) in [("one-sdh", "sdh"), ("one-off", "")] {
            let old = await makeSession()
            _ = try await film(old)
            let request = try XCTUnwrap(old.presentation)
            XCTAssertNil(old.keptTracks(of: request), "nothing was chosen")
            XCTAssertTrue(old.run(.track("one-eng")))
            try await show(old, FakeTransport())
            XCTAssertTrue(old.run(.track(subtitles)))
            let tracks = try XCTUnwrap(old.keptTracks(of: request))
            XCTAssertEqual(tracks, TVKeptTracks(sound: "one-eng", subtitles: kept))

            let place = TVUpdatePlace(id: UUID(), build: 2, at: 1, account: "a", item: "one", revision: "r", position: 30, tracks: tracks)
            let read = try JSONDecoder().decode(TVUpdatePlace.self, from: JSONEncoder().encode(place))
            let new = await makeSession()
            await new.restoreUpdate(item: read.item, position: read.position, tracks: read.tracks, wanted: { true }) { _, _, _ in false }
            let player = FakeTransport()
            try await show(new, player)
            XCTAssertTrue(player.paused)
            XCTAssertEqual(plays.last?["audio"] as? String, "one-eng")
            XCTAssertEqual(plays.last?["start"] as? Double, 30)
            XCTAssertEqual(new.subtitles(of: try XCTUnwrap(new.presentation)), kept.isEmpty ? .off : .track("sdh"))
        }
    }

    func testAnUpdateKeepsNoTrackOfAPrivateSessionAndReadsAnOlderPlace() async throws {
        let session = await makeSession()
        await session.setPrivate(true)
        _ = try await film(session)
        XCTAssertTrue(session.run(.track("one-heb")))
        XCTAssertNil(session.keptTracks(of: try XCTUnwrap(session.presentation)))
        let older = #"{"id":"\#(UUID())","build":2,"at":1,"account":"a","item":"one","revision":"r","position":30}"#
        XCTAssertNil(try JSONDecoder().decode(TVUpdatePlace.self, from: Data(older.utf8)).tracks)
    }

    func testAFilmWithOneSoundAndACoreWithoutTracksPlayAsBefore() async throws {
        sounds = ["rus"]
        let session = await makeSession()
        _ = try await film(session)
        XCTAssertEqual(session.remoteState().tracks?.audio.count, 1)
        XCTAssertTrue(session.run(.track("one-rus")))
        XCTAssertEqual(plays.count, 1)
        let reply = try JSONDecoder().decode(TVReply.self, from: Data(#"{"stream":"x","copied":true}"#.utf8))
        XCTAssertNil(reply.tracks)
    }

    func testTheDocumentsAreTheOnesOfTheCore() throws {
        let reply = #"{"tracks":{"audio":[{"id":"a","name":"Hebrew · עברית"}],"audioOn":"a","subtitles":[],"note":"Pictures only"}}"#
        let tracks = try JSONDecoder().decode(TVReply.self, from: Data(reply.utf8)).tracks
        XCTAssertEqual(tracks, TVTracks(audio: [TVTrack(id: "a", name: "Hebrew · עברית")], audioOn: "a", note: "Pictures only"))
        let command = try JSONDecoder().decode(PhoneCommand.self, from: Data(#"{"action":"track","value":"00ff"}"#.utf8))
        XCTAssertEqual(command, .track("00ff"))
        var state = RemoteHostState()
        XCTAssertFalse(try XCTUnwrap(RemoteJSON.encode(state)).contains("tracks"))
        state.tracks = .init(audioOn: "a", subtitlesOn: "b")
        let text = try XCTUnwrap(RemoteJSON.encode(state))
        XCTAssertTrue(text.contains(#""audio_on":"a""#) && text.contains(#""subtitles_on":"b""#), text)
        XCTAssertTrue(try XCTUnwrap(RemoteJSON.encode(RemoteFeatures(tracks: true))).contains(#""tracks":true"#))
        XCTAssertFalse(RemoteFeatures().tracks)
    }
}
