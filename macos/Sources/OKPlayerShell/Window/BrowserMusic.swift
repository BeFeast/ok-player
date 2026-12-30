import AppKit
import SwiftUI
import Observation

/// The album decoder outlives the Library tab. Keep the transport on the
/// window so replacing a browser page never replaces the playing session.
final class BrowserMusic {
    static let height: CGFloat = 98
    /// More above the bar while a song that broke off waits for Retry.
    static let breakHeight: CGFloat = 48
    private(set) var host: NSView?
    private var collapsed: NSLayoutConstraint?
    private var expanded: NSLayoutConstraint?
    private let state = MusicPanelState()
    private(set) var controls: [String: HistoryControl] = [:]
    var showingQueue: Bool { state.queue }
    var showingDetail: Bool { state.detail }
    private weak var chrome: BrowserChrome?

    func install(in root: NSView, library: JellyfinLibrary, chrome: BrowserChrome,
                 reserve: @escaping (CGFloat) -> Void) {
        self.chrome = chrome
        let panel = MainActor.assumeIsolated {
            FirstClickHostingView(rootView: BrowserMusicPanel(library: library, chrome: chrome, state: state))
        }
        panel.identifier = NSUserInterfaceItemIdentifier("music.transport")
        panel.sizingOptions = []
        panel.translatesAutoresizingMaskIntoConstraints = false
        panel.isHidden = true
        root.addSubview(panel)
        host = panel
        let bar = panel.heightAnchor.constraint(equalToConstant: Self.height)
        collapsed = bar
        expanded = panel.topAnchor.constraint(equalTo: root.topAnchor, constant: BrowserToolbar.height)
        NSLayoutConstraint.activate([
            panel.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            panel.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            panel.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            bar,
        ])
        state.report = { [weak self] in self?.controls = $0 }
        state.showQueue = { [weak self] in self?.setQueue($0) }
        state.showDetail = { [weak self] in self?.setDetail($0) }
        let fit = { [weak self] (present: Bool, broken: Bool) in
            let height = Self.height + (broken ? Self.breakHeight : 0)
            self?.collapsed?.constant = height
            reserve(present ? height : 0)
        }
        library.musicSession.onPresenceChange = { [weak self, weak chrome] present in
            guard let self else { return }
            if !present {
                dismiss()
                controls = [:]
            } else {
                chrome?.dismissSearch()
            }
            host?.isHidden = !present
            fit(present, library.musicBreak != nil)
        }
        library.musicSession.onBreakChange = { [weak library] broken in fit(library?.musicTrack != nil, broken) }
        library.musicSession.onPresenceChange(library.musicTrack != nil)
    }

    func setQueue(_ open: Bool) {
        guard !open || host?.isHidden == false else { return }
        state.queue = open
        updateLayout()
    }

    func setDetail(_ open: Bool) {
        guard !open || host?.isHidden == false else { return }
        state.detail = open
        chrome?.nowPlaying = open
        updateLayout()
    }

    func dismiss() {
        state.queue = false
        setDetail(false)
    }

    private func updateLayout() {
        let full = state.detail || state.queue
        (full ? collapsed : expanded)?.isActive = false
        (full ? expanded : collapsed)?.isActive = true
    }
}

@Observable
private final class MusicPanelState {
    var queue = false
    var detail = false
    @ObservationIgnored var report: ([String: HistoryControl]) -> Void = { _ in }
    @ObservationIgnored var showQueue: (Bool) -> Void = { _ in }
    @ObservationIgnored var showDetail: (Bool) -> Void = { _ in }
}

private struct BrowserMusicPanel: View {
    let library: JellyfinLibrary
    let chrome: BrowserChrome
    let state: MusicPanelState

    private func showAlbum(_ album: JellyfinNode) {
        guard album === library.musicAlbum else { return }
        state.showQueue(false)
        state.showDetail(false)
        chrome.local = false
        if chrome.selected != .library { chrome.select(.library) }
        library.selection = nil
        library.openAlbum(album)
    }

    var body: some View {
        GeometryReader { space in
            if let album = library.musicAlbum, let track = library.musicTrack {
                let showCover = state.detail && (!state.queue || space.size.width >= 700)
                VStack(spacing: 0) {
                    if state.detail || state.queue {
                        HStack(spacing: 0) {
                            if showCover {
                                NowPlayingArt(library: library, album: album, track: track) { showAlbum(album) }
                            } else if !state.detail && space.size.width >= 700 {
                                Color.black.opacity(0.20).onTapGesture { state.showQueue(false) }.accessibilityHidden(true)
                            }
                            if state.queue {
                                MusicQueueView(library: library, album: album, track: track,
                                               close: { state.showQueue(false) }, save: chrome.isPrivate ? nil : chrome.saveQueue)
                                    .frame(width: space.size.width < 700 ? space.size.width : min(422, space.size.width * 0.43))
                            }
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .clipped()
                    }
                    if let message = library.musicBreak {
                        MusicBreak(library: library, message: message, width: space.size.width)
                            .frame(height: BrowserMusic.breakHeight)
                    }
                    MusicTransport(library: library, chrome: chrome, album: album, track: track,
                                   width: space.size.width, detailVisible: showCover,
                                   showingQueue: Binding(get: { state.queue }, set: state.showQueue)) {
                        if showCover { showAlbum(album) }
                        else {
                            if space.size.width < 700 { state.showQueue(false) }
                            state.showDetail(true)
                        }
                    }
                    .frame(height: BrowserMusic.height)
                    .background(PaletteRole.surface.swiftUI)
                }
            }
        }
        .buttonStyle(.plain)
        .foregroundStyle(PaletteRole.text.swiftUI)
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self) { state.report($0) }
    }
}

private struct NowPlayingArt: View {
    let library: JellyfinLibrary
    let album: JellyfinNode
    let track: JellyfinNode
    let revealAlbum: () -> Void

    var body: some View {
        GeometryReader { space in
            let compact = space.size.height < 285
            let side = max(0, min(460, space.size.width * 0.79, space.size.height - 157))
            VStack(spacing: compact ? 5 : 10) {
                if !compact {
                    MusicArt(library: library, album: album)
                        .frame(width: side, height: side)
                        .shadow(color: .black.opacity(0.23), radius: 20, y: 10)
                        .padding(.bottom, 8)
                }
                Text(track.title).font(.system(size: compact ? 19 : 32, weight: .bold))
                    .lineLimit(1).minimumScaleFactor(0.65).help(track.title)
                if let artist = track.musicArtist ?? album.musicArtist, space.size.height > 95 {
                    Text(artist).font(.title3).foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
                HistoryButton("music.showAlbum", action: revealAlbum) {
                    HStack(spacing: 6) {
                        Text(album.title)
                        Image(systemName: "chevron.right").font(.caption)
                    }.foregroundStyle(PaletteRole.link.swiftUI)
                }
                .accessibilityLabel("Show album " + album.title)
            }
            .lineLimit(1).padding(.horizontal, 24)
            .frame(width: space.size.width, height: space.size.height)
            .background(RadialGradient(colors: [PaletteRole.surfaceRaised.swiftUI, PaletteRole.canvas.swiftUI],
                                       center: .center, startRadius: 0, endRadius: max(1, space.size.height * 0.82)))
        }
    }
}
