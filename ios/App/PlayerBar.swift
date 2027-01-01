import RemoteKit
import SwiftUI

/// The bar above the tabs: what plays, and the button that leads to the choice of players.
struct PlayerBar: View {
    @Environment(AppModel.self) private var model
    /// Not in Settings, which has the choice itself.
    var namesPlayer = true

    private var playing: (NowPlayingItem, PlayerState)? {
        guard model.link.hasItem, let state = model.link.state, let item = state.item else { return nil }
        return (item, state)
    }

    /// Home can show the rows of the last start before there is a library.
    private var isEmptyPage: Bool { model.tabs.isEmpty && !(model.tab == .home && model.home.standing == .shown) }

    var body: some View {
        if namesPlayer || playing != nil { bar }
    }

    private var bar: some View {
        VStack(spacing: 0) {
            if let (item, state) = playing {
                nowPlaying(item, state)
                if namesPlayer { Divider().overlay(Color(.borderSubtle)) }
            }
            if namesPlayer { playerButton }
            // Not twice: without anything to show the page above has the same button.
            if namesPlayer, !isEmptyPage, let tv = model.closedTV {
                OpenTVButton(tv: tv).fontWeight(.semibold).foregroundStyle(Color(.link)).frame(maxWidth: .infinity, minHeight: 44)
            }
            // Not twice: without a library the page above says it, with the same button.
            if let advice = model.link.advice, !(isEmptyPage && model.obstacle?.title == advice.text) { note(advice) }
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
                        TimelineView(.periodic(from: .now, by: 1)) { context in
                            Text(subtitle(item, state, at: context.date)).font(.caption).monospacedDigit()
                                .foregroundStyle(Color(state.status == .error ? .danger : .textMuted))
                        }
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

    private func subtitle(_ item: NowPlayingItem, _ state: PlayerState, at now: Date) -> String {
        switch state.status {
        case .error: return state.message ?? "This video did not play."
        case .opening: return "Opening…"
        default:
            guard let duration = state.duration, duration > 0 else { return item.subtitle ?? "" }
            return "\(TimeText.clock(model.link.position(at: now))) of \(TimeText.clock(duration))"
        }
    }

    private func note(_ advice: Advice) -> some View {
        HStack(spacing: 8) {
            Image(systemName: model.link.phase == .connected ? "lock.open" : "exclamationmark.triangle").accessibilityHidden(true)
            Text(advice.text).frame(maxWidth: .infinity, alignment: .leading)
            if advice.canPair {
                Button("Pair again") { model.pairAgain() }.fontWeight(.semibold).foregroundStyle(Color(.link)).frame(minHeight: 44)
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
        Button { model.openSettings() } label: { PlayerLabel().padding(.horizontal, 12).frame(height: 44).contentShape(Rectangle()) }
            .buttonStyle(.plain)
            .accessibilityHint("Opens Settings, where another one can be chosen")
            .accessibilityIdentifier("player-button")
    }
}

/// The chosen player and how it is doing, on one line.
struct PlayerLabel: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: model.link.player.map { PlatformIcon.name($0.platform) } ?? "house")
            Text(model.playbackTV.map { "Play on " + $0.name } ?? model.link.player?.name ?? "Nothing chosen yet")
                .fontWeight(.semibold)
            // The films and the places of the lists are theirs.
            // Home says it at its top.
            if let user = model.listUser, !(model.tab == .home && model.settingsPages == 0) {
                Text(user).foregroundStyle(Color(.textMuted))
            } else if model.link.phase == .connected, !model.link.isOwn {
                Text("Connected").foregroundStyle(Color(.textMuted))
            }
            if let status = model.linkStatus { Text(status).foregroundStyle(Color(.textMuted)) }
            if model.link.isOwn, model.own.session.privateSession {
                Image(systemName: "eye.slash").foregroundStyle(Color(.textMuted)).accessibilityLabel("Private Session")
            }
            Spacer(minLength: 0)
            Text(model.link.player == nil ? "Choose" : "Change").foregroundStyle(Color(.link))
        }
        .font(.subheadline)
        .lineLimit(1)
        .foregroundStyle(Color(model.link.phase == .connected ? .link : .text))
        // One line like the tabs below it. Larger, it would lose the name.
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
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
