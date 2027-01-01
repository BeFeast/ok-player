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
    /// How long it still says that it is paused after `play`.
    var delay = Duration.zero
    /// Nothing plays at all.
    var isBroken = false
    var canPlay = true
    private(set) var stop: TVStop?

    /// Not this app's doing, and not that of a button.
    func stopBySystem() {
        pause()
        (stop, canPlay) = (.system, false)
    }
    /// The button of the remote.
    func press() {
        let wasPaused = isPaused
        if wasPaused { play() } else { pause() }
        stop = wasPaused ? nil : .call
    }

    init(at place: Double) { self.place = place }

    var isReady = true
    var isMuted = false { didSet { if !isMuted, since != nil { wasHeard = true } } }
    var isPaused: Bool { !isPlaying }
    var isPlaying: Bool { since.map { $0.duration(to: .now) >= delay } ?? false }
    var length: Double? { 5400 }
    var seconds: Double {
        guard let since else { return place }
        let gone = since.duration(to: .now).components
        return place + Double(gone.seconds) + Double(gone.attoseconds) / 1e18
    }
    func play() {
        // The word about the pause before can come late too.
        stop = isBroken || delay > .zero ? .call : nil
        guard !isBroken else { return }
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
        await settle(transport, engine) { engine.press() }
        XCTAssertTrue(transport.playing && engine.wasHeard)
        XCTAssertFalse(transport.pausedByViewer)
        XCTAssertEqual(transport.position, 100, accuracy: 1)

        // Before that, it sees a paused one.
        let (early, other) = open()
        early.onJump = { early.press() }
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

    func testAnEngineThatIsSlowToSaySoIsNoButton() async {
        let (engine, transport) = open()
        engine.delay = .milliseconds(150)
        await transport.settle()
        XCTAssertTrue(transport.paused && transport.pausedByViewer && !engine.wasHeard)
        XCTAssertEqual(transport.position, 100, accuracy: 0.3)
    }

    func testAnEngineThatNeverPlaysLeavesTheFilmPaused() async {
        let (engine, transport) = open()
        engine.isBroken = true
        await transport.settle()
        XCTAssertTrue(transport.paused && transport.pausedByViewer && !engine.wasHeard && !engine.isMuted)
    }

    func testAStopByTheSystemIsNoButton() async {
        // The app leaves the screen, and it is told at once or a little later that it may not play.
        for isKnown in [true, false] {
            let (engine, transport) = open()
            await settle(transport, engine) {
                engine.stopBySystem()
                engine.canPlay = !isKnown
            }
            XCTAssertTrue(transport.paused && transport.pausedByViewer && !engine.wasHeard)
        }
        // Nobody says why.
        let (engine, transport) = open()
        await settle(transport, engine) { engine.pause() }
        XCTAssertTrue(transport.paused && !engine.wasHeard)

        // In the middle of the jump.
        let (early, other) = open()
        early.onJump = {
            early.play()
            early.canPlay = false
        }
        await other.settle()
        XCTAssertTrue(other.paused && !early.wasHeard)
    }

    func testTheEndOfTheFileIsNoButton() async {
        let (engine, transport) = open(at: 5398.8)
        await settle(transport, engine) {
            // AVPlayer stops there as if it was asked to.
            engine.press()
            engine.put(5400)
            engine.canPlay = false
        }
        XCTAssertTrue(transport.paused && !engine.wasHeard)

        // So near to it nothing is moved: the film would end.
        let (last, other) = open(at: 5399.5)
        let drawn = last.drawn.count
        await other.settle()
        XCTAssertEqual(last.drawn.count, drawn)
        XCTAssertEqual(other.position, 5399.5)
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
