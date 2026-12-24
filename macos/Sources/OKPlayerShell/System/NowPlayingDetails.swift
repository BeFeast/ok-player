import AppKit

/// Who made the open item and what it belongs to: the lines under the title in
/// Control Center and the menu bar's Now Playing.
struct NowPlayingDetails: Equatable {
    /// The performer, the YouTube channel, or an episode's series and number.
    var artist: String?
    var album: String?

    init(artist: String? = nil, album: String? = nil) {
        self.artist = Self.text(artist)
        self.album = Self.text(album)
    }

    private static func text(_ value: String?) -> String? {
        guard let value = value?.trimmingCharacters(in: .whitespacesAndNewlines), !value.isEmpty else { return nil }
        return value
    }
}

/// The channel of the open YouTube video. The extractor reports it some time after
/// playback starts and no event announces it, so ask at most once a second and give
/// up after half a minute.
final class YouTubeChannelLookup {
    private static let attempts = 30
    private let clock: () -> TimeInterval
    private var source: MediaSource?
    private var channel: String?
    private var remaining = 0
    private var nextTry: TimeInterval = 0

    init(clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.clock = clock
    }

    func channel(for snapshot: SessionSnapshot, page: () -> MediaInfoSheet.VideoPage?) -> String? {
        guard let open = snapshot.source, open.isYouTubeVideoPage else {
            source = nil
            channel = nil
            return nil
        }
        if open != source {
            source = open
            channel = nil
            remaining = Self.attempts
            nextTry = 0
        }
        guard channel == nil, remaining > 0, snapshot.status == .playing || snapshot.status == .paused,
              clock() >= nextTry else { return channel }
        remaining -= 1
        nextTry = clock() + 1
        // The session may already be on the next video: take only this page's channel.
        if let page = page(), let id = page.pageUrl.split(separator: "=").last, open.location.contains(id) {
            channel = page.channel
        }
        return channel
    }
}

extension JellyfinLibrary {
    /// Series and episode number, or a film's year, for the stream this library opened.
    func nowPlayingDetails(for source: MediaSource?) -> NowPlayingDetails? {
        guard let title = playbackTitle(for: source) else { return nil }
        if title.series != nil { return NowPlayingDetails(artist: title.caption) }
        return NowPlayingDetails(artist: title.year.map { String($0) })
    }

    /// The playing song's performer and album. A playlist or folder is not an album.
    var musicNowPlayingDetails: NowPlayingDetails? {
        guard !privateSession, let track = musicTrack else { return nil }
        let album = musicAlbum
        return NowPlayingDetails(artist: track.musicArtist ?? album?.musicArtist,
                                 album: album?.kind == "MusicAlbum" ? album?.title : nil)
    }
}

extension PlayerApp {
    /// Hand Now Playing what the shell knows about the open item beyond its title.
    func updateNowPlayingDetails(_ snapshot: SessionSnapshot) {
        guard shouldRunSystemIntegration else { return }
        guard let client, snapshot.hasActiveMedia, !client.store.privateSession,
              client.store.playlist.guest != true else {
            system.setDetails(nil, for: snapshot.source)
            return
        }
        let channel = youTubeChannel.channel(for: snapshot) {
            let query = Query.mediaInformationWithPage(appBuild: "", platform: "")
            guard case .mediaInformationWithPage(_, _, let sheet)? = client.query(query) else { return nil }
            return sheet?.youtube
        }
        if let channel {
            system.setDetails(NowPlayingDetails(artist: channel), for: snapshot.source)
        } else if let details = jellyfinLibrary.nowPlayingDetails(for: snapshot.source) {
            system.setDetails(details, for: snapshot.source)
        } else {
            system.setDetails(music.audioMetadata.map { NowPlayingDetails(artist: $0.artist, album: $0.album) },
                              for: snapshot.source)
        }
    }
}
