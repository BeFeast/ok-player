import Foundation

/// As much of AVPlayer as the transport needs, so that it runs in tests without AVFoundation.
@MainActor
protocol TVEngine: AnyObject {
    var isReady: Bool { get }
    /// Neither playing nor waiting to.
    var isPaused: Bool { get }
    var isPlaying: Bool { get }
    var seconds: Double { get }
    var length: Double? { get }
    var isMuted: Bool { get set }
    /// Nothing but a viewer keeps it from playing: the app is in front, the file is sound and not at its end.
    var canPlay: Bool { get }
    /// Why it stopped after the last `play`. Nil: it has not, or is not known yet.
    var stop: TVStop? { get }
    func play()
    func pause()
    func jump(to seconds: Double, within margin: Double) async
}

enum TVStop {
    /// Somebody asked for it, like AVKit for a button of the remote.
    case call
    /// The system: the app left the screen, or other audio took over.
    case system
}

/// What a phone reads and moves. AVKit keeps owning the picture and the Siri Remote, whose buttons go to the engine
/// and not through here.
@MainActor
final class TVPlayerTransport: TVTransport {
    private let engine: TVEngine
    private var target: Double?
    private var seeks = 0
    /// How often a phone or the app has paused or played.
    private var orders = 0
    /// `settle` moves the picture. For everybody else the film is paused.
    private(set) var settling = false
    /// It opened paused, and nobody has played it since.
    private var isStill = true

    init(_ engine: TVEngine, from start: Double) {
        self.engine = engine
        target = start > 0 ? start : nil
    }

    var position: Double { target ?? (engine.seconds.isFinite ? max(0, engine.seconds) : 0) }
    var duration: Double? { engine.length }
    var seeking: Bool { target != nil || !(engine.isPaused || engine.isPlaying) }
    var paused: Bool { settling || engine.isPaused }
    var playing: Bool { engine.isPlaying && !settling }
    private(set) var pausedByViewer = false

    func setPaused(_ paused: Bool) {
        orders += 1
        pausedByViewer = paused
        if paused { return engine.pause() }
        isStill = false
        settling = false
        engine.isMuted = false
        engine.play()
    }

    func seek(to seconds: Double) {
        // Now, not when the task runs: the phone's reply already shows it.
        let mine = aim(at: seconds)
        Task {
            await engine.jump(to: seconds, within: 1)
            // A newer seek keeps its own target.
            if mine == seeks { target = nil }
        }
    }

    /// The stream itself opens at the resume point. Until then that is the position.
    func opened() { if seeks == 0 { target = nil } }

    /// A film that opens paused keeps the loading mark of AVKit over its picture, and draws no subtitles, until it
    /// plays. This plays the half second before its place, without a sound. Whatever the viewer does meanwhile wins.
    func settle() async {
        if !engine.isPaused, !settling { isStill = false }
        guard isStill, pausedByViewer, !settling, engine.isReady, engine.canPlay,
              engine.length.map({ engine.seconds < $0 - 1 }) ?? true else { return }
        settling = true
        defer {
            settling = false
            engine.isMuted = false
        }
        // Again when the viewer went to another place meanwhile.
        for _ in 0..<3 {
            guard await isMovedAway() else { return }
            let end = ContinuousClock.now + .seconds(5)
            while target != nil, pausedByViewer, ContinuousClock.now < end, !Task.isCancelled { await rest() }
            guard pausedByViewer, !Task.isCancelled else { return }
        }
    }

    /// One way to the place where the film stands. True: that is not its place any more.
    private func isMovedAway() async -> Bool {
        let place = engine.seconds, start = max(0, place - 0.5)
        let mine = aim(at: place), order = orders
        let isMine = { self.seeks == mine && self.orders == order }
        engine.isMuted = true
        await engine.jump(to: start, within: 0)
        guard isMine() else { return pausedByViewer }
        target = nil
        // Play on the remote: the film was paused until now.
        guard engine.isPaused else {
            if engine.canPlay { viewerPlays() } else { engine.pause() }
            return false
        }
        guard abs(engine.seconds - start) < 1 else { return true }
        target = place
        defer { if seeks == mine { target = nil } }
        engine.play()
        let end = ContinuousClock.now + .seconds(5)
        // The engine can say that it is paused for a while after `play`.
        var hasBegun = false
        while isMine(), ContinuousClock.now < end, !Task.isCancelled, engine.canPlay {
            if !engine.isPaused { hasBegun = true }
            if hasBegun, engine.isPaused {
                // The engine played when the remote was pressed, so AVKit has paused it. The viewer saw a paused
                // film and wants it to play. Without that reason it stays paused.
                for _ in 0..<30 where engine.stop == nil && isMine() { await rest() }
                guard isMine() else { break }
                if engine.stop == .call, engine.canPlay, !Task.isCancelled { viewerPlays(); return false }
                break
            }
            if engine.seconds < start - 1 || (engine.isPlaying && engine.seconds >= place) { break }
            await rest()
        }
        if pausedByViewer { engine.pause() }
        return !isMine() && pausedByViewer
    }

    private func viewerPlays() {
        pausedByViewer = false
        isStill = false
        engine.isMuted = false
        engine.play()
    }

    private func rest() async { try? await Task.sleep(for: .milliseconds(10)) }

    private func aim(at seconds: Double) -> Int {
        target = seconds
        seeks += 1
        return seeks
    }
}
