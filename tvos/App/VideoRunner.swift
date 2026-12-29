import AVFoundation
import AVKit
import Observation

/// What a phone reads and moves. AVKit keeps owning the picture and the Siri Remote.
@MainActor
private final class PlayerTransport: TVTransport {
    private let player: AVPlayer
    private var target: Double?
    private var seeks = 0

    init(_ player: AVPlayer, from start: Double) {
        self.player = player
        target = start > 0 ? start : nil
    }

    var position: Double {
        let now = player.currentTime().seconds
        return target ?? (now.isFinite ? max(0, now) : 0)
    }
    var duration: Double? {
        player.currentItem.map(\.duration.seconds).flatMap { $0.isFinite && $0 > 0 ? $0 : nil }
    }
    var paused: Bool { player.timeControlStatus == .paused }
    private(set) var pausedByViewer = false
    func setPaused(_ paused: Bool) {
        pausedByViewer = paused
        paused ? player.pause() : player.play()
    }
    func seek(to seconds: Double) {
        // Now, not when the task runs: the phone's reply already shows it.
        let mine = aim(at: seconds)
        Task { await move(to: seconds, mine) }
    }

    /// The stream itself opens at the resume point. Until then that is the position.
    func opened() { if seeks == 0 { target = nil } }

    private func aim(at seconds: Double) -> Int {
        target = seconds
        seeks += 1
        return seeks
    }

    private func move(to seconds: Double, _ mine: Int) async {
        let margin = CMTime(seconds: 1, preferredTimescale: 600)
        _ = await player.seek(to: CMTime(seconds: seconds, preferredTimescale: 600),
                              toleranceBefore: margin, toleranceAfter: margin)
        // A newer seek keeps its own target.
        if mine == seeks { target = nil }
    }
}

/// Plays one video of the session: asks for its stream, feeds the player, watches over it and gives
/// the stream back. The screen shows `controller` and what is published here.
@MainActor @Observable
final class VideoRunner {
    let session: TVSession
    let request: TVPresentation
    let controller = AVPlayerViewController()

    private(set) var failure: String?
    private(set) var loading = true
    private(set) var attempt = 0
    @ObservationIgnored private var audioActive = false
    /// Copying this video has failed. The server encodes it instead.
    @ObservationIgnored private var safe = false

    init(session: TVSession, request: TVPresentation) {
        self.session = session
        self.request = request
    }

    func tryAgain() {
        session.release()
        failure = nil
        safe = false
        loading = true
        attempt += 1
    }

    /// The app has left the screen.
    func fellAsleep() {
        guard failure == nil else { return }
        releasePlayer()
        loading = true
    }

    func playedToEnd(_ item: AVPlayerItem?) {
        guard let item, item === controller.player?.currentItem else { return }
        finish(.ended)
    }

    func failedToPlayToEnd(_ item: AVPlayerItem?, _ error: Error?) {
        guard let item, item === controller.player?.currentItem else { return }
        failed(.playToEnd, error ?? item.error)
    }

    func run() async {
        guard !session.asleep, failure == nil else { return }
        let url = await session.stream(request, safe: safe)
        guard !Task.isCancelled, !session.asleep, session.presentation?.id == request.id else { return }
        guard let url else {
            failure = session.streamRefusal ?? TVPlayback.FailureStage.openStream.message
            session.releaseStream(request)
            return
        }
        do {
            let audio = AVAudioSession.sharedInstance()
            try audio.setCategory(.playback, mode: .moviePlayback)
            try audio.setActive(true)
            audioActive = true
        } catch {
            failed(.audioSession, error)
            return
        }
        let player = AVPlayer(url: url)
        // Show the first picture as soon as there is one. The loopback proxy reads ahead of
        // a server in the same house, so waiting for a large buffer only costs time.
        player.automaticallyWaitsToMinimizeStalling = false
        let transport = PlayerTransport(player, from: session.place)
        controller.player = player
        session.attach(transport, for: request)
        var shown = false
        var progress = TVVideoProgress()
        var waited = TVWaiting()
        while !Task.isCancelled, controller.player === player, let item = player.currentItem {
            if player.status == .failed || item.status == .failed {
                failed(.player, item.error ?? player.error)
                return
            }
            if item.status == .readyToPlay {
                transport.opened()
                session.reached(.ready, request)
            }
            let visible = controller.isReadyForDisplay
            if visible, !shown {
                shown = true
                session.reached(.picture, request)
                player.automaticallyWaitsToMinimizeStalling = true
                if player.timeControlStatus == .paused, !transport.pausedByViewer { player.play() }
            }
            session.rememberPlace(request)
            let playing = player.timeControlStatus == .playing
            let paused = player.timeControlStatus == .paused && visible
            progress.observe(position: player.currentTime().seconds, playing: playing, displaying: visible)
            let waiting = !visible || (!playing && !paused)
            waited.observe(waiting)
            // An encoder can take long. A copied stream that shows nothing will not.
            let patience: Duration = session.opening.copied && !shown ? .seconds(20) : .seconds(45)
            if waited.time > patience {
                failed(.timeout, nil)
                return
            }
            if loading != waiting { loading = waiting }
            let phase: TVPlayback.Phase = waiting ? .loading : (playing ? .playing : .paused)
            // Report the first few seconds closely, then only once per minute.
            let interval = progress.seconds < 6 ? 1.0 : 60.0
            if session.playback.phase != phase || session.playback.hasVideo != visible
                || progress.seconds - session.playback.playedSeconds >= interval {
                session.report(request, phase: phase, seconds: progress.seconds, hasVideo: visible)
            }
            // Closely until the picture is there, so that the measured times are right.
            do { try await Task.sleep(for: .milliseconds(shown ? 250 : 50)) } catch { return }
        }
    }

    private func releasePlayer() {
        controller.player?.pause()
        controller.player?.replaceCurrentItem(with: nil)
        controller.player = nil
        session.attach(nil, for: request)
        // The next video already needs the audio when this one was replaced.
        if audioActive, session.presentation == nil || session.presentation?.id == request.id {
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            audioActive = false
        }
    }

    private func failed(_ stage: TVPlayback.FailureStage, _ error: Error?) {
        switch session.answer(stage, request, safe: safe) {
        case .ignore: return
        case .encode:
            releasePlayer()
            session.releaseStream(request)
            safe = true
            loading = true
            attempt += 1
            return
        case .tell: break
        }
        let code = controller.player?.currentItem?.errorLog()?.events.last?.errorStatusCode
        session.reportFailure(request, at: stage, error: error, streamCode: code)
        releasePlayer()
        session.releaseStream(request)
        failure = stage.message
    }

    func finish(_ phase: TVPlayback.Phase) {
        releasePlayer()
        session.closeVideo(request, phase: phase)
    }
}
