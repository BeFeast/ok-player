import AppKit
import Combine
import Observation
import SwiftUI

enum PlayerSection: String, CaseIterable {
    case home = "Home", history = "History", library = "Library"
}

/// Window presentation only. A trip through the browser never owns a player,
/// opens a file or changes the playback clock.
final class PlayerNavigation {
    private(set) var section: PlayerSection? = .home
    private(set) var origin: PlayerSection = .home
    private(set) var externalLaunch = false
    private(set) var openCount: UInt64 = 0
    private(set) var hasPlayback = false
    var inCorner: Bool { hasPlayback && section != nil }
    var finderLaunchPending = false

    func browse(_ destination: PlayerSection) { section = destination }

    /// A file opened from Finder takes the window, and with it the app, along when it
    /// ends. The window stays while Settings holds an edit the viewer has not saved.
    func closesWindowAtEnd(unsavedEdit: Bool) -> Bool { externalLaunch && !inCorner && !unsavedEdit }

    func opening() {
        openCount &+= 1
        if let section { origin = section }
        else if hasPlayback { origin = .home }
        externalLaunch = finderLaunchPending
        finderLaunchPending = false
        section = nil
        hasPlayback = true
    }

    func expand() { if hasPlayback { section = nil } }

    func ended(privateSession: Bool = false) {
        hasPlayback = false
        if privateSession { clear() }
        section = origin
        externalLaunch = false
    }

    func clear() {
        openCount &+= 1
        origin = .home
        section = .home
        finderLaunchPending = false
        externalLaunch = false
    }
}

@Observable
final class BrowserChrome {
    @ObservationIgnored weak var welcome: ContinueWatchingModel?
    var nowPlaying = false
    var videoTitle = "Video"
    var videoTime: Double = 0
    var videoArt: NSImage?
    var level: Double = 100
    var muted = false
    @ObservationIgnored private var source: MediaSource?
    @ObservationIgnored var back: () -> Void = {}
    @ObservationIgnored var resumeAlbum: () -> Void = {}
    @ObservationIgnored var toggleMute: () -> Void = {}

    func updatePlayback(_ snapshot: SessionSnapshot, title: String?) {
        if source != snapshot.source {
            source = snapshot.source
            videoArt = nil
        }
        videoTitle = title.flatMap { $0 == "OK Player" ? nil : $0 } ?? "Video"
        let seconds = snapshot.timePos ?? 0
        let elapsed = seconds.isFinite ? max(0, seconds.rounded(.down)) : 0
        if videoTime != elapsed { videoTime = elapsed }
        if let value = snapshot.volume, value.isFinite, level != value { level = min(130, max(0, value)) }
        if muted != snapshot.mute { muted = snapshot.mute }
    }

    func updateArtwork(_ image: CGImage?, for item: MediaSource?) {
        // A privacy transition clears all artwork without changing the source.
        guard let item else { videoArt = nil; return }
        guard source == item else { return }
        videoArt = image.map { NSImage(cgImage: $0, size: .zero) }
    }

    var shortcutLibrary: JellyfinLibrary? {
        guard let library, !isPrivate, !library.privateSession, !library.applyingVisibility else { return nil }
        return library
    }

    func shortcutRoots(_ shortcut: BrowserShortcut) -> [JellyfinNode] {
        guard let library = shortcutLibrary, library.user != nil else { return [] }
        return library.libraries.filter { $0.folder && $0.collection?.lowercased() == shortcut.rawValue }
    }

    func openLibrary(_ root: JellyfinNode) {
        // A menu can stay open across a profile change, even when the new
        // account has a folder with the same name and server ID.
        guard let library = shortcutLibrary, library.user != nil, root.folder,
              library.libraries.contains(where: { $0 === root }) else { return }
        library.navigator.query = ""
        navigate(to: .jellyfin)
        library.openLibrary(root)
    }

    func openLibraries() {
        guard let library = shortcutLibrary else { return }
        navigate(to: .jellyfin)
        guard library.user != nil else { return }
        library.navigator.query = ""
        if library.directory != nil || library.selection != nil || library.shelf != .home
            || !library.searchTerm.isEmpty || !library.query.isEmpty {
            library.show(.home)
        }
    }

    var selected: PlayerSection? = .home
    var isPrivate = false
    var pinned = false
    var fullscreen = false
    /// Home draws its artwork behind the top row until it scrolls away.
    var heroShown = false
    var heroScrolled = false
    var playing = false
    var paused = false
    var librarySource: BrowserDestination = .jellyfin
    var local: Bool {
        get { librarySource == .local }
        set { librarySource = newValue ? .local : .jellyfin }
    }
    let saved = SavedPlaylistsModel()
    var youTube: YouTubePageModel?
    @ObservationIgnored var saveQueue: () -> Void = {}
    let findRequests = PassthroughSubject<BrowserFindRequest, Never>()
    @ObservationIgnored weak var historyField: NSTextField?
    var searching = false
    var searchText = ""
    var searchView: AnyView?
    @ObservationIgnored weak var searchField: NSTextField?
    @ObservationIgnored var searchReturn: (() -> Void)?
    var queueShown = false
    var playlist = PlaylistState()
    var library: JellyfinLibrary?
    @ObservationIgnored var removeQueued: (Int, PlaylistEntry) -> Void = { _, _ in }
    @ObservationIgnored var playQueued: () -> Void = {}
    @ObservationIgnored var playWaiting: () -> Void = {}
    @ObservationIgnored var fullQueue: () -> Void = {}
    func dismissSearch() {
        searchReturn = nil
        searchField = nil
        searchView = nil
        searching = false
        searchText = ""
        queueShown = false
    }
    @ObservationIgnored var openFile: () -> Void = {}
    @ObservationIgnored var openPlaylist: () -> Void = {}
    @ObservationIgnored var openURL: () -> Void = {}
    @ObservationIgnored var settings: () -> Void = {}
    @ObservationIgnored var togglePin: () -> Void = {}
    @ObservationIgnored var select: (PlayerSection) -> Void = { _ in }
    @ObservationIgnored var find: () -> Void = {}
    @ObservationIgnored var queue: () -> Void = {}
    @ObservationIgnored var privacy: () -> Void = {}
    @ObservationIgnored var close: () -> Void = {}
}

/// Only advertised collection types get shortcuts. A folder called "Music"
/// can contain anything, and multiple music libraries need distinct routes.
enum BrowserShortcut: String, CaseIterable {
    case movies, music, photos

    var symbol: String {
        switch self {
        case .movies: "film"
        case .music: "music.note"
        case .photos: "photo.on.rectangle"
        }
    }
}

/// Library sources share the same window. Only one takes input at a time.
enum BrowserDestination: String {
    case home = "Home", history = "History", playlists = "Playlists", jellyfin = "Jellyfin", local = "On My Mac"
    case youtube = "YouTube"

    var symbol: String {
        switch self {
        case .home: "house"
        case .history: "clock.arrow.circlepath"
        case .playlists: "music.note.list"
        case .jellyfin: "play.rectangle.on.rectangle"
        case .local: "desktopcomputer"
        case .youtube: "play.rectangle"
        }
    }
}

extension BrowserChrome {
    var destination: BrowserDestination? {
        switch selected {
        case .home: .home
        case .history: .history
        case .library: librarySource
        case nil: nil
        }
    }

    /// A private session signs out of the server, and its page offers a sign-in.
    static let librarySources: [BrowserDestination] = [.jellyfin, .local, .playlists]

    /// Library opens the source used last. A server collection such as Movies
    /// has its own tab, so the server always opens on its overview.
    func openLibrarySection() {
        if [.jellyfin, .youtube].contains(librarySource) && shortcutLibrary != nil { openLibraries() }
        else { navigate(to: librarySource == .youtube ? .jellyfin : librarySource) }
    }

    func navigate(to destination: BrowserDestination) {
        switch destination {
        case .home: select(.home)
        case .history: select(.history)
        case .jellyfin, .local, .playlists, .youtube:
            librarySource = destination
            select(.library)
        }
    }
}

final class BrowserSourceButton: NSPopUpButton {
    private let chrome: BrowserChrome
    private let currentPlaylist = NSMenuItem(title: "Show Current Playlist", action: nil, keyEquivalent: "")

    init(chrome: BrowserChrome) {
        self.chrome = chrome
        super.init(frame: .zero, pullsDown: true)
        isBordered = false
        font = .systemFont(ofSize: 13, weight: .semibold)
        setAccessibilityLabel("Switch source")
        toolTip = "Switch source"
        addItem(withTitle: "Browse")
        addDestination(.home)
        addDestination(.youtube)
        addDestination(.history)
        addDestination(.playlists)
        menu?.addItem(.separator())
        addDestination(.jellyfin)
        addDestination(.local)
        menu?.addItem(.separator())
        menu?.autoenablesItems = false
        currentPlaylist.target = self
        currentPlaylist.action = #selector(showPlaylist)
        menu?.addItem(currentPlaylist)
        menu?.addItem(withTitle: "Open Playlist…", action: #selector(openPlaylist), keyEquivalent: "").target = self
        let open = NSMenuItem(title: "Open…", action: #selector(openFile), keyEquivalent: "")
        open.target = self
        open.image = NSImage(systemSymbolName: "folder", accessibilityDescription: nil)
        menu?.addItem(open)
    }

    required init?(coder: NSCoder) { fatalError("Use init(chrome:)") }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    private func addDestination(_ destination: BrowserDestination) {
        let item = NSMenuItem(title: destination.rawValue, action: #selector(choose(_:)), keyEquivalent: "")
        item.target = self
        item.representedObject = destination
        item.image = NSImage(systemSymbolName: destination.symbol, accessibilityDescription: nil)
        menu?.addItem(item)
    }

    func update(selection: BrowserDestination?, collections: [JellyfinNode] = [], hasPlaylist: Bool, nowPlaying: Bool = false) {
        let header = item(at: 0)
        header?.title = nowPlaying ? "Now Playing" : selection?.rawValue ?? "Browse"
        header?.image = NSImage(systemSymbolName: nowPlaying ? "waveform" : selection?.symbol ?? "sidebar.left", accessibilityDescription: nil)
        for item in itemArray {
            guard let destination = item.representedObject as? BrowserDestination else { continue }
            item.state = destination == selection ? .on : .off
        }
        currentPlaylist.isEnabled = hasPlaylist
        let shown = itemArray.compactMap { $0.representedObject as? JellyfinNode }
        if shown.map(ObjectIdentifier.init) != collections.map(ObjectIdentifier.init) {
            for item in itemArray where item.representedObject is JellyfinNode { menu?.removeItem(item) }
            // Movies, Music and Photos follow Home and YouTube, before History.
            for (offset, root) in collections.enumerated() {
                let item = NSMenuItem(title: root.title, action: #selector(openCollection(_:)), keyEquivalent: "")
                item.target = self
                item.representedObject = root
                item.image = NSImage(systemSymbolName: root.symbol, accessibilityDescription: nil)
                menu?.insertItem(item, at: 3 + offset)
            }
        }
        synchronizeTitleAndSelectedItem()
    }

    @objc private func choose(_ item: NSMenuItem) {
        guard let destination = item.representedObject as? BrowserDestination else { return }
        chrome.navigate(to: destination)
    }

    @objc private func openCollection(_ item: NSMenuItem) {
        guard let root = item.representedObject as? JellyfinNode else { return }
        chrome.openLibrary(root)
    }

    @objc private func showPlaylist() { chrome.fullQueue() }
    @objc private func openPlaylist() { chrome.openPlaylist() }
    @objc private func openFile() { chrome.openFile() }
}

struct BrowserSourceMenu: NSViewRepresentable {
    let chrome: BrowserChrome
    let selection: BrowserDestination?
    let collections: [JellyfinNode]
    let hasPlaylist: Bool
    let nowPlaying: Bool
    let overVideo: Bool

    func makeNSView(context: Context) -> BrowserSourceButton { BrowserSourceButton(chrome: chrome) }

    func updateNSView(_ button: BrowserSourceButton, context: Context) {
        // AppKit draws the title, so SwiftUI's white ink does not reach it.
        button.appearance = overVideo ? NSAppearance(named: .darkAqua) : nil
        button.update(selection: selection, collections: collections, hasPlaylist: hasPlaylist, nowPlaying: nowPlaying)
    }
}

/// Keep the original layer-hosting view attached to its original superview.
/// Changing only the constraints keeps the display link and GL context alive.
private final class ExpandVideoButton: NSButton {
    // Activate on release without running a nested AppKit event loop.
    override func mouseDown(with event: NSEvent) {}
    override func mouseUp(with event: NSEvent) {
        if bounds.contains(convert(event.locationInWindow, from: nil)) { sendAction(action, to: target) }
    }
}

final class BrowserLayout: NSObject {
    let chrome = BrowserChrome()
    let nowPlaying = BrowserMusic()
    let playlists = SavedPlaylistController()
    private var cornerBottom: NSLayoutConstraint?
    func reserveMusicBar(_ height: CGFloat) { cornerBottom?.constant = -49 - height }
    var episodePrompt: NSView?
    private(set) var tabs: NSView!
    /// The row's mounted controls, for the hosted checks.
    private(set) var controls: [String: HistoryControl] = [:]
    /// Shifts the row away from the window buttons in the hosted negative control.
    var verificationOffset: CGFloat = 0
    let expand: NSButton = ExpandVideoButton()
    let pause = NSButton()
    let close = NSButton()
    let move = NSButton()
    private var full: [NSLayoutConstraint] = []
    private var corner: [NSLayoutConstraint] = []
    private var left: NSLayoutConstraint!
    private var right: NSLayoutConstraint!
    private(set) var docked = false
    private weak var video: NSView?
    var onExpand: () -> Void = {}
    var onPause: () -> Void = {}

    func install(in root: NSView, video: NSView, full: [NSLayoutConstraint]) {
        self.full = full
        self.video = video
        let host = MainActor.assumeIsolated {
            FirstClickHostingView(rootView: BrowserToolbar(model: chrome)
                .coordinateSpace(name: "history-surface")
                .onPreferenceChange(HistoryBoundsKey.self) { [weak self] in self?.controls = $0 })
        }
        host.sizingOptions = []
        host.safeAreaRegions = []
        tabs = host
        host.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(host)
        NSLayoutConstraint.activate([
            host.topAnchor.constraint(equalTo: root.topAnchor, constant: verificationOffset),
            host.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            host.heightAnchor.constraint(equalToConstant: BrowserToolbar.height),
        ])
        let preferred = video.widthAnchor.constraint(equalTo: root.widthAnchor, multiplier: 0.36)
        // Once the corner reaches its width or height cap, the preview must
        // yield to the user's window size. Hiding it for Music keeps these
        // constraints active so returning to the video preserves its corner.
        preferred.priority = .init(NSLayoutConstraint.Priority.windowSizeStayPut.rawValue - 1)
        left = video.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 16)
        right = video.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -16)
        let bottom = video.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -49)
        cornerBottom = bottom
        corner = [
            bottom,
            video.heightAnchor.constraint(equalTo: video.widthAnchor, multiplier: 9.0 / 16),
            video.widthAnchor.constraint(lessThanOrEqualToConstant: 320),
            video.heightAnchor.constraint(lessThanOrEqualTo: root.heightAnchor, multiplier: 0.47),
            preferred,
        ]
        for (button, title, symbol, action) in [
            (expand, "Return to video", "", #selector(restoreVideo)),
            (pause, "Pause", "pause.fill", #selector(playPause)),
            (move, "Move video to the other corner", "arrow.left.and.right", #selector(moveVideo)),
            (close, "Close Media", "xmark", #selector(closeVideo)),
        ] {
            button.title = ""
            button.isBordered = false
            button.setAccessibilityLabel(title)
            button.toolTip = title
            button.isHidden = true
            button.target = self
            button.action = action
            button.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(button)
            if button === expand {
                NSLayoutConstraint.activate([
                    button.leadingAnchor.constraint(equalTo: video.leadingAnchor),
                    button.trailingAnchor.constraint(equalTo: video.trailingAnchor),
                    button.topAnchor.constraint(equalTo: video.topAnchor),
                    button.bottomAnchor.constraint(equalTo: video.bottomAnchor),
                ])
            } else {
                button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: title)
                button.contentTintColor = .white
                button.wantsLayer = true
                button.layer?.cornerRadius = 13
                button.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.65).cgColor
                NSLayoutConstraint.activate([
                    button.widthAnchor.constraint(equalToConstant: 26),
                    button.heightAnchor.constraint(equalToConstant: 26),
                    button.topAnchor.constraint(equalTo: video.topAnchor, constant: 6),
                ])
            }
        }
        NSLayoutConstraint.activate([
            pause.leadingAnchor.constraint(equalTo: video.leadingAnchor, constant: 6),
            close.trailingAnchor.constraint(equalTo: video.trailingAnchor, constant: -6),
            move.trailingAnchor.constraint(equalTo: close.leadingAnchor, constant: -4),
        ])
    }

    func setCorner(_ enabled: Bool) {
        guard enabled != docked, let video else { return }
        docked = enabled
        video.isHidden = false
        NSLayoutConstraint.deactivate(enabled ? full : corner + [left, right])
        NSLayoutConstraint.activate(enabled ? corner + [right] : full)
        for button in [expand, pause, close, move] { button.isHidden = !enabled }
        video.layer?.cornerRadius = enabled ? 10 : 0
        video.layer?.masksToBounds = enabled
        video.superview?.layoutSubtreeIfNeeded()
        (video as? VideoView)?.redraw()
    }

    func hideSuspendedVideo(_ hidden: Bool) {
        guard docked else { return }
        video?.isHidden = hidden
        for button in [expand, pause, close, move] { button.isHidden = hidden }
    }

    func updatePause(_ isPaused: Bool) {
        guard isPaused != chrome.paused else { return }
        chrome.paused = isPaused
        let title = isPaused ? "Play" : "Pause"
        pause.image = NSImage(systemSymbolName: isPaused ? "play.fill" : "pause.fill", accessibilityDescription: title)
        pause.setAccessibilityLabel(title)
        pause.toolTip = title
    }

    @objc private func restoreVideo() { onExpand() }
    @objc private func playPause() { onPause() }
    @objc private func closeVideo() { chrome.close() }
    @objc private func moveVideo() {
        let wasLeft = left.isActive
        (wasLeft ? left : right)?.isActive = false
        (wasLeft ? right : left)?.isActive = true
    }
}

extension PlayerApp {
    var isBrowsingLibrary: Bool { windowBehaviour?.window.isBrowsingLibrary == true }

    func connectBrowser() {
        browser.onExpand = { [weak self] in
            guard let self else { return }
            if jellyfinLibrary.musicCanReturn { jellyfinLibrary.returnToPlaylist() }
            else { closeJellyfinLibrary(keepingSelection: true) }
        }
        browser.onPause = { [weak self] in
            guard let self else { return }
            if jellyfinLibrary.musicCanReturn { jellyfinLibrary.returnToPlaylist() }
            else { togglePause() }
        }
        browser.chrome.select = { [weak self] section in MainActor.assumeIsolated { self?.browse(section) } }
        browser.chrome.back = { [weak self] in
            guard let self else { return }
            if browser.nowPlaying.showingDetail || browser.nowPlaying.showingQueue {
                browser.nowPlaying.dismiss()
            } else if navigation.section == nil {
                browser.chrome.select(navigation.origin)
            } else if browser.chrome.destination == .playlists && browser.chrome.saved.selection != nil {
                MainActor.assumeIsolated { self.browser.chrome.saved.select(nil) }
            } else if browser.chrome.destination == .jellyfin && jellyfinLibrary.selection != nil {
                jellyfinLibrary.closeSelection()
            } else if browser.chrome.destination == .jellyfin && jellyfinLibrary.directory != nil {
                jellyfinLibrary.backToParent()
            } else {
                browser.chrome.select(.home)
            }
        }
        browser.chrome.resumeAlbum = { [weak self] in
            guard let self, jellyfinLibrary.parkedMusicTrack != nil else { return }
            if navigation.section == nil { browser.chrome.select(navigation.origin) }
            jellyfinLibrary.resumeMusic { [weak self] in self?.browser.nowPlaying.setDetail(true) }
        }
        browser.chrome.openFile = { [weak self] in self?.openFile() }
        browser.chrome.openURL = { [weak self] in self?.history.welcome.openURL() }
        browser.chrome.settings = { [weak self] in self?.history.welcome.showSettings() }
        browser.chrome.togglePin = { [weak self] in self?.windowBehaviour?.togglePin() }
        browser.chrome.openPlaylist = { [weak self] in
            guard let self, let window, window.attachedSheet == nil,
                  case .openFormats(let formats)? = client?.query(.openFormats) else { return }
            let playlists = OpenFormats(video: [], audio: [], subtitle: [], playlist: formats.playlist)
            OpenPanelConfiguration.files(playlists).present(on: window, prompt: "Open Playlist") { [weak self] urls in
                self?.open(urls)
            }
        }
        browser.chrome.privacy = { [weak self] in
            guard let self, let client else { return }
            history.page.setPrivate(!client.store.privateSession)
        }
        browser.chrome.library = jellyfinLibrary
        browser.chrome.queue = { [weak self] in
            guard let self else { return }
            if jellyfinLibrary.musicTrack != nil {
                browser.nowPlaying.setQueue(!browser.nowPlaying.showingQueue)
                return
            }
            if browser.chrome.queueShown { browser.chrome.queueShown = false; return }
            browser.chrome.dismissSearch()
            browser.chrome.playlist = client?.store.playlist ?? PlaylistState()
            browser.chrome.queueShown = true
        }
        browser.chrome.removeQueued = { [weak self] index, entry in
            guard let client = self?.client, client.store.playlist.items.indices.contains(index),
                  client.store.playlist.items[index] == entry, client.store.playlist.currentIndex != index else { return }
            _ = client.dispatch(.playlist(action: .remove(index: index)))
        }
        browser.chrome.playWaiting = { [weak self] in
            self?.browser.chrome.queueShown = false
            self?.playWaiting()
        }
        history.welcome.onPlayWaiting = { [weak self] in self?.playWaiting() }
        browser.chrome.playQueued = { [weak self] in
            guard let self, let client, client.store.snapshot.source == nil else { return }
            let generation = navigation.openCount
            jellyfinLibrary.playQueued(ready: { [weak self] source, start in
                guard let self, navigation.openCount == generation, client.store.snapshot.source == nil else { return }
                play(source, resumeFrom: start)
            }, unavailable: { [weak self] in self?.statusLayer.show(toast: "Couldn’t open the queued edition") })
        }
        browser.chrome.fullQueue = { [weak self] in
            guard let self else { return }
            if jellyfinLibrary.musicTrack != nil {
                browser.nowPlaying.setQueue(true)
                return
            }
            if navigation.inCorner { closeJellyfinLibrary(keepingSelection: true) }
            upNext.panel.select(.upNext)
            if !upNext.show() { statusLayer.show(toast: "Up Next is empty") }
        }
        if let root = browser.tabs?.superview {
            let sheet = MainActor.assumeIsolated {
                FirstClickHostingView(rootView: JellyfinEpisodePrompt(library: jellyfinLibrary, play: { [weak self] source, start in
                    self?.play(source, resumeFrom: start)
                }, back: { [weak self] in
                    guard let self, let series = jellyfinLibrary.nextEpisode?.series else { return }
                    browser.chrome.local = false
                    browse(.library)
                    jellyfinLibrary.selection = nil
                    jellyfinLibrary.query = series
                    jellyfinLibrary.search()
                }))
            }
            browser.episodePrompt = sheet
            jellyfinLibrary.episodePromptChanged = { [weak self] shown in
                self?.history.reserveEpisodeRow(shown)
            }
            sheet.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(sheet)
            let bottom = sheet.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -12)
            browser.nowPlaying.install(in: root, library: jellyfinLibrary, chrome: browser.chrome) { [weak self, weak bottom] height in
                self?.history.reserveMusicBar(height)
                self?.browser.reserveMusicBar(height)
                self?.browser.hideSuspendedVideo(height > 0)
                MainActor.assumeIsolated { self?.browser.playlists.syncScope() }
                bottom?.constant = -12 - height
            }
            NSLayoutConstraint.activate([
                sheet.centerXAnchor.constraint(equalTo: root.centerXAnchor),
                bottom,
                sheet.widthAnchor.constraint(lessThanOrEqualTo: root.widthAnchor, constant: -24),
            ])
        }
        browser.chrome.close = { [weak self] in
            guard let self else { return }
            if navigation.inCorner, jellyfinLibrary.musicTrack != nil {
                jellyfinLibrary.musicSession.canReturn = false
                _ = client?.dispatch(.close)
            } else { closeMedia() }
        }
        browser.chrome.find = { [weak self] in MainActor.assumeIsolated { self?.showUnifiedSearch() } }
        if let window = windowBehaviour?.window {
            window.onSearch = { [weak chrome = browser.chrome] in chrome?.find() }
            window.onFind = { [weak window, weak chrome = browser.chrome] in
                guard let window else { return }
                MainActor.assumeIsolated { chrome?.findInPage(in: window) }
            }
        }
        windowBehaviour?.window.onBrowserEscape = { [weak self] in
            guard let self else { return }
            if browser.nowPlaying.showingDetail || browser.nowPlaying.showingQueue {
                browser.nowPlaying.dismiss()
                return
            }
            if browser.chrome.destination == .playlists && browser.chrome.saved.selection != nil {
                MainActor.assumeIsolated { self.browser.chrome.saved.select(nil) }
            } else if browser.chrome.destination == .jellyfin && jellyfinLibrary.selection != nil {
                jellyfinLibrary.closeSelection()
            } else if browser.chrome.destination == .jellyfin,
                      jellyfinLibrary.directory?.playlistSelection.stop() == true {
                return
            } else if browser.chrome.destination == .jellyfin, browser.chrome.saved.jellyfinSelection.stop() {
                return
            } else if browser.chrome.destination == .local, browser.chrome.saved.localSelection.stop() {
                return
            } else if browser.chrome.destination == .youtube, browser.chrome.saved.youTubeSelection.stop() {
                return
            } else if browser.chrome.destination == .jellyfin && jellyfinLibrary.directory != nil {
                jellyfinLibrary.backToParent()
            } else { closeJellyfinLibrary(keepingSelection: true) }
        }
    }

    func syncBrowserChrome() {
        guard let tabs = browser.tabs else { return }
        browser.chrome.selected = navigation.section
        browser.chrome.playing = navigation.hasPlayback
        browser.updatePause(client?.store.snapshot.status == .paused)
        let show = navigation.section != nil || osc.isRevealed
        tabs.isHidden = !show || miniPlayer.isActive || music.isActive || errorShown
    }

    @MainActor @objc func toggleJellyfinLibrary() {
        guard let window, window.attachedSheet == nil else { return }
        if let event = NSApp.currentEvent, event.type == .keyDown, event.isARepeat { return }
        if navigation.section == .library { closeJellyfinLibrary(keepingSelection: true) }
        else { openJellyfinLibrary() }
    }

    @MainActor func openJellyfinLibrary() {
        browser.chrome.local = false
        browse(.library)
    }

    @MainActor func browse(_ section: PlayerSection) {
        guard let window, let root = dropTarget?.content, window.attachedSheet == nil else { return }
        window.makeKeyAndOrderFront(nil)
        dismissFocus()
        miniPlayer.restore()
        if music.isActive { music.restoreStandard() }
        commandPopover.dismiss()
        tracks.dismissPopover()
        upNext.hide()
        lyrics.hide()
        window.makeFirstResponder(nil)
        windowBehaviour?.cancelVideoClick()
        browser.chrome.dismissSearch()
        browser.nowPlaying.dismiss()
        if section != .library || browser.chrome.librarySource != .playlists {
            browser.playlists.leave()
        }
        if section != .library || browser.chrome.librarySource != .youtube { browser.chrome.youTube?.hidden() }
        navigation.browse(section)
        // An interactive file notice must remain available. A playback-only
        // confirmation would otherwise cover the first browser row.
        if navigation.inCorner && statusLayer.toast.content?.revealPath == nil {
            statusLayer.toast.dismiss()
        }
        if section != .library { jellyfinLibrary.refreshViewingHistory() }
        let browsing = navigation.inCorner || section != .home
        let changed = isBrowsingLibrary != browsing
        windowBehaviour?.setLibraryVisible(browsing, title: section == .library && browser.chrome.librarySource == .youtube
            ? BrowserDestination.youtube.rawValue : section.rawValue)
        if changed { osc.suspend(browsing) }
        if section != .library { detachLibrary(keepingSelection: true) }
        let pane = history.welcomeView
        history.present(section)
        pane.setAccessibilityLabel(section.rawValue)
        if section == .library { attachLibrary(to: root) }
        browser.setCorner(navigation.inCorner)
        browser.hideSuspendedVideo(jellyfinLibrary.musicTrack != nil)
        dropTarget?.usesInlineHighlight = section == .home && !navigation.inCorner
        window.recalculateKeyViewLoop()
        if section == .library { window.makeFirstResponder(jellyfinHost) }
        syncBrowserChrome()
        syncFocusButton()
    }

    func closeJellyfinLibrary(keepingSelection: Bool = false) {
        guard isBrowsingLibrary else { return }
        if navigation.hasPlayback {
            if jellyfinLibrary.musicCanReturn {
                jellyfinLibrary.returnToPlaylist()
                return
            }
            navigation.expand()
            leaveBrowser(keepingSelection: keepingSelection)
        } else {
            MainActor.assumeIsolated { browse(.home) }
        }
    }

    func leaveBrowser(keepingSelection: Bool) {
        MainActor.assumeIsolated { self.browser.playlists.leave() }
        browser.chrome.youTube?.hidden()
        window?.makeFirstResponder(nil)
        browser.chrome.dismissSearch()
        browser.nowPlaying.dismiss()
        browser.setCorner(false)
        detachLibrary(keepingSelection: keepingSelection)
        history.setWelcomeShown(false)
        if isBrowsingLibrary {
            windowBehaviour?.setLibraryVisible(false)
            osc.suspend(false)
        }
        window?.recalculateKeyViewLoop()
        window?.makeFirstResponder(video)
        video?.redraw()
        syncBrowserChrome()
        MainActor.assumeIsolated { syncFocusButton() }
    }

    func updateWelcome(_ snapshot: SessionSnapshot) {
        let idle = HistoryIntegration.welcomeDue(snapshot, scanning: client?.store.playlist.scanning ?? false,
                                                  errorShown: errorShown)
        if idle, navigation.hasPlayback {
            navigation.ended(privateSession: browser.chrome.isPrivate)
            browser.setCorner(false)
            if let destination = navigation.section { MainActor.assumeIsolated { browse(destination) } }
        } else if snapshot.source != nil, !navigation.hasPlayback {
            // Launch Services, the queue and handoffs may replace an idle page
            // without passing through the standard open panel.
            navigation.opening()
            leaveBrowser(keepingSelection: false)
        } else if errorShown, navigation.inCorner {
            navigation.expand()
            leaveBrowser(keepingSelection: true)
        }
        history.setWelcomeShown((idle || navigation.inCorner) && navigation.section != .library)
        dropTarget?.usesInlineHighlight = idle && navigation.section == .home
        if history.showsWelcome || navigation.section == .library { prompt.isHidden = true }
        syncBrowserChrome()
    }
}
