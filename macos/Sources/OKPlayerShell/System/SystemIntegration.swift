import AppKit
import MediaPlayer

/// The shell's macOS integration: Now Playing, remote commands (media keys, Control
/// Center, AirPods), the display-sleep assertion, recent documents and the Dock menu.
/// Everything is derived from the session snapshot it is handed after each drained
/// batch; it keeps no playback state of its own.
final class SystemIntegration: NSObject {
    private let remote: RemoteCommandController
    private let remoteSource: RemoteCommandSource
    private let nowPlaying: NowPlayingPublisher
    private let nowPlayingCenter: NowPlayingCenter
    private let displaySleep: DisplaySleepGuard
    private let recents: RecentDocuments
    private let recentList: RecentDocumentList
    private let session: (Command) -> DispatchResult
    private let open: (String) -> Void
    private var openRecentMenu: OpenRecentMenu?
    private var guestQueue = false
    private(set) var snapshot = SessionSnapshot()
    private(set) var isStarted = false
    /// The display-sleep assertion the smoke saw while playing.
    private var smokeAssertion: UInt32?
    /// Artwork while the open item has none of its own: the app icon.
    private let fallbackArtwork: MPMediaItemArtwork?
    /// The open item's cover, local poster frame or cached YouTube thumbnail.
    var artworkLoader: (@MainActor (NowPlayingArtworkRequest) async -> CGImage?)?
    /// Let the queue reuse the image already decoded for Now Playing.
    var onArtwork: ((MediaSource?, CGImage?) -> Void)?
    private var artworkRequest: NowPlayingArtworkRequest?
    private var artworkGeneration: UInt64 = 0
    private var artworkTask: Task<Void, Never>?
    /// A picture the Jellyfin library already holds for what plays. The loader above
    /// never sees a library stream, and its address never leaves the app.
    private var libraryArtwork: CGImage?
    private var streamArtwork: (source: MediaSource, image: CGImage)?
    private var albumArtwork: (poster: NSImage, image: CGImage)?
    private var details: (source: MediaSource, value: NowPlayingDetails)?

    var library: JellyfinLibrary? {
        get { remote.library }
        set { remote.library = newValue }
    }
    var isRemoteCommandsActive: Bool { isStarted }
    var publishedNowPlaying: NowPlayingState? { nowPlaying.published }
    var displaySleepAssertionID: UInt32? { displaySleep.assertion }

    /// While on, loaded files are not added to the recent documents. The app follows
    /// the session's `history.private_session` event (`SessionStore.privateSession`).
    var privateSession: Bool {
        get { recents.privateSession }
        set {
            recents.privateSession = newValue
            openRecentMenu?.privateSession = newValue
        }
    }

    /// Next and previous item for the remote commands and the Dock menu, and the queue
    /// position Now Playing shows. The app sets a `SessionPlaylist`; without one the
    /// open file is the only item and Next and Previous are offered nowhere.
    var playlist: PlaylistNavigation? {
        didSet {
            remote.playlist = playlist
            remote.refresh()
        }
    }

    init(session: @escaping (Command) -> DispatchResult,
         open: @escaping (String) -> Void,
         nowPlayingCenter: NowPlayingCenter = SystemNowPlayingCenter(),
         remoteSource: RemoteCommandSource = SystemRemoteCommandSource(),
         power: PowerAssertions = SystemPowerAssertions(),
         recentList: RecentDocumentList = SystemRecentDocumentList(),
         artwork: MPMediaItemArtwork? = SystemIntegration.appIconArtwork(),
         clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.session = session
        self.open = open
        self.nowPlayingCenter = nowPlayingCenter
        self.recentList = recentList
        self.remoteSource = remoteSource
        fallbackArtwork = artwork
        nowPlaying = NowPlayingPublisher(center: nowPlayingCenter, artwork: artwork, clock: clock)
        remote = RemoteCommandController(source: remoteSource, session: session)
        displaySleep = DisplaySleepGuard(power: power)
        recents = RecentDocuments(list: recentList)
        super.init()
    }

    /// The app icon as Now Playing artwork, drawn once into an opaque bitmap.
    static func appIconArtwork() -> MPMediaItemArtwork? {
        NowPlayingArtwork.appIcon(BrandIcon.application ?? NSImage(named: NSImage.applicationIconName))
    }

    /// Start receiving remote commands.
    func start() {
        isStarted = true
        remote.start()
    }

    /// Follow the session's state after a drained batch.
    func update(_ snapshot: SessionSnapshot, guestQueue: Bool = false) {
        self.snapshot = snapshot
        self.guestQueue = guestQueue
        displaySleep.update(snapshot)
        if !guestQueue { recents.update(snapshot) }
        refreshTransport()
    }

    /// Publish the active decoder only. Album streams never enter recent documents.
    func refreshTransport() {
        if let album = remote.activeAlbum, let track = album.musicTrack {
            updateArtwork(SessionSnapshot())
            showLibraryArtwork(albumCover(album))
            let queue = album.musicQueue
            let index = queue.firstIndex(where: { $0 === track }) ?? 0
            let music = SessionSnapshot(status: album.musicPaused ? .paused : .playing,
                                        source: MediaSource(kind: .url, location: ""),
                                        timePos: album.musicPosition, duration: track.duration,
                                        title: privateSession ? "OK Player" : track.title)
            var state = NowPlayingState(snapshot: music, queue: QueuePosition(index: index, count: queue.count))
            if !privateSession { state?.details = album.musicNowPlayingDetails }
            nowPlaying.update(state)
        } else {
            // A guest queue can outlive the toggle. Keep controls available
            // without publishing a private file name or looking up its cover.
            let hidden = guestQueue || privateSession
            updateArtwork(guestQueue ? SessionSnapshot() : snapshot)
            let stream = !hidden && snapshot.hasActiveMedia && streamArtwork?.source == snapshot.source
            showLibraryArtwork(stream ? streamArtwork?.image : nil)
            var state = NowPlayingState(snapshot: snapshot, queue: playlist?.position ?? .single)
            if hidden { state?.title = "OK Player" }
            else if details?.source == snapshot.source { state?.details = details?.value }
            nowPlaying.update(state)
        }
        remote.mediaOpen = snapshot.source != nil
        remote.refresh()
    }

    /// Performer, channel or series of the open item, once the shell knows them.
    func setDetails(_ value: NowPlayingDetails?, for source: MediaSource?) {
        guard details?.source != source || details?.value != value else { return }
        guard let source, let value else {
            guard details != nil else { return }
            details = nil
            refreshTransport()
            return
        }
        details = (source, value)
        refreshTransport()
    }

    /// The library's picture for the stream it opened; `nil` withdraws it.
    func setStreamArtwork(_ image: CGImage?, for source: MediaSource) {
        if let image {
            streamArtwork = (source, image)
        } else {
            guard streamArtwork?.source == source else { return }
            streamArtwork = nil
        }
        refreshTransport()
    }

    private func albumCover(_ library: JellyfinLibrary) -> CGImage? {
        guard !privateSession, let album = library.musicAlbum else { return nil }
        guard let poster = library.posters[album.id] else {
            // The library asks once and calls back through the transport change.
            library.albumAppeared(album)
            return nil
        }
        if let albumArtwork, albumArtwork.poster === poster { return albumArtwork.image }
        guard let image = poster.cgImage(forProposedRect: nil, context: nil, hints: nil) else { return nil }
        albumArtwork = (poster, image)
        return image
    }

    private func showLibraryArtwork(_ image: CGImage?) {
        guard image !== libraryArtwork else { return }
        libraryArtwork = image
        nowPlaying.setArtwork(image.map(NowPlayingArtwork.make) ?? fallbackArtwork)
    }

    /// Off only for the hosted negative control: repeat and shuffle from the system
    /// reach nothing.
    var acceptsRemotePlaylistModes: Bool {
        get { remote.acceptsPlaylistModes }
        set { remote.acceptsPlaylistModes = newValue }
    }

    /// Ask for the open item's own artwork once per item; until it arrives, and when it
    /// has none, Now Playing shows the app icon. Only local frame sampling needs a duration.
    private func updateArtwork(_ snapshot: SessionSnapshot) {
        let request = NowPlayingArtworkRequest(snapshot: snapshot, privateSession: privateSession)
        let sameItem = request?.item == artworkRequest?.item
        guard !sameItem || request?.lookup != artworkRequest?.lookup else { return }
        artworkTask?.cancel()
        artworkTask = nil
        artworkRequest = request
        artworkGeneration &+= 1
        if !sameItem {
            nowPlaying.setArtwork(fallbackArtwork)
            onArtwork?(nil, nil)
        }
        guard let request, request.lookup.ready, let loader = artworkLoader else { return }
        let generation = artworkGeneration
        artworkTask = Task { @MainActor [weak self] in
            guard !Task.isCancelled else { return }
            let image = await loader(request)
            guard !Task.isCancelled, let self, self.artworkGeneration == generation else { return }
            self.artworkTask = nil
            guard !request.privateSession, !self.privateSession, !self.guestQueue else { return }
            if let image { self.nowPlaying.setArtwork(NowPlayingArtwork.make(image)) }
            self.onArtwork?(request.source, image)
        }
    }

    /// Stop remote commands, let the display sleep and clear Now Playing.
    func shutdown() {
        artworkTask?.cancel()
        artworkTask = nil
        artworkRequest = nil
        libraryArtwork = nil
        streamArtwork = nil
        albumArtwork = nil
        details = nil
        onArtwork?(nil, nil)
        isStarted = false
        remote.stop()
        displaySleep.release()
        nowPlaying.clear()
    }

    /// Deliver one system remote command through the registered `MPRemoteCommandCenter` handler.
    func deliverRemoteCommand(_ command: MPRemoteCommand) -> MPRemoteCommandHandlerStatus? {
        (remoteSource as? SystemRemoteCommandSource)?.deliver(command)
    }

    /// Deliver a typed remote command (such as position seek or playback rate) through the live controller.
    func deliverRemote(_ command: RemoteCommand) -> MPRemoteCommandHandlerStatus {
        guard isStarted else { return .commandFailed }
        return remote.handle(command)
    }

    /// Current live `MPNowPlayingInfoCenter` dictionary and playback state.
    func currentNowPlayingCenter() -> (info: [String: Any]?, playbackState: MPNowPlayingPlaybackState)? {
        (nowPlayingCenter as? SystemNowPlayingCenter)?.current
    }

    /// Clear macOS recent documents (File > Open Recent and Dock recents).
    private(set) var recentDocumentClears = 0

    var recentDocumentURLs: [URL] { recentList.urls }

    func clearRecentDocuments() {
        recentList.clear()
        recentDocumentClears += 1
    }

    // MARK: Menus

    func makeDockMenu() -> NSMenu {
        let menu = NSMenu()
        menu.autoenablesItems = false
        let album = remote.activeAlbum
        let entries = DockMenuModel.entries(snapshot,
            canNext: album?.canStepMusic(.next) ?? playlist?.canStep(.next) ?? false,
            canPrevious: album?.canStepMusic(.previous) ?? playlist?.canStep(.previous) ?? false,
            albumPaused: album?.musicPaused,
            waits: !privateSession && (playlist as? SessionPlaylist)?.state.currentIndex != nil)
        for entry in entries {
            let item = NSMenuItem(title: entry.title, action: #selector(dockMenuItemChosen(_:)), keyEquivalent: "")
            item.target = self
            item.isEnabled = entry.enabled
            item.representedObject = entry.action
            switch entry.action {
            case .togglePause:
                let icon = entry.title == "Pause" ? "pause.fill" : "play.fill"
                item.image = NSImage(systemSymbolName: icon, accessibilityDescription: nil)
            case .step(let step):
                item.image = CommandSymbols.image(for: step == .next ? "next-item" : "previous-item")
            }
            menu.addItem(item)
        }
        return menu
    }

    /// File > Open Recent.
    func makeOpenRecentItem() -> NSMenuItem {
        let menu = OpenRecentMenu(list: recentList) { [weak self] url in self?.open(url.path) }
        menu.privateSession = privateSession
        openRecentMenu = menu
        return menu.item
    }

    @objc func dockMenuItemChosen(_ sender: NSMenuItem) {
        guard let action = sender.representedObject as? DockMenuEntry.Action else { return }
        run(action)
    }

    @discardableResult
    func run(_ action: DockMenuEntry.Action) -> DispatchResult? {
        if let album = remote.activeAlbum {
            switch action {
            case .togglePause: return album.runMusicTransport(.session(.togglePause))
            case .step(let step): return album.runMusicTransport(.playlist(step))
            }
        }
        switch action {
        case .togglePause: return session(.togglePause)
        case .step(let step): return playlist?.step(step)
        }
    }

    // MARK: Smoke

    /// Smoke: runs the handler the system's remote-command center holds for `command`,
    /// so the binding, the controller and the session are all on the path.
    private func smokeSend(_ command: MPRemoteCommand, _ name: String) -> String? {
        guard let source = remoteSource as? SystemRemoteCommandSource else { return "Remote commands are not the system's" }
        guard let status = source.deliver(command) else { return "No handler is registered for the remote \(name) command" }
        guard status == .success else { return "The remote \(name) command returned status \(status.rawValue)" }
        return nil
    }

    /// Smoke: the system's remote-command center offers what the shell handles.
    private func smokeCheckOffered() -> String? {
        let offer = RemoteCommandOffer.read()
        let expected = RemoteCommandOffer.installed(next: playlist?.canStep(.next) ?? false,
                                                    previous: playlist?.canStep(.previous) ?? false,
                                                    modes: playlist != nil && snapshot.source != nil)
        guard offer == expected else { return "The remote-command center offers \(offer), not \(expected)" }
        return nil
    }

    /// Smoke, while the fixture plays: the system's Now Playing names it as playing
    /// video, IOKit lists the display-sleep assertion, the remote-command center offers
    /// the shell's commands, and then the pause goes out through the handler registered
    /// for the system's pause command. Returns what failed.
    func smokeCheckPlayingThenPause() -> String? {
        guard let center = nowPlayingCenter as? SystemNowPlayingCenter, let expected = nowPlaying.published else {
            return "Now Playing was not published while playing"
        }
        let (info, state) = center.current
        guard state == .playing else { return "Now Playing reports state \(state.rawValue) while playing" }
        guard let title = info?[MPMediaItemPropertyTitle] as? String, !title.isEmpty, title == expected.title else {
            return "Now Playing shows title \(String(describing: info?[MPMediaItemPropertyTitle])), not \(expected.title)"
        }
        guard (info?[MPNowPlayingInfoPropertyMediaType] as? NSNumber)?.uintValue == MPNowPlayingInfoMediaType.video.rawValue else {
            return "Now Playing does not report video"
        }
        guard let assertion = displaySleep.assertion,
              SystemPowerAssertions.type(of: assertion) == SystemPowerAssertions.displaySleepType else {
            return "No display-sleep assertion while video plays"
        }
        smokeAssertion = assertion
        if let problem = smokeCheckOffered() { return problem }
        if let problem = smokeSend(MPRemoteCommandCenter.shared().pauseCommand, "pause") { return problem }
        print("OKP_SMOKE system=playing now_playing_state=playing now_playing_type=video "
              + "display_sleep_assertion=held remote_commands=offered remote_pause=success")
        fflush(stdout)
        return nil
    }

    /// Smoke, after two paused seconds: Now Playing shows the pause with a stopped
    /// position, the assertion is gone from IOKit, and playback resumes through the
    /// handler registered for the system's play command. Returns what failed.
    func smokeCheckPausedThenResume() -> String? {
        guard let center = nowPlayingCenter as? SystemNowPlayingCenter else { return "Now Playing is not the system's" }
        let (info, state) = center.current
        let rate = (info?[MPNowPlayingInfoPropertyPlaybackRate] as? NSNumber)?.doubleValue
        guard state == .paused, rate == 0 else {
            return "Now Playing reports state \(state.rawValue) at rate \(String(describing: rate)) while paused"
        }
        guard displaySleep.assertion == nil else { return "The display-sleep assertion is held while paused" }
        if let smokeAssertion, SystemPowerAssertions.type(of: smokeAssertion) != nil {
            return "IOKit still lists the display-sleep assertion while paused"
        }
        if let problem = smokeSend(MPRemoteCommandCenter.shared().playCommand, "play") { return problem }
        print("OKP_SMOKE system=paused now_playing_state=paused display_sleep_assertion=released remote_play=success")
        fflush(stdout)
        return nil
    }

    /// Smoke, after `shutdown`: the remote-command center offers nothing and holds no
    /// handler of the shell's. Returns what failed.
    func smokeCheckWithdrawn() -> String? {
        let offer = RemoteCommandOffer.read()
        guard offer.enabled.isEmpty else { return "The remote-command center still offers \(offer.enabled) after shutdown" }
        if let source = remoteSource as? SystemRemoteCommandSource,
           source.deliver(MPRemoteCommandCenter.shared().playCommand) != nil {
            return "The remote play command still has a handler after shutdown"
        }
        print("OKP_SMOKE system=closed remote_commands=withdrawn")
        fflush(stdout)
        return nil
    }
}

/// What the open item's own Now Playing artwork is looked up from.
struct NowPlayingArtworkRequest {
    let source: MediaSource
    let mediaKind: MediaKind
    let duration: Double?
    let privateSession: Bool

    init?(snapshot: SessionSnapshot, privateSession: Bool) {
        guard snapshot.hasActiveMedia, let source = snapshot.source else { return nil }
        if source.kind == .url {
            // A pending open can still carry the previous video's geometry.
            guard !privateSession, snapshot.presentsVideoFrame, source.isYouTubeVideoPage else { return nil }
        }
        self.source = source
        mediaKind = snapshot.mediaKind
        duration = snapshot.duration.flatMap { $0.isFinite && $0 > 0 ? $0 : nil }
        self.privateSession = privateSession
    }

    struct Item: Equatable {
        var source: MediaSource
        var privateSession: Bool
    }

    /// How the artwork is looked up. A video reads as audio until its first frame
    /// geometry arrives, so a change of kind asks again.
    struct Lookup: Equatable {
        var mediaKind: MediaKind
        var ready: Bool
    }

    var item: Item { Item(source: source, privateSession: privateSession) }
    var lookup: Lookup {
        Lookup(mediaKind: mediaKind, ready: source.kind == .url || mediaKind == .audio || duration != nil)
    }

    func load(posters: HistoryPosters, music: MusicArtworkLoader?) async -> CGImage? {
        if source.kind == .url {
            return await posters.displayedURLImage(source.location, privateSession: privateSession)
        }
        switch mediaKind {
        case .audio:
            return await music?.load(source, privateSession: privateSession)
        case .video:
            guard let duration else { return nil }
            return await posters.image(path: source.location, duration: duration, privateSession: privateSession)
        }
    }
}
