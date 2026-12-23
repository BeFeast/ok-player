import AppKit
import COKPCore
import MediaPlayer
import UniformTypeIdentifiers

// What macOS shows in Control Center's Now Playing, derived from the session snapshot
// alone. Elapsed time and rate let the system move the position forward on its own,
// so the info is written when the state changes or the position jumps (a seek), not
// on every time update.

extension MediaSource {
    // A Swift string may contain an interior NUL. Never validate just its C prefix.
    var isYouTubeVideoPage: Bool {
        kind == .url && !location.utf8.contains(0) && location.withCString { okp_is_youtube_video_page($0) }
    }

    func playbackTitle(_ title: String) -> String {
        // The independent album transport has no source location.
        guard kind == .url, !location.isEmpty else { return title }
        guard title != location, !title.utf8.contains(0),
              title.withCString({ okp_is_public_video_title($0) }) else { return "OK Player" }
        return title
    }
}

/// Whether the media counts as video or audio for Now Playing and display sleep.
enum MediaKind: Equatable {
    case video, audio

    var nowPlayingType: MPNowPlayingInfoMediaType {
        switch self {
        case .video: return .video
        case .audio: return .audio
        }
    }

    /// A file whose type is audio. Embedded cover art reaches libmpv as a video
    /// frame, so the file type decides before the video geometry does.
    static func isAudioFile(_ location: String) -> Bool {
        let fileExtension = (location as NSString).pathExtension
        guard !fileExtension.isEmpty, let type = UTType(filenameExtension: fileExtension) else { return false }
        return type.conforms(to: .audio)
    }
}

extension SessionSnapshot {
    var mediaKind: MediaKind {
        if let source, MediaKind.isAudioFile(source.location), !source.isYouTubeVideoPage { return .audio }
        return video == nil ? .audio : .video
    }

    /// A file is open or opening. An ended or idle session has nothing to control.
    var hasActiveMedia: Bool {
        source != nil && (status == .opening || status == .playing || status == .paused)
    }
}

/// The current item's place in the playlist. Without a playlist the open file is
/// the only item.
struct QueuePosition: Equatable {
    var index: Int
    var count: Int

    static let single = QueuePosition(index: 0, count: 1)
}

/// Everything Now Playing shows, in the system's terms.
struct NowPlayingState: Equatable {
    var title: String
    /// `nil` when the media has no known length.
    var duration: Double?
    var elapsed: Double
    /// How fast the position moves now: the speed while playing, 0 while paused,
    /// opening or buffering.
    var rate: Double
    /// The speed playback runs at when it runs.
    var defaultRate: Double
    var mediaKind: MediaKind
    var playback: MPNowPlayingPlaybackState
    var queue: QueuePosition
    var chapterCount: Int
    var details: NowPlayingDetails?

    /// The state for a snapshot, or `nil` when no media is open.
    init?(snapshot: SessionSnapshot, queue: QueuePosition = .single) {
        guard snapshot.hasActiveMedia, let source = snapshot.source else { return nil }
        title = NowPlayingState.displayTitle(snapshot.title, source: source)
        let length = snapshot.duration.flatMap { value -> Double? in value.isFinite && value > 0 ? value : nil }
        duration = length
        var position = snapshot.timePos.flatMap { value -> Double? in value.isFinite ? max(0, value) : nil } ?? 0
        if let length { position = min(position, length) }
        elapsed = position
        let speed = snapshot.speed.flatMap { value -> Double? in value.isFinite && value > 0 ? value : nil } ?? 1
        defaultRate = speed
        switch snapshot.status {
        case .playing:
            playback = .playing
            rate = snapshot.buffering ? 0 : speed
        case .paused:
            playback = .paused
            rate = 0
        default:
            // Opening: the item is about to play, but its position does not move yet.
            playback = .playing
            rate = 0
        }
        mediaKind = snapshot.mediaKind
        self.queue = queue
        chapterCount = snapshot.chapters.count
    }

    /// The media title libmpv reports, else the file or link name.
    static func displayTitle(_ mediaTitle: String?, source: MediaSource) -> String {
        if let mediaTitle = mediaTitle?.trimmingCharacters(in: .whitespacesAndNewlines), !mediaTitle.isEmpty {
            return source.playbackTitle(mediaTitle)
        }
        if source.kind == .url {
            guard !source.isYouTubeVideoPage, !source.isJellyfinStream,
                  let name = URL(string: source.location)?.lastPathComponent, name != "/" else { return "OK Player" }
            return source.playbackTitle(name)
        }
        let name = (source.location as NSString).lastPathComponent
        if !name.isEmpty, name != "/" { return name }
        return source.location.isEmpty ? "OK Player" : source.location
    }

    /// The position the system shows `seconds` after this state was published.
    func extrapolatedElapsed(after seconds: Double) -> Double {
        let position = elapsed + rate * max(0, seconds)
        return duration.map { min(position, $0) } ?? position
    }

    /// The same state apart from the position.
    func sameApartFromPosition(_ other: NowPlayingState) -> Bool {
        var moved = other
        moved.elapsed = elapsed
        return moved == self
    }
}

enum NowPlayingInfo {
    /// The `nowPlayingInfo` dictionary for a state.
    static func dictionary(_ state: NowPlayingState, artwork: MPMediaItemArtwork?) -> [String: Any] {
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: state.title,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: state.elapsed,
            MPNowPlayingInfoPropertyPlaybackRate: state.rate,
            MPNowPlayingInfoPropertyDefaultPlaybackRate: state.defaultRate,
            MPNowPlayingInfoPropertyMediaType: state.mediaKind.nowPlayingType.rawValue,
            MPNowPlayingInfoPropertyPlaybackQueueIndex: state.queue.index,
            MPNowPlayingInfoPropertyPlaybackQueueCount: state.queue.count,
            MPNowPlayingInfoPropertyChapterCount: state.chapterCount,
        ]
        if let duration = state.duration { info[MPMediaItemPropertyPlaybackDuration] = duration }
        if let artist = state.details?.artist { info[MPMediaItemPropertyArtist] = artist }
        if let album = state.details?.album { info[MPMediaItemPropertyAlbumTitle] = album }
        if let artwork { info[MPMediaItemPropertyArtwork] = artwork }
        return info
    }
}

/// Where Now Playing info goes: the system's info center in the app, a recorder in
/// tests.
protocol NowPlayingCenter: AnyObject {
    /// Replace the info and the playback state together. `nil` info clears it.
    func publish(_ info: [String: Any]?, playbackState: MPNowPlayingPlaybackState)
}

/// `MPNowPlayingInfoCenter`. Setting `playbackState` is what makes the app the Now
/// Playing app on macOS.
final class SystemNowPlayingCenter: NowPlayingCenter {
    private let center = MPNowPlayingInfoCenter.default()

    func publish(_ info: [String: Any]?, playbackState: MPNowPlayingPlaybackState) {
        center.nowPlayingInfo = info
        center.playbackState = playbackState
    }

    /// What the system holds now, for the smoke.
    var current: (info: [String: Any]?, playbackState: MPNowPlayingPlaybackState) {
        (center.nowPlayingInfo, center.playbackState)
    }
}

/// Writes Now Playing when the state changes, and when the position moved further
/// than the system's own extrapolation by more than `seekTolerance` (a seek, or a
/// stall the session did not report).
final class NowPlayingPublisher {
    /// Linux sends MPRIS `Seeked` from the same distance.
    static let seekTolerance = 0.75

    private let center: NowPlayingCenter
    private(set) var artwork: MPMediaItemArtwork?
    private let clock: () -> TimeInterval
    private(set) var published: NowPlayingState?
    private var publishedAt: TimeInterval = 0
    /// Nothing is published, so there is nothing to clear.
    private var cleared = true

    init(center: NowPlayingCenter, artwork: MPMediaItemArtwork?,
         clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.center = center
        self.artwork = artwork
        self.clock = clock
    }

    func update(_ state: NowPlayingState?) {
        guard let state else {
            clear()
            return
        }
        let now = clock()
        if let published, published.sameApartFromPosition(state) {
            let expected = published.extrapolatedElapsed(after: now - publishedAt)
            guard abs(state.elapsed - expected) > NowPlayingPublisher.seekTolerance else { return }
        }
        center.publish(NowPlayingInfo.dictionary(state, artwork: artwork), playbackState: state.playback)
        published = state
        publishedAt = now
        cleared = false
    }

    /// Show other artwork. The published item goes out again at once, its position
    /// moved on by the time since it was published.
    func setArtwork(_ artwork: MPMediaItemArtwork?) {
        guard artwork !== self.artwork else { return }
        self.artwork = artwork
        guard var state = published else { return }
        let now = clock()
        state.elapsed = state.extrapolatedElapsed(after: now - publishedAt)
        center.publish(NowPlayingInfo.dictionary(state, artwork: artwork), playbackState: state.playback)
        published = state
        publishedAt = now
    }

    /// Remove the info; the app stops being the Now Playing app.
    func clear() {
        guard !cleared else { return }
        center.publish(nil, playbackState: .stopped)
        published = nil
        cleared = true
    }
}

/// Now Playing artwork from one immutable bitmap. MediaPlayer asks for the image on
/// its own queue and encodes it as JPEG, which has no alpha. Handing it the shared,
/// multi-representation app icon `NSImage` gave Control Center a garbled picture, so
/// every request draws the same opaque sRGB pixels into a fresh bitmap of the size
/// asked for.
enum NowPlayingArtwork {
    /// Behind the transparent corners of the icon: the pale tile of the OK Player mark
    /// (`canvas` in brand/palette.json, #F2F6FC).
    static let iconBackground = CGColor(srgbRed: 242 / 255, green: 246 / 255, blue: 252 / 255, alpha: 1)
    /// The bundle icon's tile spans 824 of its 1024 units (Apple's icon grid); the
    /// artwork scales it up so the tile fills the square instead of floating in a margin.
    static let iconBody: CGFloat = 824 / 1024

    static func make(_ image: CGImage) -> MPMediaItemArtwork {
        let bounds = CGSize(width: image.width, height: image.height)
        return MPMediaItemArtwork(boundsSize: bounds) { size in NowPlayingArtwork.image(image, for: size) }
    }

    /// What one artwork request returns: a fresh bitmap of the size asked for, or of the
    /// image's own size when the request names none.
    static func image(_ image: CGImage, for size: CGSize) -> NSImage {
        let bounds = CGSize(width: image.width, height: image.height)
        let target = size.width >= 1 && size.height >= 1 ? size : bounds
        guard let drawn = render(image, filling: target) else { return NSImage(cgImage: image, size: bounds) }
        return NSImage(cgImage: drawn, size: target)
    }

    /// The app icon as artwork, on an opaque square.
    static func appIcon(_ icon: NSImage?, side: Int = 600) -> MPMediaItemArtwork? {
        guard let icon, icon.isValid, let image = flatten(icon, side: side) else { return nil }
        return make(image)
    }

    /// `image` scaled to cover `size` (centre crop), opaque, 8-bit sRGB.
    static func render(_ image: CGImage, filling size: CGSize) -> CGImage? {
        let width = max(1, Int(size.width.rounded())), height = max(1, Int(size.height.rounded()))
        guard let context = bitmap(width: width, height: height) else { return nil }
        let scale = max(CGFloat(width) / CGFloat(image.width), CGFloat(height) / CGFloat(image.height))
        let drawn = CGSize(width: CGFloat(image.width) * scale, height: CGFloat(image.height) * scale)
        context.setFillColor(CGColor(srgbRed: 0, green: 0, blue: 0, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        context.interpolationQuality = .high
        context.draw(image, in: CGRect(x: (CGFloat(width) - drawn.width) / 2, y: (CGFloat(height) - drawn.height) / 2,
                                       width: drawn.width, height: drawn.height))
        return context.makeImage()
    }

    /// The icon drawn on its pale tile colour, so no transparent pixel reaches the JPEG.
    static func flatten(_ icon: NSImage, side: Int) -> CGImage? {
        guard side > 0, let context = bitmap(width: side, height: side) else { return nil }
        let rect = CGRect(x: 0, y: 0, width: side, height: side)
        context.setFillColor(iconBackground)
        context.fill(rect)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
        icon.draw(in: rect.insetBy(dx: -rect.width * (1 / iconBody - 1) / 2, dy: -rect.height * (1 / iconBody - 1) / 2),
                  from: .zero, operation: .sourceOver, fraction: 1)
        NSGraphicsContext.restoreGraphicsState()
        return context.makeImage()
    }

    private static func bitmap(width: Int, height: Int) -> CGContext? {
        guard let space = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        return CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0, space: space,
                         bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
    }
}
