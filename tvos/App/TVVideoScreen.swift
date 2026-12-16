import AVFoundation
import AVKit
import Combine
import SwiftUI

/// Let AVKit own playback commands, scrubbing, captions and the Siri Remote.
private struct NativePlayer: UIViewControllerRepresentable {
    let controller: AVPlayerViewController
    func makeUIViewController(context: Context) -> AVPlayerViewController { controller }
    func updateUIViewController(_ controller: AVPlayerViewController, context: Context) {}
}

@MainActor
struct TVVideoScreen: View {
    let session: TVSession
    let request: TVPresentation

    @State private var controller = AVPlayerViewController()
    @State private var failure: String?
    @State private var loading = true
    @State private var attempt = 0
    @State private var audioActive = false

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if let failure {
                VStack(spacing: 30) {
                    Image(systemName: "exclamationmark.triangle").font(.title)
                    Text(request.item.title).font(.title2).lineLimit(2)
                    Text(failure).foregroundStyle(.secondary)
                    HStack(spacing: 35) {
                        Button("Try Again") {
                            self.failure = nil
                            loading = true
                            attempt += 1
                        }
                        Button("Back to Library") { finish(.stopped) }
                    }
                }
                .multilineTextAlignment(.center)
                .frame(maxWidth: 1050)
            } else {
                NativePlayer(controller: controller)
                    .ignoresSafeArea()
                if loading {
                    VStack(spacing: 25) {
                        ProgressView()
                        Text(request.item.title).font(.headline).lineLimit(2)
                        Text("Opening video…").font(.callout).foregroundStyle(.secondary)
                    }
                    .padding(44)
                    .background(.black.opacity(0.72), in: RoundedRectangle(cornerRadius: 24))
                    .allowsHitTesting(false)
                }
            }
        }
        .preferredColorScheme(.dark)
        .task(id: attempt) { await run() }
        .onReceive(NotificationCenter.default.publisher(for: .AVPlayerItemDidPlayToEndTime)) { note in
            guard let item = note.object as? AVPlayerItem, item === controller.player?.currentItem else { return }
            finish(.ended)
        }
        .onReceive(NotificationCenter.default.publisher(for: .AVPlayerItemFailedToPlayToEndTime)) { note in
            guard let item = note.object as? AVPlayerItem, item === controller.player?.currentItem else { return }
            let error = note.userInfo?[AVPlayerItemFailedToPlayToEndTimeErrorKey] as? Error
            failed(.playToEnd, error ?? item.error)
        }
        .onExitCommand { finish(.stopped) }
        .onDisappear { finish(.stopped) }
    }

    private func run() async {
        let url = await session.stream(request)
        guard !Task.isCancelled, session.presentation?.id == request.id else { return }
        guard let url else {
            failure = "Jellyfin could not open this video. Check the connection and try again."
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
        controller.player = player
        player.play()
        var progress = TVVideoProgress()
        var waitingSince = ContinuousClock.now
        while !Task.isCancelled, controller.player === player, let item = player.currentItem {
            if player.status == .failed || item.status == .failed {
                failed(.player, item.error ?? player.error)
                return
            }
            let visible = controller.isReadyForDisplay
            let playing = player.timeControlStatus == .playing
            let paused = player.timeControlStatus == .paused && visible
            progress.observe(position: player.currentTime().seconds, playing: playing, displaying: visible)
            let waiting = !visible || (!playing && !paused)
            if !waiting { waitingSince = .now }
            if waitingSince.duration(to: .now) > .seconds(45) {
                failed(.timeout, nil)
                return
            }
            loading = waiting
            let phase: TVPlayback.Phase = waiting ? .loading : (playing ? .playing : .paused)
            // Report the first few seconds closely, then only once per minute.
            let interval = progress.seconds < 6 ? 1.0 : 60.0
            if session.playback.phase != phase || session.playback.hasVideo != visible
                || progress.seconds - session.playback.playedSeconds >= interval {
                session.report(request, phase: phase, seconds: progress.seconds, hasVideo: visible)
            }
            do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
        }
    }

    private func releasePlayer() {
        controller.player?.pause()
        controller.player?.replaceCurrentItem(with: nil)
        controller.player = nil
        if audioActive {
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            audioActive = false
        }
    }

    private func failed(_ stage: TVPlayback.FailureStage, _ error: Error?) {
        let code = controller.player?.currentItem?.errorLog()?.events.last?.errorStatusCode
        session.reportFailure(request, at: stage, error: error, streamCode: code)
        releasePlayer()
        session.releaseStream(request)
        switch stage {
        case .audioSession:
            failure = "Apple TV could not start the audio session."
        case .timeout:
            failure = "The video took too long to load."
        default:
            failure = "The video stream could not be played."
        }
    }

    private func finish(_ phase: TVPlayback.Phase) {
        releasePlayer()
        session.closeVideo(request, phase: phase)
    }
}
