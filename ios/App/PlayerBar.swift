import RemoteKit
import SwiftUI

/// The bar above the tabs: what plays, and always the button that opens the list of players.
struct PlayerBar: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(spacing: 0) {
            if model.link.hasItem, let state = model.link.state, let item = state.item {
                nowPlaying(item, state)
                Divider().overlay(Color(.borderSubtle))
            }
            playerButton
            // Not twice: without a library the page above says it, with the same button.
            if let advice = model.link.advice, !(model.tabs.isEmpty && model.obstacle?.title == advice.text) { note(advice) }
        }
        .background(Color(.surfaceRaised), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay { RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Color(.borderSubtle)) }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }

    private func nowPlaying(_ item: NowPlayingItem, _ state: PlayerState) -> some View {
        HStack(spacing: 0) {
            Button { model.sheet = .nowPlaying } label: {
                HStack(spacing: 10) {
                    ArtworkView(value: item.artwork, ratio: 1, radius: 6).frame(width: 40, height: 40)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(item.title).font(.subheadline.weight(.semibold)).foregroundStyle(Color(.text))
                        Text(subtitle(item, state)).font(.caption).foregroundStyle(Color(state.status == .error ? .danger : .textMuted))
                    }
                    .lineLimit(1)
                    Spacer(minLength: 0)
                }
                .contentShape(Rectangle())
            }
            .accessibilityLabel("Now playing: \(item.title)")
            .accessibilityHint("Opens the controls")
            .accessibilityIdentifier("mini-bar")
            if state.status == .opening {
                ProgressView().frame(width: 48, height: 48)
            } else {
                Button { model.link.send(state.status == .playing ? .pause : .play) } label: {
                    Image(systemName: state.status == .playing ? "pause.fill" : "play.fill")
                        .font(.title3).foregroundStyle(Color(.text)).frame(width: 48, height: 48).contentShape(Rectangle())
                }
                .accessibilityLabel(state.status == .playing ? "Pause" : "Play")
                .disabled(model.link.phase != .connected)
            }
        }
        .buttonStyle(.plain)
        .padding(.leading, 8)
        .padding(.vertical, 4)
        .overlay(alignment: .bottom) { ProgressLine() }
    }

    private func subtitle(_ item: NowPlayingItem, _ state: PlayerState) -> String {
        switch state.status {
        case .error: return state.message ?? "This video did not play."
        case .opening: return "Opening…"
        default: return item.subtitle ?? ""
        }
    }

    private func note(_ advice: Advice) -> some View {
        HStack(spacing: 8) {
            Image(systemName: model.link.phase == .connected ? "lock.open" : "exclamationmark.triangle").accessibilityHidden(true)
            Text(advice.text).frame(maxWidth: .infinity, alignment: .leading)
            if advice.canPair {
                Button("Pair again") { model.sheet = .pairAgain }.fontWeight(.semibold).foregroundStyle(Color(.link)).frame(minHeight: 44)
                    .accessibilityIdentifier("pair-again")
            }
        }
        .font(.footnote)
        .foregroundStyle(Color(.warning))
        .padding(.horizontal, 12)
        .padding(.bottom, advice.canPair ? 0 : 10)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("not-protected")
    }

    private var playerButton: some View {
        Button { model.sheet = .players } label: { PlayerLabel().padding(.horizontal, 12).frame(height: 44).contentShape(Rectangle()) }
            .buttonStyle(.plain)
            .accessibilityHint("Shows the list of players")
            .accessibilityIdentifier("player-button")
    }
}

/// The chosen player and how it is doing, on one line.
struct PlayerLabel: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: PlatformIcon.name(model.link.player?.platform ?? ""))
            Text(model.link.player?.name ?? "Choose a player").fontWeight(.semibold)
            if let status { Text(status).foregroundStyle(Color(.textMuted)) }
            if model.link.isOwn, model.own.session.privateSession {
                Image(systemName: "eye.slash").foregroundStyle(Color(.textMuted)).accessibilityLabel("Private Session")
            }
            Spacer(minLength: 0)
            Image(systemName: "chevron.up").font(.caption.weight(.semibold)).foregroundStyle(Color(.textMuted))
        }
        .font(.subheadline)
        .lineLimit(1)
        .foregroundStyle(Color(model.link.phase == .connected ? .link : .text))
    }

    private var status: String? {
        switch model.link.phase {
        case .noPlayer, .connected: return nil
        case .connecting: return "Connecting…"
        case .needsPairing: return "Pair again"
        case .lost: return "Not connected"
        }
    }
}

private struct ProgressLine: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            if let duration = model.link.state?.duration, duration > 0 {
                GeometryReader { space in
                    Rectangle().fill(Color(.accent)).frame(width: space.size.width * model.link.position(at: context.date) / duration)
                }
            }
        }
        .frame(height: 2)
        .accessibilityHidden(true)
    }
}
