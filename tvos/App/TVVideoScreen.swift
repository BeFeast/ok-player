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
                if runner.loading {
                    VStack(spacing: 25) {
                        ProgressView()
                        Text(request.item.title).font(.headline).lineLimit(2)
                        Text("Opening video…").font(.callout).foregroundStyle(.secondary)
                    }
                    .padding(44)
                    .background(.black.opacity(0.72), in: RoundedRectangle(cornerRadius: 24))
                    .allowsHitTesting(false)
                } else if let note = runner.note ?? session.trackProblem {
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
        .onDisappear { runner.finish(.stopped) }
    }

    private struct Run: Equatable {
        let attempt: Int
        let asleep: Bool
    }
}
