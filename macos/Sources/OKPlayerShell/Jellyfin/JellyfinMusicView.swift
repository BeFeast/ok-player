import SwiftUI

struct JellyfinMusicLayout {
    let width: CGFloat
    let hasAlbum: Bool

    var split: Bool { hasAlbum && width >= 630 }
    var hideGrid: Bool { hasAlbum && !split }
    var gridWidth: CGFloat { split ? (width * 0.42).rounded() : width }
    var detailWidth: CGFloat { hasAlbum ? width - (split ? gridWidth : 0) : 0 }
    var inset: CGFloat { split || width < 665 ? 16 : min(34, width * 0.026) }
    var gap: CGFloat { split || width < 665 ? 14 : 21 }
    var columns: Int {
        let minimum: CGFloat = split ? 143 : (width >= 940 ? 176 : 145)
        let count = Int((gridWidth - 2 * inset + gap) / (minimum + gap))
        return max(gridWidth >= 250 ? 2 : 1, count)
    }
}

/// Keep the collection mounted when a narrow window gives the album its full width.
/// Navigation and the playing album are independent, including while a page loads.
struct JellyfinMusicView: View {
    let library: JellyfinLibrary
    @Bindable var page: JellyfinDirectory
    let width: CGFloat
    let playingInCorner: Bool

    private var album: JellyfinDirectory? { library.folders.count > 1 ? library.directory : nil }

    var body: some View {
        let layout = JellyfinMusicLayout(width: width, hasAlbum: album != nil)
        VStack(spacing: 0) {
            ZStack(alignment: .leading) {
                MusicGrid(library: library, page: page, selection: album?.node.id, layout: layout, search: $page.filter)
                    .frame(width: layout.gridWidth)
                    .opacity(layout.hideGrid ? 0 : 1)
                    .disabled(layout.hideGrid).allowsHitTesting(!layout.hideGrid)
                    .accessibilityHidden(layout.hideGrid)
                if let album {
                    MusicAlbumView(library: library, album: album, width: layout.detailWidth, split: layout.split)
                        .id(ObjectIdentifier(album))
                        .frame(width: layout.detailWidth)
                        .frame(maxWidth: .infinity, alignment: .trailing)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
            if let message = library.musicError {
                Label(message, systemImage: "exclamationmark.circle")
                    .foregroundStyle(PaletteRole.danger.swiftUI)
                    .lineLimit(2).help(message).padding(.horizontal, 14).padding(.vertical, 6)
            }
        }
        .padding(.bottom, playingInCorner ? min(180, width * 0.36 * 9 / 16) + 56 : 0)
        .foregroundStyle(PaletteRole.text.swiftUI)
        .buttonStyle(.plain)
        .onChange(of: album?.node.id) { _, _ in
            if let selected = album?.node, !selected.matchesMusicSearch(page.filter) { page.filter = "" }
        }
    }
}

/// The name of a music library, its two looks, its order and its search.
struct MusicHeading: View {
    let library: JellyfinLibrary
    @Bindable var page: JellyfinDirectory
    let width: CGFloat

    var body: some View {
        let inset: CGFloat = width < 665 ? 16 : min(34, width * 0.026)
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                Text(page.node.title).font(.system(size: width < 665 ? 22 : 28, weight: .semibold))
                    .tracking(-0.5).lineLimit(1).help(page.node.title)
                JellyfinFavoriteButton(navigator: library.navigator, item: page.node)
                Spacer(minLength: 0)
                if library.musicLoading {
                    ProgressView().controlSize(.small).accessibilityLabel("Opening music")
                }
                MusicLooks(cinema: library.cinema)
            }
            HStack(spacing: 12) {
                CinemaOrder(library: library, page: page)
                JellyfinLibrarySortPicker(library: library, page: page, compact: width < 420)
                Spacer(minLength: 0)
                searchField.frame(minWidth: 90, maxWidth: 235)
            }
        }
        .padding(.top, 6).padding(.bottom, 10).padding(.horizontal, inset)
        .background(WindowDragBackground())
    }

    private var searchField: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass").foregroundStyle(PaletteRole.textMuted.swiftUI)
            TextField("Search albums and artists", text: $page.filter).textFieldStyle(.plain)
                .browserFindTarget(.jellyfin)
                .accessibilityLabel("Search albums and artists")
            if !page.filter.isEmpty {
                Button { page.filter = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .accessibilityLabel("Clear music search")
            }
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 10).frame(height: 30)
        .background(PaletteRole.text.swiftUI.opacity(0.08), in: RoundedRectangle(cornerRadius: 4))
        .historyBounds("music.search")
    }
}

/// Cinema or Collection, one click apart. The choice stays.
struct MusicLooks: View {
    let cinema: CinemaModel

    var body: some View {
        HStack(spacing: 2) {
            ForEach(MusicLook.allCases, id: \.self) { look in
                let active = cinema.music == look
                HistoryButton("music.look:" + look.rawValue, action: { cinema.music = look }) {
                    Text(look.label).font(.system(size: 13, weight: active ? .semibold : .regular))
                        .foregroundStyle((active ? PaletteRole.text : .textMuted).swiftUI)
                        .padding(.horizontal, 9).frame(height: 26)
                        .background(PaletteRole.text.swiftUI.opacity(active ? 0.13 : 0), in: RoundedRectangle(cornerRadius: 4))
                        .contentShape(Rectangle())
                }
                .accessibilityAddTraits(active ? .isSelected : [])
            }
        }
        .buttonStyle(.plain).fixedSize()
        .accessibilityElement(children: .contain).accessibilityLabel("Look of the music library")
    }
}

private struct MusicGrid: View {
    let library: JellyfinLibrary
    @Bindable var page: JellyfinDirectory
    let selection: String?
    let layout: JellyfinMusicLayout
    @Binding var search: String

    var body: some View {
        let columns = Array(repeating: GridItem(.flexible(minimum: 0), spacing: layout.gap,
                                                 alignment: .top), count: layout.columns)
        let filtering = !search.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let found = filtering ? page.entries.filter { $0.matchesMusicSearch(search) } : page.entries
        let items = CinemaShelves.list(library, page: page, entries: found).flatMap(\.rows).compactMap(\.node)
        // The title, search and order stay in place while the albums scroll.
        VStack(spacing: 0) {
            MusicHeading(library: library, page: page, width: layout.gridWidth)
            albums(items: items, columns: columns, filtering: filtering)
        }
        .background(WindowDragBackground())
        .overlay(alignment: .trailing) {
            if layout.split { Rectangle().fill(PaletteRole.text.swiftUI.opacity(0.12)).frame(width: 1) }
        }
    }

    private func albums(items: [JellyfinNode], columns: [GridItem], filtering: Bool) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVGrid(columns: columns, spacing: layout.split ? 16 : 20) {
                    ForEach(items) { node in
                        MusicTile(library: library, album: node, selected: selection == node.id,
                                  compact: layout.gridWidth < 360)
                            .id(node.id)
                            .onAppear {
                                if items.last === node, page.error == nil { library.loadMore(page) }
                            }
                    }
                }
                .scrollTargetLayout()
                .padding(.horizontal, layout.inset)
                .background(WindowDragBackground())
                if filtering && items.isEmpty && page.error == nil && page.nextOffset == nil {
                    Text("No matching albums or artists").foregroundStyle(PaletteRole.textMuted.swiftUI).padding()
                } else {
                    MusicPageStatus(library: library, page: page, empty: "No albums in this library")
                }
            }
            .scrollPosition(id: $page.anchor, anchor: .top)
            .restoresTop(of: page.anchor, with: proxy)
            .task(id: filtering || library.cinema.byLength ? page.nextOffset : nil) {
                // A filtered page may contain no visible cells to request the next page, and an order by
                // length needs them all.
                if filtering || library.cinema.byLength, page.error == nil, page.nextOffset != nil {
                    library.loadMore(page)
                }
            }
            .onChange(of: selection) { previous, current in
                // A column change can move the selected tile by several screens.
                // Scroll the minimum distance needed to reveal it after reflow.
                if let id = current ?? previous { proxy.scrollTo(id) }
            }
            .onChange(of: layout.columns) { _, _ in
                if let selection { proxy.scrollTo(selection) }
            }
        }
    }
}

private struct MusicTile: View {
    let library: JellyfinLibrary
    let album: JellyfinNode
    let selected: Bool
    let compact: Bool
    @State private var hovering = false
    @Environment(\.accessibilityReduceMotion) private var still

    var body: some View {
        let current = library.musicAlbum?.id == album.id && library.musicTrack != nil
        let active = current && !library.musicPaused
        let caption = [album.musicArtist, album.year.map { String($0) }].compactMap { $0 }.joined(separator: " · ")
        HistoryButton("entry:" + album.id, owner: album, action: { library.openAlbum(album) }) {
            VStack(alignment: .leading, spacing: 8) {
                MusicEdition(library: library, album: album)
                    .overlay {
                        if selected {
                            RoundedRectangle(cornerRadius: 8).stroke(PaletteRole.link.swiftUI, lineWidth: 2).padding(-3)
                        }
                    }
                    .offset(y: (selected || hovering) && !still ? -4 : 0)
                    .animation(still ? nil : .timingCurve(0.22, 1, 0.36, 1, duration: 0.3), value: selected || hovering)
                VStack(alignment: .leading, spacing: 3) {
                    Text(album.title).font(.system(size: compact ? 15 : 16, weight: .semibold))
                        .foregroundStyle(selected ? PaletteRole.link.swiftUI : PaletteRole.text.swiftUI)
                    Text(caption).font(.system(size: 13)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
                .lineLimit(1).frame(height: 40, alignment: .topLeading)
            }
            .contentShape(Rectangle())
        }
        .accessibilityLabel(["Open " + album.title, caption].filter { !$0.isEmpty }.joined(separator: ", "))
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help([album.title, caption].filter { !$0.isEmpty }.joined(separator: "\n"))
        .overlay(alignment: .bottomTrailing) {
            // Sibling controls keep Play from also opening the detail pane.
            HistoryButton("music.play:" + album.id, action: {
                if current { library.toggleMusic() } else { library.playMusic(album, from: nil) }
            }) {
                Image(systemName: active ? "pause.fill" : "play.fill")
                    .font(.system(size: compact ? 13 : 15, weight: .bold))
                    .foregroundStyle(current || hovering ? PaletteRole.onAccent.swiftUI : .white)
                    .frame(width: compact ? 31 : 36, height: compact ? 31 : 36)
                    .background(current || hovering ? PaletteRole.accent.swiftUI : Color.black.opacity(0.72), in: Circle())
                    .overlay(Circle().stroke(.white.opacity(0.82), lineWidth: 1))
                    .shadow(color: .black.opacity(0.26), radius: 3, y: 2).contentShape(Circle())
            }
            .accessibilityLabel((active ? "Pause " : "Play ") + album.title)
            .help((active ? "Pause " : "Play ") + album.title)
            .padding(.trailing, 8 + MusicEdition.spine(album.duration)).padding(.bottom, 56)
        }
        .onHover { hovering = $0 }
    }
}

extension JellyfinNode {
    var musicArtist: String? {
        guard let artists, !artists.isEmpty else { return nil }
        return artists.joined(separator: ", ")
    }

    func matchesMusicSearch(_ search: String) -> Bool {
        let term = search.trimmingCharacters(in: .whitespacesAndNewlines)
        return term.isEmpty || title.localizedStandardContains(term) ||
            artists?.contains { $0.localizedStandardContains(term) } == true
    }
}

/// An album as a thing on a shelf: its cover, and a spine as thick as the album is long.
struct MusicEdition: View {
    let library: JellyfinLibrary
    let album: JellyfinNode
    var labelled = false

    static func spine(_ seconds: Double?) -> CGFloat {
        guard let seconds, seconds > 0 else { return 8 }
        return (6 + min(16, max(2, CGFloat(seconds / 60) * 0.19))).rounded()
    }

    var body: some View {
        let width = Self.spine(album.duration) + (labelled ? 6 : 0)
        let light = library.cinema.covers[album.id] ?? CinemaLight.dim
        HStack(spacing: 0) {
            MusicArt(library: library, album: album, corner: 0)
            Rectangle().fill(light.spine).frame(width: width)
                .overlay(alignment: .leading) { Rectangle().fill(.white.opacity(0.22)).frame(width: 1) }
                .overlay {
                    if labelled, let text = album.duration.flatMap(CinemaText.span) {
                        Text(text).font(.system(size: 10, weight: .medium)).monospacedDigit().foregroundStyle(.white)
                            .fixedSize().rotationEffect(.degrees(-90))
                    }
                }
        }
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(PaletteRole.text.swiftUI.opacity(0.14), lineWidth: 0.75))
        .help(album.duration.flatMap(CinemaText.span) ?? "")
    }
}

struct MusicArt: View {
    let library: JellyfinLibrary
    let album: JellyfinNode
    var small = false
    var active = true
    var corner: CGFloat? = nil

    var body: some View {
        let mask = RoundedRectangle(cornerRadius: corner ?? (small ? 6 : 10), style: .continuous)
        mask.fill(PaletteRole.surfaceRaised.swiftUI.gradient)
            .aspectRatio(1, contentMode: .fit)
            .overlay {
                if let image = library.posters[album.id] {
                    Image(nsImage: image).resizable().scaledToFill()
                } else {
                    Image(systemName: "music.note").font(small ? .title3 : .largeTitle)
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
            }
            .clipShape(mask)
            .overlay(mask.strokeBorder(PaletteRole.border.swiftUI.opacity(0.22), lineWidth: 0.75))
            .shadow(color: .black.opacity(corner == 0 ? 0 : 0.16), radius: small ? 2 : 6, y: small ? 1 : 4)
            .jellyfinPoster(library, id: album.id, tag: album.artworkTag, artwork: album.artwork == true, active: active) {
                library.albumAppeared(album)
            }
            .accessibilityHidden(true)
    }
}

struct MusicPageStatus: View {
    let library: JellyfinLibrary
    let page: JellyfinDirectory
    let empty: String

    var body: some View {
        VStack(spacing: 8) {
            if page.loading {
                ProgressView().controlSize(.small)
            } else if let error = page.error {
                Text(error).foregroundStyle(PaletteRole.danger.swiftUI)
                Button("Try Again") { library.loadMore(page) }.buttonStyle(.bordered)
            } else if page.nextOffset != nil {
                Button("Load More") { library.loadMore(page) }.buttonStyle(.bordered)
            } else if page.entries.isEmpty {
                Text(empty).foregroundStyle(PaletteRole.textMuted.swiftUI)
            }
        }
        .padding(14)
    }
}

private struct MusicAlbumView: View {
    let library: JellyfinLibrary
    @Bindable var album: JellyfinDirectory
    let width: CGFloat
    let split: Bool

    private var caption: String {
        let complete = album.nextOffset == nil && album.error == nil && !album.entries.isEmpty
        var fields = [String]()
        if let year = album.node.year { fields.append(String(year)) }
        if complete {
            fields.append(album.entries.count == 1 ? "1 song" : "\(album.entries.count) songs")
        }
        var seconds = album.node.duration
        if seconds == nil, complete, album.entries.allSatisfy({ $0.duration != nil }) {
            seconds = album.entries.reduce(0) { $0 + ($1.duration ?? 0) }
        }
        if let seconds, seconds.isFinite, seconds > 0 {
            fields.append("\(max(1, (seconds / 60).rounded()).formatted()) min")
        }
        return fields.joined(separator: " · ")
    }

    var body: some View {
        let common = MediaFact.common(album.entries)
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                header
                VStack(alignment: .leading, spacing: 16) {
                    if !common.isEmpty { CinemaFacts(facts: common) }
                    if let text = album.node.overview, !text.isEmpty {
                        Text(text).font(.system(size: 14)).lineSpacing(3).textSelection(.enabled)
                            .foregroundStyle(PaletteRole.text.swiftUI.opacity(0.78))
                    }
                }
                .padding(.horizontal, width < 440 ? 14 : 22).padding(.bottom, 14)
                MusicSongs(library: library, album: album, common: common)
                    .padding(.horizontal, width < 440 ? 10 : 18)
            }
            .background(WindowDragBackground())
        }
        .scrollPosition(id: $album.anchor, anchor: .top)
    }

    private var header: some View {
        let side = min(210, max(72, width * 0.34))
        return VStack(alignment: .leading, spacing: 16) {
            if !split {
                HistoryButton("music.back", action: library.backToParent) {
                    Label("Albums", systemImage: "chevron.left").font(.system(size: 14, weight: .medium))
                }.keyboardShortcut(.cancelAction).help("Back to albums  Esc")
            }
            HStack(spacing: width < 460 ? 14 : 20) {
                MusicEdition(library: library, album: album.node, labelled: true)
                    .frame(width: side + MusicEdition.spine(album.node.duration) + 6)
                VStack(alignment: .leading, spacing: 6) {
                    Text(album.node.title).font(.system(size: min(38, max(22, width * 0.058)), weight: .bold))
                        .tracking(-0.65).lineLimit(2).minimumScaleFactor(0.76).help(album.node.title)
                    if let artist = album.node.musicArtist {
                        Text(artist).font(.system(size: width < 440 ? 16 : 18, weight: .medium))
                            .lineLimit(2).help(artist)
                    }
                    Text(caption).font(.system(size: 13)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                        .lineLimit(2)
                    HistoryButton("music.album:" + album.node.id, action: { library.playMusic(album.node, from: nil) }) {
                        Label("Play album", systemImage: "play.fill").font(.system(size: 14, weight: .semibold))
                            .lineLimit(1).padding(.horizontal, 14).frame(height: 34)
                            .foregroundStyle(PaletteRole.onAccent.swiftUI)
                            .background(PaletteRole.accent.swiftUI, in: RoundedRectangle(cornerRadius: 4))
                    }
                    .padding(.top, 6)
                    .disabled(album.entries.isEmpty && !album.loading && album.nextOffset == nil)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(.horizontal, width < 440 ? 14 : 22).padding(.top, split ? 22 : 12).padding(.bottom, 18)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
