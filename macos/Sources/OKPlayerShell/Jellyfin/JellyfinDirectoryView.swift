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

    var ratio: CGFloat {
        switch self {
        case .posters: return 2.0 / 3.0
        case .albums: return 1
        default: return 16.0 / 9.0
        }
    }

    func columns(width: CGFloat) -> [GridItem] {
        let compact = width < 665
        let minimum: CGFloat
        switch self {
        case .landscape: minimum = compact ? 176 : (width < 980 ? 205 : 248)
        case .posters: minimum = compact ? 130 : 162
        default: minimum = compact ? 146 : 180
        }
        return [GridItem(.adaptive(minimum: minimum), spacing: compact ? 14 : 20, alignment: .topLeading)]
    }
}

struct JellyfinDirectoryView: View {
    let library: JellyfinLibrary
    @Bindable var page: JellyfinDirectory
    let width: CGFloat
    let playingInCorner: Bool
    var playlists: SavedPlaylistsModel? = nil
    @State private var scopeChange: SavedPlaylist?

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
        VStack(alignment: .leading, spacing: 14) {
            heading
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
                        let columns = page.listMode ? [GridItem(.flexible())] : layout.columns(width: width)
                        LazyVGrid(columns: columns, alignment: .leading, spacing: page.listMode ? 0 : (width < 665 ? 16 : 24)) {
                            ForEach(items) { node in
                                DirectoryCard(library: library, page: page, node: node, ratio: layout.ratio,
                                              copies: node.video.map { page.files(of: $0).count } ?? 1,
                                              pick: canPick ? { pick(node, through: $0, in: items) } : nil)
                                    .id(node.id)
                                    .onAppear { loadAfter(node, in: items) }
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
                .task(id: term.isEmpty ? nil : page.nextOffset) {
                    // Matching cards on later pages may have no visible predecessor.
                    if !term.isEmpty, page.error == nil { library.loadMore(page) }
                }
                .task(id: wanted) {
                    // The viewer is still typing until this long after the text changed last.
                    guard wanted != nil, (try? await Task.sleep(for: .milliseconds(300))) != nil else { return }
                    library.find(in: page)
                }
            }
        }
        .padding(.horizontal, width < 665 ? 14 : 24).padding(.top, 6)
        .disabled(page.photo != nil)
        .accessibilityHidden(page.photo != nil)
        .alert("Change playlist visibility?", isPresented: Binding(
            get: { scopeChange != nil }, set: { if !$0 { scopeChange = nil } }
        ), presenting: scopeChange) { playlist in
            Button("Add Videos") { playlists?.add(page, playlist) }
            Button("Cancel", role: .cancel) {}
        } message: { playlist in
            Text(SavedPlaylist.jellyfinAdditionWarning(to: playlist) ?? "")
        }
        .overlay {
            if let photo = page.photo {
                VStack(spacing: 12) {
                    if let image = library.posters[photo.id] {
                        Image(nsImage: image).resizable().scaledToFit().accessibilityLabel(photo.title)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        Spacer()
                        Text("Preview unavailable")
                        Button("Try Again") { library.directoryArtworkAppeared(photo) }
                        Spacer()
                    }
                    Text(photo.title).lineLimit(1).truncationMode(.middle)
                }
                .padding(16).frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(PaletteRole.canvas.swiftUI)
                .overlay(alignment: .topTrailing) {
                    HistoryButton("photo.close", action: { page.photo = nil }) {
                        Image(systemName: "xmark.circle.fill").font(.title2)
                            .padding(8).background(.regularMaterial, in: Circle())
                    }.buttonStyle(.plain).accessibilityLabel("Close preview").padding(10)
                }
            }
        }
    }

    private var heading: some View {
        VStack(alignment: .leading, spacing: 8) {
            titleRow
            if picksBelow {
                HStack(spacing: width < 500 ? 6 : 14) {
                    pickControls
                    Spacer(minLength: 0)
                    if filters { filterField }
                }
            }
            if let message = library.musicError, page.entries.contains(where: \.playableTrack) {
                Label(message, systemImage: "exclamationmark.circle")
                    .foregroundStyle(PaletteRole.danger.swiftUI).lineLimit(2).help(message)
            }
        }
    }

    private func startPicking(_ node: JellyfinNode? = nil) {
        page.startPicking(node)
        // The menu lists the saved playlists, which are read only when needed.
        playlists?.reload()
    }

    private func pick(_ node: JellyfinNode, through: Bool, in items: [JellyfinNode]) {
        if page.picking { page.pick(node, through: through, in: items) } else { startPicking(node) }
    }

    @ViewBuilder private var pickControls: some View {
        if page.picking, let playlists {
            Text(page.picked.isEmpty ? "Select videos" : "\(page.picked.count) selected")
                .font(.system(size: 14, weight: .medium)).monospacedDigit().lineLimit(1).fixedSize()
                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                .accessibilityIdentifier("directory.picked")
            Menu {
                Button("New Playlist…") { playlists.add(page, nil) }
                if !playlists.copies.isEmpty {
                    Divider()
                    ForEach(playlists.copies) { playlist in
                        Button(playlist.label) {
                            if SavedPlaylist.jellyfinAdditionWarning(to: playlist) != nil { scopeChange = playlist }
                            else { playlists.add(page, playlist) }
                        }
                    }
                }
            } label: {
                if width < 500 { Image(systemName: "text.badge.plus") }
                else { Label("Add to Playlist", systemImage: "text.badge.plus") }
            }
            .menuStyle(.button).buttonStyle(.borderedProminent).fixedSize()
            .disabled(page.picked.isEmpty || playlists.busy)
            .accessibilityLabel("Add to Playlist").help("Add the selected videos to a playlist")
            .accessibilityIdentifier("directory.addToPlaylist")
            .historyBounds("directory.addToPlaylist")
            HistoryButton("directory.stopPicking", action: page.stopPicking) { Text("Cancel") }
                .buttonStyle(.bordered).fixedSize()
        } else {
            HistoryButton("directory.pick", action: { startPicking() }) {
                Group {
                    if width < 665 { Image(systemName: "checkmark.circle") }
                    else { Label("Select", systemImage: "checkmark.circle") }
                }
                .font(.system(size: 14)).lineLimit(1).fixedSize().frame(height: 30)
            }
            .buttonStyle(.plain).accessibilityLabel("Select Videos")
            .help("Select videos to add to a playlist (or ⌘-click a video)")
        }
    }

    /// A short list needs a filter too when there are folders to look into.
    private var filters: Bool {
        page.entries.count > 6 || !page.filter.isEmpty
            || (library.findsBelow(page) && page.entries.contains(where: \.folder))
    }

    private var filterField: some View {
        let size = min(width * 0.4, 216)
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
        .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 9))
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
                Text(page.node.title).font(.system(size: width < 665 ? 24 : 30, weight: .bold))
                    .tracking(-0.6).lineLimit(1).help(page.node.title)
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
            if !picking { JellyfinLibrarySortPicker(library: library, page: page, compact: width < 665) }
            if filters, !picksBelow {
                filterField
            }
            if !page.entries.isEmpty && DirectoryLayout(page.entries) != .tracks {
                let mode = page.listMode ? "Grid view" : "List view"
                HistoryButton("directory.layout", action: { page.listMode.toggle() }) {
                    Image(systemName: page.listMode ? "square.grid.2x2" : "list.bullet")
                        .font(.system(size: 15)).frame(width: 30, height: 30)
                }.buttonStyle(.plain).accessibilityLabel(mode).help(mode)
            }
        }
    }

    private func loadAfter(_ node: JellyfinNode, in items: [JellyfinNode]) {
        if items.last === node, page.error == nil { library.loadMore(page) }
    }

    private func status(empty: Bool) -> some View {
        VStack(spacing: 8) {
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
            } else if empty {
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

private struct DirectoryCard: View {
    let library: JellyfinLibrary
    let page: JellyfinDirectory
    let node: JellyfinNode
    let ratio: CGFloat
    let copies: Int
    /// Pick this video for a playlist, or everything up to it. Nil where playlists are unavailable.
    let pick: ((Bool) -> Void)?
    @State private var hovering = false

    private var picking: Bool { page.picking && pick != nil }
    private var picked: Bool { picking && page.picked[node.id] != nil }

    /// The song is the one in the music player, including while paused.
    private var playing: Bool {
        node.playableTrack && library.musicTrack === node && library.musicAlbum === page.node
    }

    var body: some View {
        Group {
            if node.canOpenInDirectory {
                HistoryButton("entry:" + node.id, action: {
                    let keys = NSEvent.modifierFlags
                    if let pick, node.video != nil,
                       picking || !keys.isDisjoint(with: [.command, .shift]) {
                        pick(keys.contains(.shift))
                    } else if picking { return }
                    else if node.folder { library.openFolder(node) }
                    else if node.video != nil { library.selectVideo(node) }
                    else if node.playableTrack {
                        if playing { library.toggleMusic() } else { library.playTracks(in: page, from: node) }
                    } else if library.directory === page {
                        page.photo = node
                        library.directoryArtworkAppeared(node)
                    }
                }) { content }
                .buttonStyle(.plain)
                .onHover { hovering = $0 }
                .opacity(picking && node.video == nil ? 0.4 : 1)
                .contextMenu {
                    if let pick, node.video != nil {
                        Button(picked ? "Deselect" : "Select") { pick(false) }
                    }
                }
                .accessibilityAddTraits(picked ? .isSelected : [])
                .accessibilityHint(picking ? (node.video == nil ? "" : picked ? "Deselect" : "Select")
                                   : node.folder ? "Open folder" : node.playableTrack ? (playing && !library.musicPaused ? "Pause" : "Play")
                                   : (node.kind == "Photo" ? "Show preview" : "Show details"))
            } else {
                content
            }
        }
        .help(node.title)
        .jellyfinPoster(library, id: node.video?.id ?? node.id, tag: node.video?.artworkTag ?? node.artworkTag,
                        artwork: node.video?.artwork ?? (node.artwork == true)) {
            library.directoryArtworkAppeared(node)
        }
    }

    private var content: some View {
        let caption = DirectoryCaption(node)
        let layout = page.listMode
            ? AnyLayout(HStackLayout(spacing: 12))
            : AnyLayout(VStackLayout(alignment: .leading, spacing: 8))
        return layout {
            if page.listMode {
                if picking { pickMark.opacity(node.video == nil ? 0 : 1) }
                if node.video?.artwork ?? (node.artwork == true) {
                    art.frame(width: ratio * 48, height: 48)
                } else {
                    Image(systemName: node.symbol).frame(width: 28)
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
            } else {
                art
            }
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    if node.folder { Image(systemName: "folder.fill").font(.system(size: 12)).foregroundStyle(PaletteRole.textMuted.swiftUI) }
                    if playing {
                        Image(systemName: library.musicPaused ? "pause.fill" : "waveform").font(.system(size: 12))
                            .foregroundStyle(PaletteRole.link.swiftUI).accessibilityLabel("Now playing")
                    }
                    Text(caption.title).font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(hovering || playing ? PaletteRole.link.swiftUI : PaletteRole.text.swiftUI)
                        .multilineTextAlignment(.leading).lineLimit(2)
                }
                if caption.title != caption.original {
                    Text(verbatim: caption.original)
                        .font(.system(size: 12)).lineLimit(1).truncationMode(.middle)
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                        .historyBounds("directory.original:" + node.id)
                }
                if let detail = caption.detail, !detail.isEmpty {
                    Text(detail).font(.system(size: 13)).lineLimit(1).truncationMode(.middle)
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
                if !node.canOpenInDirectory {
                    Label(node.kind == "Photo" ? "Preview unavailable" : "Playback unavailable",
                          systemImage: "exclamationmark.circle")
                        .font(.callout).foregroundStyle(.secondary)
                        .historyBounds("directory.unavailable:" + node.id)
                }
            }
        }
        .padding(.vertical, page.listMode ? 6 : 0)
        .frame(maxWidth: .infinity, minHeight: page.listMode ? 48 : 0, alignment: .leading)
        .background(page.listMode && picked ? PaletteRole.selected.swiftUI : .clear, in: RoundedRectangle(cornerRadius: 8))
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }

    private var pickMark: some View {
        Image(systemName: picked ? "checkmark.circle.fill" : "circle")
            .font(.system(size: 22, weight: .medium)).symbolRenderingMode(.palette)
            .foregroundStyle(picked ? PaletteRole.onAccent.swiftUI : PaletteRole.textMuted.swiftUI,
                             PaletteRole.accent.swiftUI)
            .accessibilityHidden(true)
            .historyBounds((picked ? "directory.picked:" : "directory.unpicked:") + node.id)
    }

    private var art: some View {
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        return Rectangle().fill(PaletteRole.surfaceRaised.swiftUI)
            .aspectRatio(ratio, contentMode: .fit)
            .overlay {
                if node.video?.artwork ?? (node.artwork == true),
                   let image = library.posters[node.video?.id ?? node.id] {
                    Image(nsImage: image).resizable().scaledToFill().accessibilityHidden(true)
                        .historyBounds("directory.image:" + node.id)
                } else {
                    LinearGradient(colors: [PaletteRole.selected.swiftUI, PaletteRole.surfaceRaised.swiftUI],
                                   startPoint: .topLeading, endPoint: .bottomTrailing)
                    Image(systemName: node.symbol).font(.system(size: 32, weight: .medium))
                        .foregroundStyle(PaletteRole.textMuted.swiftUI).accessibilityHidden(true)
                        .historyBounds("directory.placeholder:" + node.id)
                }
            }
            .overlay(alignment: .bottomTrailing) {
                if !page.listMode, let duration = (node.video?.duration ?? node.duration).flatMap(LocalEditionText.clock) {
                    badge(duration).padding(9)
                }
            }
            .overlay(alignment: .topLeading) {
                if !page.listMode, copies > 1 { badge("\(copies) files").padding(9) }
            }
            .overlay(alignment: .bottom) {
                if let video = node.video, video.progress > 0, video.progress < 1 {
                    WatchedBar(fraction: video.progress)
                }
            }
            .overlay {
                if !page.listMode && hovering && !picking {
                    Image(systemName: node.folder ? "arrow.right" : node.playableTrack ? (playing && !library.musicPaused ? "pause.fill" : "play.fill")
                          : (node.kind == "Photo" ? "arrow.up.left.and.arrow.down.right" : "info.circle"))
                        .font(.system(size: 19, weight: .semibold)).foregroundStyle(.white)
                        .frame(width: 38, height: 38).background(.black.opacity(0.72), in: Circle())
                        .accessibilityHidden(true)
                }
            }
            .overlay(alignment: .topTrailing) {
                if !page.listMode, picking, node.video != nil {
                    pickMark.background(.regularMaterial, in: Circle()).padding(9)
                }
            }
            .clipShape(shape)
            .overlay(shape.strokeBorder(picked ? PaletteRole.accent.swiftUI : hovering ? PaletteRole.link.swiftUI
                                            : PaletteRole.borderSubtle.swiftUI.opacity(0.5),
                                        lineWidth: picked ? 3 : hovering ? 2 : 1))
            .historyBounds("directory.art:" + node.id)
    }

    private func badge(_ text: String) -> some View {
        Text(text).font(.system(size: 12, weight: .semibold)).monospacedDigit()
            .foregroundStyle(.white).padding(.horizontal, 6).padding(.vertical, 3)
            .background(.black.opacity(0.74), in: RoundedRectangle(cornerRadius: 5))
    }
}
