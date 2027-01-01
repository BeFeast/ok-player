import RemoteKit
import SwiftUI

struct NowPlayingView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    /// The show whose episodes are on the screen.
    @State private var show: Show?

    private struct Show: Identifiable { var id: String }

    private var link: PlayerLink { model.link }

    var body: some View {
        VStack(spacing: 0) {
            header
            if link.hasItem, let state = link.state, let item = state.item {
                controls(state, item)
            } else if let notice = link.notice {
                MessageView(icon: "exclamationmark.triangle", title: "It did not start", detail: notice) { EmptyView() }
            } else {
                MessageView(icon: "play.slash", title: "Nothing is playing", detail: "Pick a film, an episode or a video.") { EmptyView() }
            }
            // A lost link is named above, with the film.
            if link.phase == .connected, let advice = link.advice {
                Label(advice.text, systemImage: "lock.open").font(.footnote).foregroundStyle(Color(.warning)).padding(.bottom, 8)
            }
            if link.phase == .needsPairing {
                Button("Pair again") { model.pairAgain() }.buttonStyle(FilledButton()).padding(.bottom, 12)
            }
            Button { model.openSettings() } label: {
                PlayerLabel().padding(.horizontal, 14).frame(height: 44)
                    .background(Color(.surfaceRaised), in: Capsule()).contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .padding(.bottom, 8)
        }
        .padding(.horizontal, 24)
        .background(Color(.canvas).ignoresSafeArea())
        .presentationDragIndicator(.visible)
        .sheet(item: $show) { EpisodePicker(node: $0.id) }
    }

    private var header: some View {
        HStack {
            Button { dismiss() } label: { Image(systemName: "chevron.down").font(.headline).frame(width: 44, height: 44) }
                .accessibilityLabel("Close")
            Spacer()
            Text("Now Playing").font(.subheadline.weight(.semibold)).foregroundStyle(Color(.textMuted))
            Spacer()
            Button(action: model.openFeedback) { Image(systemName: "exclamationmark.bubble").font(.headline).frame(width: 44, height: 44) }
                .accessibilityLabel("Send Feedback")
        }
        .padding(.top, 16)
        .padding(.horizontal, -10)
    }

    private func controls(_ state: PlayerState, _ item: NowPlayingItem) -> some View {
        VStack(spacing: 20) {
            SeekArea(state: state) {
                VStack(spacing: 16) {
                    NowPlayingArtwork(value: item.artwork).frame(maxHeight: .infinity).padding(.vertical, 8)
                    VStack(spacing: 4) {
                        Text(item.title).font(.title3.bold()).foregroundStyle(Color(.text)).lineLimit(2).accessibilityIdentifier("title")
                        if let subtitle = item.subtitle { Text(subtitle).foregroundStyle(Color(.textMuted)).lineLimit(1) }
                        if let line = message(state) { Text(line.text).font(.footnote).foregroundStyle(Color(line.role)).padding(.top, 4) }
                    }
                    .multilineTextAlignment(.center)
                }
            }
            // Over the titles of an episode, as long as the TV shows the same button.
            if let button = link.skipIntro {
                Button { link.send(.skipIntro(button)) } label: { Label("Skip intro", systemImage: "forward.fill").frame(maxWidth: .infinity) }
                    .buttonStyle(FilledButton())
                    .accessibilityIdentifier("skip-intro")
            }
            Group {
                transport(state)
                if let tracks = link.tracks { TrackPicker(tracks: tracks) }
                if link.controlsVolume { volume(state) }
                footer(state)
            }
            .disabled(link.phase != .connected)
        }
        .padding(.bottom, 16)
    }

    private func message(_ state: PlayerState) -> (text: String, role: PaletteRole)? {
        switch link.phase {
        case .lost(let problem): return (problem.title + ". " + problem.detail, .warning)
        case .needsPairing: return link.advice.map { ($0.text, .warning) }
        case .connecting: return ("Reconnecting…", .textMuted)
        case .connected, .noPlayer: break
        }
        if state.status == .error { return (state.message ?? "This video did not play.", .danger) }
        if let notice = link.notice { return (notice, .danger) }
        if let problem = link.tracks?.problem { return (problem, .warning) }
        if state.status == .opening { return ("Opening…", .textMuted) }
        if link.isOwn, let missing = model.own.video.missing { return (missing, .textMuted) }
        return nil
    }

    private func transport(_ state: PlayerState) -> some View {
        HStack(spacing: 0) {
            button("backward.end.fill", "Previous", on: state.can.previous) { link.send(.previous) }
            button("gobackward.10", "Back 10 seconds", on: state.can.seek) { link.send(.skip(-10)) }
            Button { link.send(state.status == .playing ? .pause : .play) } label: {
                ZStack {
                    Circle().fill(Color(.accent))
                    if state.status == .opening {
                        ProgressView().tint(Color(.onAccent))
                    } else {
                        Image(systemName: state.status == .playing ? "pause.fill" : "play.fill").font(.title).foregroundStyle(Color(.onAccent))
                    }
                }
                .frame(width: 72, height: 72)
            }
            .disabled(state.status == .opening)
            .accessibilityLabel(state.status == .playing ? "Pause" : "Play")
            .accessibilityIdentifier("play-pause")
            button("goforward.30", "Forward 30 seconds", on: state.can.seek) { link.send(.skip(30)) }
            button("forward.end.fill", "Next", on: state.can.next) { link.send(.next) }
        }
        .buttonStyle(.plain)
    }

    private func button(_ icon: String, _ name: String, on: Bool, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon).font(.title2).foregroundStyle(Color(.text).opacity(on ? 1 : 0.3))
                .frame(maxWidth: .infinity, minHeight: 56).contentShape(Rectangle())
        }
        .disabled(!on)
        .accessibilityLabel(name)
    }

    private func volume(_ state: PlayerState) -> some View {
        HStack(spacing: 12) {
            Button { link.send(.mute(!state.muted)) } label: {
                Image(systemName: state.muted ? "speaker.slash.fill" : "speaker.fill").frame(width: 32, height: 44).contentShape(Rectangle())
            }
            .accessibilityLabel(state.muted ? "Unmute" : "Mute")
            Slider(value: Binding(get: { Double(link.volume) }, set: { link.setVolume(Int($0.rounded())) }), in: 0...100)
                .tint(Color(.textMuted))
                .opacity(state.muted ? 0.4 : 1)
                .accessibilityLabel("Volume")
            Image(systemName: "speaker.wave.3.fill").frame(width: 32).accessibilityHidden(true)
        }
        .buttonStyle(.plain)
        .foregroundStyle(Color(.textMuted))
    }

    private func footer(_ state: PlayerState) -> some View {
        HStack(spacing: 12) {
            if link.controlsFullscreen {
                wide(state.fullscreen ? "Exit full screen" : "Full screen",
                     state.fullscreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right") { link.send(.fullscreen(!state.fullscreen)) }
            }
            if let playing = link.show {
                wide("Episodes", "list.bullet") { show = Show(id: playing.node) }.accessibilityIdentifier("episodes")
            }
            wide("Stop", "stop.fill") {
                link.send(.stop)
                dismiss()
            }
        }
        .buttonStyle(.plain)
    }

    private func wide(_ title: String, _ icon: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(title, systemImage: icon).font(.subheadline.weight(.medium)).foregroundStyle(Color(.text))
                .frame(maxWidth: .infinity, minHeight: 44)
                .background(Color(.surfaceRaised), in: Capsule())
        }
    }
}
