import MediaPlayer
import RemoteKit
import UIKit

/// Now Playing and its buttons. AVKit could do both, but its buttons know nothing of a stream that was
/// given back while the phone was locked.
@MainActor
final class LockScreen {
    private let session: TVSession
    private let artwork: (String) async -> Data?
    var play: () -> Void = {}
    private var card: LockScreenCard?
    private var toldAt = Date()
    private var picture: (path: String, image: UIImage)?
    private var loading: String?

    init(session: TVSession, artwork: @escaping (String) async -> Data?) {
        self.session = session
        self.artwork = artwork
        let center = MPRemoteCommandCenter.shared()
        center.skipBackwardCommand.preferredIntervals = [10]
        center.skipForwardCommand.preferredIntervals = [30]
        on(center.playCommand) { [weak self] _, _ in self?.play(); return true }
        on(center.pauseCommand) { session, _ in session.pause(true) }
        on(center.togglePlayPauseCommand) { [weak self] session, _ in
            guard session.asleep else { return session.pause(nil) }
            self?.play()
            return true
        }
        on(center.skipBackwardCommand) { session, _ in session.skip(by: -10) }
        on(center.skipForwardCommand) { session, _ in session.skip(by: 30) }
        on(center.changePlaybackPositionCommand) { session, event in
            (event as? MPChangePlaybackPositionCommandEvent).map { session.move(to: $0.positionTime) } ?? false
        }
        enable(false)
    }

    private var commands: [MPRemoteCommand] {
        let center = MPRemoteCommandCenter.shared()
        return [center.playCommand, center.pauseCommand, center.togglePlayPauseCommand, center.skipBackwardCommand,
                center.skipForwardCommand, center.changePlaybackPositionCommand]
    }

    private func on(_ command: MPRemoteCommand, _ run: @escaping @MainActor (TVSession, MPRemoteCommandEvent) -> Bool) {
        command.addTarget { [weak session] event in
            MainActor.assumeIsolated {
                guard let session, session.presentation != nil else { return .noActionableNowPlayingItem }
                return run(session, event) ? .success : .commandFailed
            }
        }
    }

    private func enable(_ on: Bool) { commands.forEach { $0.isEnabled = on } }

    func show(_ now: TVStanding, _ item: TVItem?) {
        // A stream that was given back is still the video of this phone, paused at its place.
        let resting = session.asleep || now.status == .opening
        guard let item, now.status != .idle, now.status != .error else { return }
        let video = item.video
        let next = LockScreenCard(title: item.title, series: video?.series, season: video?.season, episode: video?.episode, year: video?.year,
                                  artwork: video.map { OwnCalls.artwork(of: $0.id) }, position: resting ? session.place : now.position,
                                  duration: now.duration ?? card?.duration, isPlaying: now.status == .playing, isPrivate: session.privateSession)
        if let path = next.artwork, picture?.path != path, loading != path { load(path) }
        guard next.says(moreThan: card, after: -toldAt.timeIntervalSinceNow) else { return }
        if card == nil { enable(true) }
        card = next
        publish()
    }

    func clear() {
        guard card != nil else { return }
        card = nil
        picture = nil
        loading = nil
        MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
        enable(false)
    }

    private func load(_ path: String) {
        loading = path
        Task {
            guard let data = await artwork(path), let image = UIImage(data: data), loading == path, card?.artwork == path else { return }
            picture = (path, image)
            publish()
        }
    }

    private func publish() {
        // The picture can come later than the rest, so the position is read again.
        let now = session.standing
        if now.status == .playing { card?.position = now.position }
        guard let card else { return }
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: card.title,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: card.position,
            MPNowPlayingInfoPropertyPlaybackRate: card.isPlaying ? 1.0 : 0.0,
            MPNowPlayingInfoPropertyDefaultPlaybackRate: 1.0,
            MPNowPlayingInfoPropertyMediaType: MPNowPlayingInfoMediaType.video.rawValue,
        ]
        info[MPMediaItemPropertyPlaybackDuration] = card.duration
        info[MPMediaItemPropertyArtist] = card.detail
        if let picture, picture.path == card.artwork {
            let image = picture.image
            info[MPMediaItemPropertyArtwork] = MPMediaItemArtwork(boundsSize: image.size) { _ in image }
        }
        MPNowPlayingInfoCenter.default().nowPlayingInfo = info
        toldAt = Date()
    }
}
