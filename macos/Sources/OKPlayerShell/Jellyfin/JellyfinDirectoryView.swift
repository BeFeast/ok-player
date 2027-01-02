import SwiftUI

extension JellyfinNode {
    var canOpenInDirectory: Bool {
        folder || video != nil || playableTrack || (kind == "Photo" && artwork == true)
    }

    var symbol: String {
        switch collection?.lowercased() {
        case "music": return "music.note.list"
        case "movies": return "film"
        case "tvshows": return "tv"
        case "musicvideos": return "music.note.tv"
        case "photos", "homevideos": return "photo.on.rectangle"
        case "books": return "books.vertical"
        case "playlists": return "list.bullet.rectangle"
        default: break
        }
        switch kind {
        case "MusicArtist": return "music.mic"
        case "MusicAlbum": return "opticaldisc"
        case "Audio", "AudioBook": return "music.note"
        case "Episode", "Series", "Season": return "tv"
        case "Movie", "Video": return "film"
        case "Photo", "PhotoAlbum": return "photo"
        default: return folder ? "folder" : "doc"
        }
    }
}

extension View {
    /// Put the saved row exactly at the top when a list is built again, as on Back.
    /// `scrollPosition` alone can leave that row partly above the edge on some
    /// macOS versions. A list without a saved row opens as usual.
    func restoresTop(of anchor: String?, with proxy: ScrollViewProxy) -> some View {
        onAppear {
            guard let anchor else { return }
            // The rows have their final places only after the first layout.
            DispatchQueue.main.async { proxy.scrollTo(anchor, anchor: .top) }
        }
    }
}

/// Camera timestamps describe the clock printed in the filename, not an instant
/// in the viewer's time zone. Only format complete, valid camera names.
struct DirectoryCaption {
    let title: String
    let detail: String?
    let original: String

    func matches(_ term: String) -> Bool {
        original.localizedCaseInsensitiveContains(term) || title.localizedCaseInsensitiveContains(term)
            || detail?.localizedCaseInsensitiveContains(term) == true
    }

    private static func formatter(_ pattern: String) -> DateFormatter {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = pattern
        return formatter
    }
    private static let timestamp = formatter("yyyyMMddHHmmss")
    private static let displayed = formatter("d MMM yyyy  ·  HH:mm:ss")

    init(_ node: JellyfinNode) {
        original = node.title
        let name = node.title
        if node.kind == "Video", name.hasPrefix("DJI_") {
            let filename = name as NSString
            let stem = ["mp4", "mov", "m4v"].contains(filename.pathExtension.lowercased())
                ? filename.deletingPathExtension : name
            let parts = stem.split(separator: "_", maxSplits: 4, omittingEmptySubsequences: false)
            if parts.count >= 4, parts[1].count == 14, parts[2].count == 4,
               parts[2].allSatisfy({ $0.isASCII && $0.isNumber }), parts[3] == "D",
               let date = Self.timestamp.date(from: String(parts[1])),
               Self.timestamp.string(from: date) == parts[1] {
                title = Self.displayed.string(from: date)
                let labels = parts.dropFirst(4).flatMap { $0.split(separator: "_") }.map { word in
                    ["yt", "4k", "8k", "hd"].contains(word.lowercased()) ? word.uppercased() : String(word)
                }
                detail = (["DJI " + String(parts[2])] + labels).joined(separator: " · ")
                return
            }
        }
        title = name
        if let video = node.video {
            detail = video.caption
        } else {
            detail = node.artists?.joined(separator: ", ") ?? node.year.map { String($0) }
        }
    }
}

enum DirectoryLayout {
    case tracks, posters, albums, landscape

    init(_ entries: [JellyfinNode]) {
        if !entries.isEmpty && entries.allSatisfy({ !$0.folder && ($0.kind == "Audio" || $0.kind == "AudioBook") }) {
            self = .tracks
        } else if entries.allSatisfy({ ["Movie", "Series", "Season"].contains($0.kind) }) {
            self = .posters
        } else if entries.allSatisfy({ ["MusicAlbum", "MusicArtist"].contains($0.kind) }) {
            self = .albums
        } else {
            self = .landscape
        }
    }
}

struct JellyfinDirectoryView: View {
    let library: JellyfinLibrary
    @Bindable var page: JellyfinDirectory
    let width: CGFloat
    let playingInCorner: Bool
    var playlists: SavedPlaylistsModel? = nil
    var actions = CinemaActions(show: { _ in }, open: { _ in }, play: { _ in })
    /// Puts a row on the screen when none of these is there.
    var settle: ([CinemaRow]) -> Void = { _ in }

    /// Private Session has no playlists, and a folder of folders has nothing to add until a search
    /// finds something.
    private var canPick: Bool {
        guard let playlists, !playlists.isPrivate, library.playlistProfile != nil else { return false }
        return page.picking || page.currentFound?.rows.isEmpty == false || page.entries.contains { $0.video != nil }
    }

    /// A search below this folder is wanted, and which one. Nil when there is none to send.
    private struct Wanted: Hashable { let term: String }
    private var wanted: Wanted? {
        guard page.term.count > 1, page.currentFound == nil, library.findsBelow(page) else { return nil }
        return Wanted(term: page.term)
    }

    var body: some View {
        let layout = DirectoryLayout(page.entries)
        let term = page.term
        let items = page.shown
        let shelves = layout == .tracks ? [] : CinemaShelves.list(library, page: page, entries: items)
        let rows = shelves.flatMap(\.rows)
        VStack(alignment: .leading, spacing: 10) {
            heading.padding(.horizontal, layout == .tracks ? 0 : 8)
            ScrollViewReader { proxy in
                ScrollView {
                    if layout == .tracks {
                        LazyVStack(spacing: 0) {
                            ForEach(items) { node in
                                MusicTrackRow(library: library, album: page.node, track: node,
                                              numbered: page.node.kind != "Playlist")
                                    .buttonStyle(.plain)
                                    .id(node.id)
                                    .onAppear { loadAfter(node, in: items) }
                            }
                        }
                        .scrollTargetLayout()
                        .background(WindowDragBackground())
                    } else {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(shelves) { shelf in
                                ForEach(shelf.rows) { row in
                                    CinemaShelfStart(shelf: shelf, row: row) {
                                        CinemaRowView(library: library, row: row, actions: actions,
                                                      copies: row.node.flatMap(\.video).map { page.files(of: $0).count } ?? 1,
                                                      pick: pick(row, among: rows))
                                            .contextMenu { pick(row, among: rows).menu }
                                    }
                                        .id(row.id)
                                        .onAppear { if let node = row.node { loadAfter(node, in: items) } }
                                }
                            }
                        }
                        .scrollTargetLayout()
                        .background(WindowDragBackground())
                    }
                    status(empty: items.isEmpty)
                        .padding(.bottom, playingInCorner ? min(180, width * 0.36 * 9 / 16) + 56 : 20)
                }
                .scrollPosition(id: term.isEmpty ? $page.anchor : $page.filteredAnchor, anchor: .top)
                .restoresTop(of: term.isEmpty ? page.anchor : page.filteredAnchor, with: proxy)
                .historyBounds("directory.list")
                .onChange(of: term.isEmpty) { _, restored in
                    if restored, let anchor = page.anchor {
                        proxy.scrollTo(anchor, anchor: .top)
                    }
                }
                .cinemaKeys(rows, library: library, actions: actions)
                .onChange(of: rows.first?.id, initial: true) { _, _ in settle(rows) }
                .task(id: term.isEmpty && !shelved ? nil : page.nextOffset) {
                    // Matching rows on later pages may have no visible predecessor, and a shelf needs them all.
                    if !term.isEmpty || shelved, page.error == nil, page.nextOffset != nil { library.loadMore(page) }
                }
                .task(id: wanted) {
                    // The viewer is still typing until this long after the text changed last.
                    guard wanted != nil, (try? await Task.sleep(for: .milliseconds(300))) != nil else { return }
                    library.find(in: page)
                }
            }
        }
        .padding(.horizontal, layout == .tracks ? (width < 665 ? 14 : 24) : 16).padding(.top, 6)
        .onChange(of: library.playlistProfile) { _, _ in page.stopPicking() }
    }

    private var shelved: Bool { library.cinema.byLength && CinemaOrder.hasShelves(library, page) }

    private func pick(_ row: CinemaRow, among rows: [CinemaRow]) -> PlaylistPickCard {
        PlaylistPickCard(selection: canPick ? page.playlistSelection : nil, row: row.node.flatMap(page.playlistPick),
                         rows: { rows.compactMap(\.node).compactMap(page.playlistPick) })
    }

    private var heading: some View {
        VStack(alignment: .leading, spacing: 8) {
            titleRow
            if picksBelow || filters {
                HStack(spacing: width < 500 ? 8 : 14) {
                    if picksBelow { pickControls }
                    if filters { filterField }
                    Spacer(minLength: 0)
                }
            }
            if let message = library.musicError, page.entries.contains(where: \.playableTrack) {
                Label(message, systemImage: "exclamationmark.circle")
                    .foregroundStyle(PaletteRole.danger.swiftUI).lineLimit(2).help(message)
            }
        }
    }

    @ViewBuilder private var pickControls: some View {
        if let playlists {
            PlaylistVideoControls(selection: page.playlistSelection, playlists: playlists, width: width,
                                  prefix: "directory", jellyfin: true) { playlists.add(page, $0) }
        }
    }

    /// A short list needs a filter too when there are folders to look into.
    private var filters: Bool {
        page.entries.count > 6 || !page.filter.isEmpty
            || (library.findsBelow(page) && page.entries.contains(where: \.folder))
    }

    private var filterField: some View {
        let size = picksBelow ? min(width * 0.4, 216) : min(width, 260)
        return HStack(spacing: 6) {
            Image(systemName: "line.3.horizontal.decrease").foregroundStyle(PaletteRole.textMuted.swiftUI)
            TextField("Filter this folder", text: $page.filter).textFieldStyle(.plain)
                .browserFindTarget(.jellyfin)
            if !page.filter.isEmpty {
                Button { page.filter = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain).accessibilityLabel("Clear folder filter")
            }
        }
        .padding(.horizontal, 10).frame(minWidth: picksBelow ? 80 : 110, maxWidth: size).frame(height: 31)
        .background(PaletteRole.text.swiftUI.opacity(0.08), in: RoundedRectangle(cornerRadius: 4))
        .historyBounds("directory.filter")
    }

    /// In a narrow window the controls of the choice would push the name of the folder out
    /// of its row, so they have a row of their own.
    private var picksBelow: Bool { page.picking && canPick && width < 980 }

    private var titleRow: some View {
        HStack(alignment: .center, spacing: width < 500 ? 6 : 14) {
            VStack(alignment: .leading, spacing: 4) {
                if library.folders.count > 1 {
                    Text(library.folders.dropLast().map(\.node.title).joined(separator: "  ›  "))
                        .font(.system(size: 13, weight: .medium)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                        .lineLimit(1).truncationMode(.head)
                        // The name below goes before the filter, and this does not.
                        .frame(maxWidth: max(120, width - 600), alignment: .leading)
                }
                Text(page.node.title).font(.system(size: width < 665 ? 22 : 28, weight: .semibold))
                    .tracking(-0.5).lineLimit(1).help(page.node.title)
                    .historyBounds("directory.title")
            }
            .layoutPriority(1)
            if library.folders.count == 1 {
                JellyfinFavoriteButton(navigator: library.navigator, item: page.node, prefix: "directory.favorite:")
            }
            Spacer(minLength: 0).layoutPriority(-1)
            if page.entries.contains(where: \.playableTrack) {
                if library.musicLoading {
                    ProgressView().controlSize(.small).accessibilityLabel("Opening music")
                }
                HistoryButton("directory.play", action: { library.playTracks(in: page, from: nil) }) {
                    Label("Play", systemImage: "play.fill").font(.system(size: 14, weight: .semibold))
                        .lineLimit(1).fixedSize().padding(.horizontal, 12).frame(height: 31)
                        .foregroundStyle(PaletteRole.onAccent.swiftUI)
                        .background(PaletteRole.accent.swiftUI, in: RoundedRectangle(cornerRadius: 9))
                }
                .buttonStyle(.plain).disabled(library.musicLoading)
                .accessibilityLabel("Play " + page.node.title).help("Play from the first song")
            }
            let picking = page.picking && canPick
            if canPick, !picksBelow { pickControls }
            if !picking {
                CinemaOrder(library: library, page: page)
                JellyfinLibrarySortPicker(library: library, page: page, compact: width < 665)
            }
        }
    }

    private func loadAfter(_ node: JellyfinNode, in items: [JellyfinNode]) {
        if items.last === node, page.error == nil { library.loadMore(page) }
    }

    private func status(empty: Bool) -> some View {
        VStack(spacing: 8) {
            if page.reloadFolder, let offset = page.missingPages.keys.min() {
                Text("Some items could not be checked.").foregroundStyle(PaletteRole.danger.swiftUI)
                Button("Reload Folder") { library.loadMore(page, retry: offset) }
                    .disabled(page.loading || library.musicSession.uses(page.node))
            } else {
                ForEach(page.missingPages.keys.sorted(), id: \.self) { offset in
                    Text(page.missingPages[offset] ?? "").foregroundStyle(PaletteRole.danger.swiftUI)
                    Button("Try Again from Item \(offset + 1)") { library.loadMore(page, retry: offset) }
                        .disabled(page.loading)
                }
            }
            if page.loading || wanted != nil || page.currentFound?.searching == true {
                ProgressView().controlSize(.small).padding()
            } else if let error = page.error {
                Text(error).foregroundStyle(PaletteRole.danger.swiftUI).padding(.top, 14)
                Button("Try Again") { library.loadMore(page) }.padding()
            } else if let error = page.currentFound?.error {
                Text(error).foregroundStyle(PaletteRole.danger.swiftUI).padding(.top, 14)
                HistoryButton("directory.findAgain", action: { library.find(in: page, again: true) }) {
                    Text("Try Again")
                }.padding()
            } else if page.nextOffset != nil {
                Button("Load More") { library.loadMore(page) }.padding()
            } else if empty && page.missingPages.isEmpty {
                if page.entries.isEmpty {
                    ContentUnavailableView("This folder is empty", systemImage: "folder")
                        .historyBounds("directory.empty")
                } else {
                    ContentUnavailableView {
                        Label("No matching items", systemImage: "magnifyingglass")
                    } description: {
                        Text("Try a different title or clear the filter.")
                    } actions: {
                        HistoryButton("directory.clearFilter", action: { page.filter = "" }) {
                            Text("Clear Filter")
                        }
                    }
                }
            }
        }
    }
}
