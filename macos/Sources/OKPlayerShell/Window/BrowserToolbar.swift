import AppKit
import SwiftUI

/// Dark ink on a bright frame, or light ink on a dark one, would both need a
/// panel. One dark scrim under white controls reads over any frame.
enum VideoNavigation {
    static let scrim = NSColor.black.withAlphaComponent(0.6)
}

/// The window has one row on top: the traffic lights, the destinations, search
/// and one menu. Pages start under it, except Home, whose artwork runs to the
/// window's upper edge behind the row.
struct BrowserToolbar: View {
    static let height: CGFloat = 52
    /// Below this width the destinations fold into one menu.
    static let tabsWidth: CGFloat = 950

    let model: BrowserChrome
    @AppStorage(Riviera.key) private var themed = false
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast

    private var overVideo: Bool { model.destination == nil }
    private var ink: Color { overVideo ? .white : PaletteRole.text.swiftUI }
    private var solid: Bool { reduceTransparency || contrast == .increased }

    var body: some View {
        GeometryReader { space in
            let width = space.size.width
            // The return button, the Private chip and the pin take their room
            // from the destinations and the search field.
            let room = width - extras
            let wide = width >= Self.tabsWidth && room >= 750
            let tabs = wide && !model.nowPlaying
            // The smallest window holds every control only with tighter gaps.
            let gap: CGFloat = width < 500 && extras >= 188 ? 4 : 10
            HStack(spacing: gap) {
                if showsBack {
                    icon("Back", "chevron.left", model.back).historyBounds("browser.back")
                        .padding(.leading, model.fullscreen ? 0 : 8)
                }
                if tabs {
                    destinations(showsSources: width >= 1170 && room >= 1135).padding(.leading, showsBack ? 6 : 18)
                } else {
                    BrowserSourceMenu(chrome: model, selection: model.destination,
                                      collections: BrowserShortcut.allCases.flatMap(model.shortcutRoots),
                                      hasPlaylist: hasPlaylist, nowPlaying: model.nowPlaying, overVideo: overVideo)
                        .frame(width: model.nowPlaying || model.destination == .local ? 132 : 114, height: 30)
                        .historyBounds("browser.source")
                }
                Spacer(minLength: 0)
                if let library = model.library {
                    if let song = library.parkedMusicTrack {
                        returnButton(library, song: song, narrow: !wide)
                    } else if library.musicCanReturn && model.playing {
                        returnButton(library, song: nil, narrow: !wide)
                    }
                }
                if model.isPrivate && !overVideo { privateChip(titled: wide) }
                if showsPin {
                    icon("Disable Always on Top", "pin.fill", model.togglePin)
                        .historyBounds("browser.pin", action: model.togglePin)
                }
                HStack(spacing: gap) {
                    search(field: width >= 1070 && room >= 920)
                    menu
                    if overVideo { icon("Close Media", "xmark", model.close) }
                }
                .historyBounds("browser.actions")
            }
            .padding(.leading, model.fullscreen ? 18 : 84)
            .padding(.trailing, 18)
            .frame(width: space.size.width, height: space.size.height)
            .foregroundStyle(ink)
            .shadow(color: overVideo ? .black.opacity(0.55) : .clear, radius: 2, y: 0.5)
            .background(WindowDragBackground())
            .background { surface.allowsHitTesting(false) }
            .buttonStyle(.plain)
        }
    }

    private var showsBack: Bool {
        model.nowPlaying || overVideo || (model.destination == .playlists && model.saved.selection != nil)
    }

    /// A fullscreen window cannot float, so its pin would do nothing.
    private var showsPin: Bool { model.pinned && !model.fullscreen }

    private var extras: CGFloat {
        let returns = model.library.map { $0.parkedMusicTrack != nil || ($0.musicCanReturn && model.playing) } ?? false
        let menus = BrowserShortcut.allCases.filter { model.shortcutRoots($0).count > 1 }.count
        return (returns ? 150 : 0) + (model.isPrivate && !overVideo ? 100 : 0) + (showsPin ? 38 : 0) + 14 * CGFloat(menus)
    }

    private var hasPlaylist: Bool { model.playing || model.library?.musicTrack != nil }

    @ViewBuilder private var surface: some View {
        if overVideo {
            let scrim = Color(nsColor: VideoNavigation.scrim)
            if solid { Color.black }
            else {
                LinearGradient(stops: [.init(color: scrim, location: 0), .init(color: scrim, location: 0.65),
                                       .init(color: .clear, location: 1)], startPoint: .top, endPoint: .bottom)
            }
        } else if model.destination == .home && themed && model.heroShown && !model.nowPlaying {
            if model.heroScrolled {
                PaletteRole.surface.swiftUI
                    .overlay(alignment: .bottom) { PaletteRole.borderSubtle.swiftUI.frame(height: 1) }
            }
        } else if model.destination == .jellyfin, !model.nowPlaying, let library = model.library, library.user != nil {
            CinemaWalls(cinema: library.cinema)
        } else {
            PaletteRole.canvas.swiftUI
        }
    }

    // MARK: Destinations

    private func destinations(showsSources: Bool) -> some View {
        let root = model.destination == .jellyfin ? model.library?.folders.first?.node : nil
        let shortcuts = BrowserShortcut.allCases.map { ($0, model.shortcutRoots($0)) }.filter { !$0.1.isEmpty }
        let shortcut = shortcuts.first { item in item.1.contains { $0 === root } }?.0
        let library = model.selected == .library && shortcut == nil && model.destination != .youtube
        return HStack(spacing: 24) {
            tab("Home", id: "home", active: model.destination == .home) { model.navigate(to: .home) }
            tab("YouTube", id: "youtube", active: model.destination == .youtube) { model.navigate(to: .youtube) }
            ForEach(shortcuts, id: \.0) { kind, roots in
                collection(kind, roots: roots, active: shortcut == kind)
            }
            tab("History", id: "history", active: model.destination == .history) { model.navigate(to: .history) }
            if library && !showsSources {
                Menu { sources } label: { title("Library", active: true, menu: true) }
                    .menuStyle(.button).menuIndicator(.hidden).fixedSize()
                    .historyBounds("browser.library")
            } else {
                tab("Library", id: "library", active: library, action: model.openLibrarySection)
            }
            if library && showsSources {
                HStack(spacing: 16) {
                    Rectangle().fill(ink.opacity(0.22)).frame(width: 1, height: 16)
                    ForEach(BrowserChrome.librarySources, id: \.self) { source in
                        let active = model.destination == source
                        HistoryButton("browser.source." + source.rawValue, action: { model.navigate(to: source) }) {
                            Text(source.rawValue).font(.system(size: 13, weight: active ? .semibold : .regular))
                                .foregroundStyle(ink.opacity(active ? 1 : 0.72))
                                .frame(height: 30).contentShape(Rectangle())
                        }
                        .accessibilityAddTraits(active ? .isSelected : [])
                    }
                }
            }
        }
        .fixedSize()
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Browse")
    }

    @ViewBuilder private var sources: some View {
        ForEach(BrowserChrome.librarySources, id: \.self) { source in
            Toggle(isOn: Binding(get: { model.destination == source }, set: { _ in model.navigate(to: source) })) {
                Label(source.rawValue, systemImage: source.symbol)
            }
        }
    }

    private func title(_ text: String, active: Bool, menu: Bool = false) -> some View {
        HStack(spacing: 5) {
            Text(text).font(.system(size: 14, weight: active ? .semibold : .medium))
            if menu { Image(systemName: "chevron.down").font(.system(size: 9, weight: .bold)) }
        }
        .foregroundStyle(ink.opacity(active ? 1 : 0.8))
        .frame(height: 32)
        .overlay(alignment: .bottom) {
            if active { Capsule().fill(PaletteRole.accent.swiftUI).frame(height: 2) }
        }
        .contentShape(Rectangle())
    }

    private func tab(_ text: String, id: String, active: Bool, action: @escaping () -> Void) -> some View {
        HistoryButton("browser." + id, action: action) { title(text, active: active) }
            .accessibilityAddTraits(active ? .isSelected : [])
    }

    @ViewBuilder private func collection(_ kind: BrowserShortcut, roots: [JellyfinNode], active: Bool) -> some View {
        let name = kind.rawValue.capitalized
        if roots.count == 1, let root = roots.first {
            tab(name, id: kind.rawValue, active: active) { model.openLibrary(root) }.help(root.title)
        } else {
            Menu {
                ForEach(roots) { root in Button(root.title) { model.openLibrary(root) } }
            } label: { title(name, active: active, menu: true) }
                .menuStyle(.button).menuIndicator(.hidden).fixedSize()
                .accessibilityLabel(name + " libraries")
                .historyBounds("browser." + kind.rawValue)
        }
    }

    // MARK: Actions

    private var well: Color {
        overVideo ? .black.opacity(solid ? 1 : 0.35) : PaletteRole.surfaceRaised.swiftUI.opacity(solid ? 1 : 0.86)
    }

    private func search(field: Bool) -> some View {
        Button(action: model.find) {
            HStack(spacing: 7) {
                Image(systemName: "magnifyingglass").font(.system(size: 13, weight: .medium))
                if field {
                    Text("Search or paste a link").lineLimit(1)
                    Spacer(minLength: 0)
                    Text("⌘K").font(.system(size: 11, weight: .medium)).opacity(0.7)
                }
            }
            .font(.system(size: 13))
            .foregroundStyle(ink.opacity(field ? 0.72 : 1))
            .padding(.horizontal, field ? 10 : 0)
            .frame(width: field ? 236 : 30, height: 30)
            .background(well, in: RoundedRectangle(cornerRadius: field ? 9 : 15))
            .overlay(RoundedRectangle(cornerRadius: field ? 9 : 15).strokeBorder(ink.opacity(0.14), lineWidth: 0.5))
            .contentShape(Rectangle())
        }
        // PlayerWindow handles Command-K, also while the row is hidden.
        .accessibilityLabel("Search").help("Search  ⌘K")
        .historyBounds("browser.search", action: model.find)
        .popover(isPresented: Binding(get: { model.searching }, set: { if !$0 { model.dismissSearch() } })) {
            model.searchView
        }
    }

    private var menu: some View {
        Menu {
            Button("Open File…", systemImage: "folder", action: model.openFile)
            Button("Open URL…", systemImage: "link", action: model.openURL)
            Button("Open Playlist…", systemImage: "music.note.list", action: model.openPlaylist)
            Divider()
            if !overVideo { Button("Up Next", systemImage: "text.line.first.and.arrowtriangle.forward", action: model.queue) }
            Button("Show Current Playlist", systemImage: "list.bullet", action: model.fullQueue).disabled(!hasPlaylist)
            Divider()
            if !overVideo {
                Toggle("Private Session", isOn: Binding(get: { model.isPrivate }, set: { _ in model.privacy() }))
            }
            Toggle("Always on Top", isOn: Binding(get: { model.pinned }, set: { _ in model.togglePin() }))
                .disabled(model.fullscreen)
            Divider()
            Button("Settings…", systemImage: "gearshape", action: model.settings)
        } label: {
            Image(systemName: "ellipsis").font(.system(size: 14, weight: .semibold))
                .foregroundStyle(ink)
                .frame(width: 30, height: 30)
                .background(well, in: Circle())
                .overlay(Circle().strokeBorder(ink.opacity(0.14), lineWidth: 0.5))
                .contentShape(Circle())
        }
        .menuStyle(.button).menuIndicator(.hidden).fixedSize()
        .accessibilityLabel("More").help("More")
        .historyBounds("browser.menu")
        .popover(isPresented: Binding(get: { model.queueShown }, set: { model.queueShown = $0 })) {
            if let library = model.library { BrowserQueue(chrome: model, library: library) }
        }
    }

    private func privateChip(titled: Bool) -> some View {
        Button(action: model.privacy) {
            HStack(spacing: 6) {
                Image(systemName: "eye.slash.fill").font(.system(size: 12))
                if titled { Text("Private").font(.system(size: 13, weight: .medium)) }
            }
            .padding(.horizontal, 10).frame(height: 28)
            .background(PaletteRole.selected.swiftUI, in: Capsule())
            .contentShape(Capsule())
        }
        .accessibilityLabel("End Private Session").help("End Private Session")
        .historyBounds("browser.private", action: model.privacy)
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
                .foregroundStyle(PaletteRole.text.swiftUI)
                .background(PaletteRole.selected.swiftUI, in: RoundedRectangle(cornerRadius: 8))
        }.frame(maxWidth: narrow ? 120 : 260)
            .help("Resume " + title + " at " + time).accessibilityLabel("Resume " + title + " at " + time)
            .historyBounds("browser.return")
    }

    private func icon(_ title: String, _ symbol: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 14, weight: .medium))
                .frame(width: 28, height: 30).contentShape(Rectangle())
        }.accessibilityLabel(title).help(title)
    }
}
