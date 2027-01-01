import XCTest
@testable import TVSession

/// Plays by the clock. It notes each moment that a viewer would hear.
@MainActor
private final class FakeEngine: TVEngine {
    private var place: Double
    private var since: ContinuousClock.Instant?
    private(set) var wasHeard = false
    /// The places where it stood still after playing: there a line is drawn.
    private(set) var drawn: [Double] = []
    /// What happens in the middle of a jump.
    var onJump: (() -> Void)?

    init(at place: Double) { self.place = place }

    var isReady = true
    var isMuted = false { didSet { if !isMuted, since != nil { wasHeard = true } } }
    var isPaused: Bool { since == nil }
    var isPlaying: Bool { since != nil }
    var length: Double? { 5400 }
    var seconds: Double {
        guard let since else { return place }
        let gone = since.duration(to: .now).components
        return place + Double(gone.seconds) + Double(gone.attoseconds) / 1e18
    }
    func play() {
        if since == nil { since = .now }
        if !isMuted { wasHeard = true }
    }
    func pause() {
        guard since != nil else { return }
        place = seconds
        since = nil
        drawn.append(place)
    }
    func put(_ seconds: Double) {
        place = seconds
        if since != nil { since = .now }
    }
    func jump(to seconds: Double, within margin: Double) async {
        try? await Task.sleep(for: .milliseconds(20))
        if let now = onJump {
            onJump = nil
            now()
        }
        put(seconds)
    }
}

@MainActor
final class PlayerTransportTests: XCTestCase {
    private func open(at place: Double = 100) -> (FakeEngine, TVPlayerTransport) {
        let engine = FakeEngine(at: place)
        let transport = TVPlayerTransport(engine, from: place)
        transport.opened()
        transport.setPaused(true)
        return (engine, transport)
    }

    /// Settles, and does something while the picture moves.
    private func settle(_ transport: TVPlayerTransport, _ engine: FakeEngine, meanwhile: () -> Void) async {
        let task = Task { await transport.settle() }
        for _ in 0..<500 where !engine.isPlaying { try? await Task.sleep(for: .milliseconds(2)) }
        XCTAssertTrue(engine.isPlaying && engine.isMuted && transport.paused && !transport.playing)
        meanwhile()
        await task.value
        XCTAssertFalse(engine.isMuted)
        XCTAssertFalse(transport.settling)
    }

    func testAPausedFilmIsDrawnWhereItStandsWithoutASound() async {
        for place in [100, 0.2] {
            let (engine, transport) = open(at: place)
            await settle(transport, engine) { XCTAssertEqual(transport.position, place) }
            XCTAssertFalse(engine.wasHeard)
            XCTAssertTrue(transport.paused && transport.pausedByViewer)
            XCTAssertEqual(engine.drawn.count, 1)
            XCTAssertEqual(transport.position, place, accuracy: 0.2)
            XCTAssertGreaterThanOrEqual(transport.position, place)
        }
    }

    func testPlayOnTheRemoteWinsWhileThePictureMoves() async {
        let (engine, transport) = open()
        // AVKit sees a film that plays, so its button pauses.
        await settle(transport, engine) { engine.pause() }
        XCTAssertTrue(transport.playing && engine.wasHeard)
        XCTAssertFalse(transport.pausedByViewer)
        XCTAssertEqual(transport.position, 100, accuracy: 1)

        // Before that, it sees a paused one.
        let (early, other) = open()
        early.onJump = { early.play() }
        await other.settle()
        XCTAssertTrue(other.playing && !early.isMuted && !other.pausedByViewer)
    }

    func testPlayOnAPhoneWinsWhileThePictureMoves() async {
        let (engine, transport) = open()
        await settle(transport, engine) {
            transport.setPaused(false)
            XCTAssertTrue(transport.playing && !engine.isMuted, "at once")
        }
        XCTAssertTrue(transport.playing)

        let (early, other) = open()
        early.onJump = { other.setPaused(false) }
        await other.settle()
        XCTAssertTrue(other.playing && !early.isMuted)
    }

    func testASeekWinsAndThePictureIsDrawnAtItsNewPlace() async {
        let (engine, transport) = open()
        await settle(transport, engine) {
            transport.seek(to: 300)
            XCTAssertEqual(transport.position, 300)
        }
        XCTAssertTrue(transport.paused && !engine.wasHeard)
        XCTAssertEqual(transport.position, 300, accuracy: 0.5)
        XCTAssertEqual(engine.drawn.last ?? 0, 300, accuracy: 0.5)

        // The remote skips without asking anybody here.
        for skipped in [110.0, 90] {
            let (engine, transport) = open()
            await settle(transport, engine) { engine.put(skipped) }
            XCTAssertTrue(transport.paused && !engine.wasHeard)
            XCTAssertEqual(transport.position, skipped, accuracy: 0.5)
        }
    }

    func testAFilmThatHasPlayedIsLeftAlone() async {
        let (engine, transport) = open()
        transport.setPaused(false)
        transport.setPaused(true)
        let drawn = engine.drawn.count
        await transport.settle()
        XCTAssertEqual(engine.drawn.count, drawn)
        XCTAssertTrue(transport.paused)
    }
}
