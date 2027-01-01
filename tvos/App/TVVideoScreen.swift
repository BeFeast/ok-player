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
    private let session: TVSession
    private let request: TVPresentation
    @Environment(\.scenePhase) private var phase
    @State private var runner: VideoRunner

    init(session: TVSession, request: TVPresentation) {
        self.session = session
        self.request = request
        _runner = State(initialValue: VideoRunner(session: session, request: request))
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if let failure = runner.failure {
                VStack(spacing: 30) {
                    Image(systemName: "exclamationmark.triangle").font(.title)
                    Text(request.item.title).font(.title2).lineLimit(2)
                    Text(failure).foregroundStyle(.secondary)
                    HStack(spacing: 35) {
                        Button("Try Again") { runner.tryAgain() }
                        Button("Back to Library") { runner.finish(.stopped) }
                    }
                }
                .multilineTextAlignment(.center)
                .frame(maxWidth: 1050)
            } else {
                NativePlayer(controller: runner.controller)
                    .id(runner.screen)
                    .ignoresSafeArea()
                if runner.loading, let frame = runner.returnFrame, !session.asleep {
                    ZStack(alignment: .bottomLeading) {
                        Color.black
                        Image(decorative: frame.image, scale: 1)
                            .resizable().scaledToFit()
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                        HStack {
                            if session.holds { Image(systemName: "pause.fill") }
                            else { ProgressView() }
                            Text(Duration.seconds(frame.position).formatted(.time(pattern: .hourMinuteSecond)))
                                .monospacedDigit()
                        }
                        .padding().background(.black.opacity(0.72), in: Capsule()).padding(72)
                    }
                    .ignoresSafeArea()
                    .allowsHitTesting(false)
                } else if runner.loading {
                    VStack(spacing: 25) {
                        ProgressView()
                        Text(request.item.title).font(.headline).lineLimit(2)
                        Text("Opening video…").font(.callout).foregroundStyle(.secondary)
                    }
                    .padding(44)
                    .background(.black.opacity(0.72), in: RoundedRectangle(cornerRadius: 24))
                    .allowsHitTesting(false)
                } else if let note = runner.note {
                    VStack {
                        Text(note)
                            .font(.callout)
                            .padding(.horizontal, 34).padding(.vertical, 18)
                            .background(.black.opacity(0.72), in: Capsule())
                        Spacer()
                    }
                    .padding(.top, 60)
                    .allowsHitTesting(false)
                }
            }
        }
        .preferredColorScheme(.dark)
        .task(id: Run(attempt: runner.attempt, asleep: session.asleep)) { await runner.run() }
        .onChange(of: phase) { _, phase in
            if phase == .inactive { runner.sampleFrame(leaving: true) }
        }
        .onChange(of: runner.failure == nil && session.presentation?.id == request.id &&
                  !session.privateSession && session.user != nil && session.streamRefusal == nil) { _, allowed in
            if !allowed { runner.forgetFrame() }
        }
        .onChange(of: session.policies) { _, _ in runner.forgetFrame() }
        .onChange(of: session.asleep) { _, asleep in
            if asleep { runner.fellAsleep() }
        }
        .onReceive(NotificationCenter.default.publisher(for: .AVPlayerItemDidPlayToEndTime)) { note in
            runner.playedToEnd(note.object as? AVPlayerItem)
        }
        .onReceive(NotificationCenter.default.publisher(for: .AVPlayerItemFailedToPlayToEndTime)) { note in
            runner.failedToPlayToEnd(note.object as? AVPlayerItem,
                                     note.userInfo?[AVPlayerItemFailedToPlayToEndTimeErrorKey] as? Error)
        }
        .onExitCommand { runner.finish(.stopped) }
        .onPlayPauseCommand { session.playPressed() }
        .onDisappear { runner.forgetFrame(); runner.finish(.stopped) }
    }

    private struct Run: Equatable {
        let attempt: Int
        let asleep: Bool
    }
}
