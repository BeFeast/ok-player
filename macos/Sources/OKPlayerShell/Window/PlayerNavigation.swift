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
    var playing = false
    var paused = false
    var librarySource: BrowserDestination = .jellyfin
    var local: Bool {
        get { librarySource == .local }
        set { librarySource = newValue ? .local : .jellyfin }
    }
    let saved = SavedPlaylistsModel()
    @ObservationIgnored var saveQueue: () -> Void = {}
    let findRequests = PassthroughSubject<BrowserFindRequest, Never>()
    @ObservationIgnored weak var historyField: NSTextField?
    var searching = false
    var searchText = ""
    var searchView: AnyView?
    @ObservationIgnored weak var searchField: NSTextField?
    var queueShown = false
    var playlist = PlaylistState()
    var library: JellyfinLibrary?
    @ObservationIgnored var removeQueued: (Int, PlaylistEntry) -> Void = { _, _ in }
    @ObservationIgnored var playQueued: () -> Void = {}
    @ObservationIgnored var fullQueue: () -> Void = {}
    func dismissSearch() {
        searchField = nil
        searchView = nil
        searching = false
        searchText = ""
        queueShown = false
    }
    @ObservationIgnored var openFile: () -> Void = {}
    @ObservationIgnored var openPlaylist: () -> Void = {}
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

    var symbol: String {
        switch self {
        case .home: "house"
        case .history: "clock.arrow.circlepath"
        case .playlists: "music.note.list"
        case .jellyfin: "play.rectangle.on.rectangle"
        case .local: "desktopcomputer"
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

    func navigate(to destination: BrowserDestination) {
        switch destination {
        case .home: select(.home)
        case .history: select(.history)
        case .jellyfin, .local, .playlists:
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

    func update(selection: BrowserDestination?, hasPlaylist: Bool, nowPlaying: Bool = false, browse: Bool = false) {
        let header = item(at: 0)
        let current = browse ? nil : selection
        header?.title = nowPlaying ? "Now Playing" : current?.rawValue ?? "Browse"
        header?.image = NSImage(systemSymbolName: nowPlaying ? "waveform" : current?.symbol ?? "sidebar.left", accessibilityDescription: nil)
        for item in itemArray {
            guard let destination = item.representedObject as? BrowserDestination else { continue }
            item.state = destination == selection ? .on : .off
        }
        currentPlaylist.isEnabled = hasPlaylist
        synchronizeTitleAndSelectedItem()
    }

    @objc private func choose(_ item: NSMenuItem) {
        guard let destination = item.representedObject as? BrowserDestination else { return }
        chrome.navigate(to: destination)
    }

    @objc private func showPlaylist() { chrome.fullQueue() }
    @objc private func openPlaylist() { chrome.openPlaylist() }
    @objc private func openFile() { chrome.openFile() }
}

private struct BrowserSourceMenu: NSViewRepresentable {
    let chrome: BrowserChrome
    let selection: BrowserDestination?
    let hasPlaylist: Bool
    let nowPlaying: Bool
    let browse: Bool

    func makeNSView(context: Context) -> BrowserSourceButton { BrowserSourceButton(chrome: chrome) }

    func updateNSView(_ button: BrowserSourceButton, context: Context) {
        button.update(selection: selection, hasPlaylist: hasPlaylist, nowPlaying: nowPlaying, browse: browse)
    }
}

/// Keep the stronger tint local to navigation controls, leaving the footage
/// visible through the spaces between them.
enum VideoNavigation {
    static func controlTint(dark: Bool) -> NSColor {
        (dark ? NSColor.black : NSColor.white).withAlphaComponent(0.64)
    }
}

/// Blend with the playing frame only. Keep the controls outside this view so
/// they remain at full opacity and keep their own focus and hit targets.
private struct VideoToolbarBlur: NSViewRepresentable {
    func makeNSView(context: Context) -> NSVisualEffectView {
        let blur = NSVisualEffectView()
        blur.blendingMode = .withinWindow
        blur.material = .headerView
        blur.state = .active
        blur.alphaValue = 0.18
        blur.wantsLayer = true
        blur.layer?.cornerRadius = 10
        blur.layer?.masksToBounds = true
        blur.setAccessibilityElement(false)
        return blur
    }

    func updateNSView(_ view: NSVisualEffectView, context: Context) {}
}

/// Shared navigation stays independent of a decoder. A return button always
/// addresses the suspended session, never the visible album or folder.
struct BrowserToolbar: View {
    let model: BrowserChrome
    @AppStorage(Riviera.key) private var themed = false
    @AppStorage(Riviera.azureKey) private var azure = false
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        GeometryReader { space in
            let narrow = space.size.width < 700
            let source = model.destination
            let translucent = source == nil && !reduceTransparency && contrast != .increased
            let shade: Color = scheme == .dark ? .black : .white
            let tint = translucent ? Color(nsColor: VideoNavigation.controlTint(dark: scheme == .dark)) : Color.clear
            let music = model.library?.musicTrack != nil
            let studio = themed && source == .home && !model.nowPlaying
            let sidebar = studio && scheme == .light && StudioSidebar.width(for: space.size.width) != nil
                && model.welcome?.isFirstRun == false
            let scope = studio && scheme == .dark && space.size.width >= 980
                && model.library?.parkedMusicTrack == nil && !model.playing
            HStack(spacing: narrow ? 4 : 12) {
                if model.nowPlaying || source == nil || source == .playlists || (source == .local && !narrow) {
                    tool("Back", "chevron.left", model.back)
                        .background(tint, in: RoundedRectangle(cornerRadius: 8))
                }
                BrowserSourceMenu(chrome: model, selection: source,
                                  hasPlaylist: model.playing || music, nowPlaying: model.nowPlaying, browse: sidebar || scope)
                    .frame(width: model.nowPlaying || source == .local ? 132 : 114, height: 30)
                    .background(tint, in: RoundedRectangle(cornerRadius: 8))
                    .historyBounds("browser.source")
                if source == .jellyfin, !model.nowPlaying, space.size.width > 820,
                   let library = model.shortcutLibrary, !library.libraries.isEmpty {
                    Divider().frame(height: 15)
                    let count = library.libraries.count
                    Text(count == 1 ? "1 library" : "\(count) libraries")
                        .font(.system(size: 12)).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                }
                Spacer(minLength: 0)
                if let library = model.library {
                    if let song = library.parkedMusicTrack {
                        returnButton(library, song: song, narrow: narrow)
                    } else if library.musicCanReturn && model.playing {
                        returnButton(library, song: nil, narrow: narrow)
                    } else if !sidebar && !model.nowPlaying && (source == .home || source == nil) {
                        shortcuts(width: space.size.width, narrow: narrow, scope: scope, home: source == .home)
                            .background(tint, in: RoundedRectangle(cornerRadius: 8))
                    }
                }
                Spacer(minLength: 0)
                if source == .jellyfin, !model.isPrivate, !model.nowPlaying, let library = model.library,
                   library.user != nil, !library.applyingVisibility {
                    if narrow {
                        JellyfinSyncButton(library: library).labelStyle(.iconOnly).fixedSize()
                    } else {
                        JellyfinSyncButton(library: library).fixedSize()
                    }
                } else if model.isPrivate && !narrow {
                    Text("Private").font(.callout).foregroundStyle(translucent ? Color.primary : Color.secondary).lineLimit(1)
                        .background(tint, in: RoundedRectangle(cornerRadius: 8))
                }
                HStack(spacing: narrow ? 2 : 8) {
                    if source == .home || source == .history || source == .local || source == .playlists,
                       !model.nowPlaying, model.shortcutLibrary != nil {
                        tool("Jellyfin libraries", "rectangle.stack", model.openLibraries)
                            .historyBounds("browser.libraries", action: model.openLibraries)
                    }
                    tool("Search", "magnifyingglass", model.find)
                        .popover(isPresented: Binding(get: { model.searching }, set: { if !$0 { model.dismissSearch() } })) {
                            model.searchView
                        }
                    if source != nil && !music {
                        tool("Up Next", "text.line.first.and.arrowtriangle.forward", model.queue)
                            .popover(isPresented: Binding(get: { model.queueShown }, set: { model.queueShown = $0 })) {
                                if let library = model.library { BrowserQueue(chrome: model, library: library) }
                            }
                    }
                    if source == nil {
                        tool("Close Media", "xmark", model.close)
                    } else {
                        tool(model.isPrivate ? "End Private Session" : "Start Private Session",
                             model.isPrivate ? "eye.slash.fill" : "eye", model.privacy)
                    }
                }
                .padding(.horizontal, 4)
                .background {
                    if studio {
                        Capsule().fill(scheme == .dark ? Color.black.opacity(0.2) : .white.opacity(0.8))
                            .overlay(Capsule().strokeBorder(PaletteRole.borderSubtle.swiftUI, lineWidth: 0.6))
                    }
                }
                .background(tint, in: RoundedRectangle(cornerRadius: 8))
                .historyBounds("browser.actions")
            }
            .padding(.horizontal, narrow ? 8 : 18)
            .frame(width: space.size.width, height: space.size.height)
            .shadow(color: translucent ? shade : .clear, radius: 1.4, y: 0.5)
            .background(WindowDragBackground())
            .background {
                if translucent {
                    VideoToolbarBlur()
                        .overlay(RoundedRectangle(cornerRadius: 10).fill(shade.opacity(0.06)))
                        .allowsHitTesting(false)
                } else if source == nil {
                    RoundedRectangle(cornerRadius: 10).fill(PaletteRole.surface.swiftUI)
                } else if sidebar, let width = StudioSidebar.width(for: space.size.width) {
                    HStack(spacing: 0) {
                        Color(nsColor: .fromSRGB(azure ? 0xEDF7FF : 0xF0F8F9)).frame(width: width)
                        PaletteRole.surface.swiftUI
                    }
                } else {
                    PaletteRole.surface.swiftUI
                }
            }
            .buttonStyle(.plain)
        }
    }

    private func shortcuts(width: CGFloat, narrow: Bool, scope: Bool, home: Bool) -> some View {
        HStack(spacing: narrow ? 4 : 18) {
            if scope {
                Button { model.navigate(to: .home) } label: {
                    Label("Home", systemImage: "house.fill")
                        .fontWeight(.semibold).padding(.horizontal, 14).frame(height: 28)
                        .foregroundStyle(Color(nsColor: .fromSRGB(0x352139)))
                        .background(Color(nsColor: .fromSRGB(0xFFF2E4)), in: Capsule())
                }.accessibilityAddTraits(.isSelected)
            }
            ForEach(home ? BrowserShortcut.allCases : [.music], id: \.self) { kind in
                shortcut(kind, compact: narrow, width: width)
            }
            if scope {
                Button { model.navigate(to: .history) } label: {
                    Label("History", systemImage: "clock").frame(height: 30).padding(.trailing, 10)
                }
            }
        }
        .padding(scope ? 3 : 0)
        .background {
            if scope {
                Capsule().fill(Color.black.opacity(0.2))
                    .overlay(Capsule().strokeBorder(PaletteRole.borderSubtle.swiftUI, lineWidth: 0.6))
            }
        }
    }

    @ViewBuilder private func shortcut(_ kind: BrowserShortcut, compact: Bool, width: CGFloat) -> some View {
        let roots = model.shortcutRoots(kind)
        let id = "browser." + kind.rawValue
        if roots.count == 1, let root = roots.first {
            HistoryButton(id, action: { model.openLibrary(root) }) {
                HStack(spacing: 6) {
                    Image(systemName: kind.symbol)
                    if !compact {
                        Text(root.title).lineLimit(1)
                            .frame(maxWidth: width < 860 ? 76 : 120, alignment: .leading)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                }.frame(minWidth: 28, minHeight: 30).contentShape(Rectangle())
            }.accessibilityLabel("Open " + root.title).help("Open " + root.title)
        } else if roots.count > 1 {
            let title = kind.rawValue.capitalized
            Menu {
                ForEach(roots) { root in Button(root.title) { model.openLibrary(root) } }
            } label: {
                if compact { Image(systemName: kind.symbol).frame(width: 28, height: 30) }
                else { Label(title, systemImage: kind.symbol) }
            }
            .menuStyle(.borderlessButton).menuIndicator(compact ? .hidden : .automatic)
            .fixedSize().accessibilityLabel(title + " libraries").help(title + " libraries")
            .historyBounds(id)
        }
    }

    private func returnButton(_ library: JellyfinLibrary, song: JellyfinNode?, narrow: Bool) -> some View {
        let title = song?.title ?? model.videoTitle
        let time = LocalEditionText.clock(song == nil ? model.videoTime : library.musicPosition) ?? "0:00"
        return Button {
            if let song {
                guard library.parkedMusicTrack === song else { return }
                model.resumeAlbum()
            } else if library.parkedMusicTrack == nil { library.returnToPlaylist() }
        } label: {
            HStack(spacing: 7) {
                Image(systemName: "arrow.uturn.backward").foregroundStyle(PaletteRole.link.swiftUI)
                if !narrow, let album = library.parkedMusicAlbum {
                    MusicArt(library: library, album: album, small: true).frame(width: 26, height: 26)
                } else if !narrow, song == nil, let art = model.videoArt {
                    Image(nsImage: art).resizable().scaledToFill().frame(width: 42, height: 24)
                        .clipShape(RoundedRectangle(cornerRadius: 4))
                }
                Text(title).lineLimit(1).truncationMode(.tail).fontWeight(.semibold)
                if !narrow { Text(time).monospacedDigit().foregroundStyle(PaletteRole.textMuted.swiftUI) }
            }.padding(.horizontal, 8).frame(height: 31)
                .background(PaletteRole.selected.swiftUI, in: RoundedRectangle(cornerRadius: 8))
        }.frame(maxWidth: narrow ? 155 : 310)
            .help("Resume " + title + " at " + time).accessibilityLabel("Resume " + title + " at " + time)
            .historyBounds("browser.return")
    }

    private func tool(_ title: String, _ symbol: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 14, weight: .medium))
                .frame(width: 28, height: 30).contentShape(Rectangle())
        }.accessibilityLabel(title).help(title)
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
        let host = MainActor.assumeIsolated { FirstClickHostingView(rootView: BrowserToolbar(model: chrome)) }
        host.sizingOptions = []
        tabs = host
        host.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(host)
        NSLayoutConstraint.activate([
            host.topAnchor.constraint(equalTo: root.safeAreaLayoutGuide.topAnchor, constant: 3),
            host.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            host.heightAnchor.constraint(equalToConstant: 40),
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
                jellyfinLibrary.selection = nil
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
                jellyfinLibrary.selection = nil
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
        navigation.browse(section)
        // An interactive file notice must remain available. A playback-only
        // confirmation would otherwise cover the first browser row.
        if navigation.inCorner && statusLayer.toast.content?.revealPath == nil {
            statusLayer.toast.dismiss()
        }
        if section != .library { jellyfinLibrary.refreshViewingHistory() }
        let browsing = navigation.inCorner || section != .home
        let changed = isBrowsingLibrary != browsing
        windowBehaviour?.setLibraryVisible(browsing, title: section.rawValue)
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
