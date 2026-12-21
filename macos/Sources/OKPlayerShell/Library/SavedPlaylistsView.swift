import SwiftUI

struct SavedPlaylistsView: View {
    let model: SavedPlaylistsModel
    var playingInCorner = false

    var body: some View {
        VStack(spacing: 0) {
            if model.isPrivate {
                ContentUnavailableView("Playlists are hidden", systemImage: "lock",
                                       description: Text("End Private Session to view your saved playlists."))
            } else {
                if let problem = model.problem {
                    HStack {
                        Label(problem, systemImage: "exclamationmark.circle")
                            .foregroundStyle(PaletteRole.danger.swiftUI).lineLimit(2).help(problem)
                        HistoryButton("playlists.retry", action: { model.reload() }) { Text("Reload") }
                            .buttonStyle(.link).disabled(model.busy)
                    }
                    .padding(10)
                }
                GeometryReader { geometry in
                    let width = geometry.size.width
                    let layout = JellyfinMusicLayout(width: width, hasAlbum: model.selection != nil)
                    let bottom = playingInCorner ? min(180, width * 0.36 * 9 / 16) + 56 : 18
                    ZStack(alignment: .leading) {
                        SavedPlaylistsGrid(model: model, layout: layout, bottom: bottom)
                            .frame(width: layout.gridWidth)
                            .opacity(layout.hideGrid ? 0 : 1).disabled(layout.hideGrid)
                            .accessibilityHidden(layout.hideGrid).allowsHitTesting(!layout.hideGrid)
                        if let selected = model.selection {
                            SavedPlaylistDetail(model: model, playlist: selected, width: layout.detailWidth,
                                                bottom: bottom)
                                .id(selected.id)
                                .frame(width: layout.detailWidth)
                                .frame(maxWidth: .infinity, alignment: .trailing)
                        }
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(WindowDragBackground())
        .background(PaletteRole.canvas.swiftUI)
        .foregroundStyle(PaletteRole.text.swiftUI)
        .buttonStyle(.plain)
        .coordinateSpace(name: "history-surface")
    }
}

private struct SavedPlaylistsGrid: View {
    @Bindable var model: SavedPlaylistsModel
    let layout: JellyfinMusicLayout
    let bottom: CGFloat

    var body: some View {
        let items = model.visible
        let columns = Array(repeating: GridItem(.flexible(minimum: 0), spacing: layout.gap, alignment: .top),
                            count: layout.columns)
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    header
                    if !items.isEmpty {
                        LazyVGrid(columns: columns, spacing: layout.split ? 16 : 20) {
                            ForEach(items) { playlist in
                                SavedPlaylistTile(model: model, playlist: playlist)
                                    .id(playlist.id)
                            }
                        }
                        .scrollTargetLayout()
                    } else if !model.playlists.isEmpty {
                        Text("No matching playlists").foregroundStyle(PaletteRole.textMuted.swiftUI)
                    } else if !model.busy && model.problem == nil {
                        VStack(spacing: 10) {
                            Image(systemName: "music.note.list").font(.largeTitle)
                                .foregroundStyle(PaletteRole.link.swiftUI)
                            Text("No saved playlists").font(.title3.bold())
                            Text("Save a link or a copy of your queue from Up Next.")
                                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                            if let open = model.openFile {
                                HistoryButton("playlists.open", action: { open() }) {
                                    Label("Open Playlist…", systemImage: "folder")
                                }.buttonStyle(.link)
                            }
                        }
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: .infinity).padding(.top, 22)
                    }
                }
                .padding(.horizontal, layout.inset).padding(.top, 10).padding(.bottom, bottom)
                .background(WindowDragBackground())
            }
            .scrollPosition(id: $model.anchor, anchor: .top)
            .onChange(of: model.selection?.id) { previous, current in
                if let id = current ?? previous { proxy.scrollTo(id) }
            }
            .onChange(of: layout.columns) { _, _ in
                if let selected = model.selection { proxy.scrollTo(selected.id) }
            }
        }
        .background(WindowDragBackground())
        .background(layout.split ? PaletteRole.surface.swiftUI : PaletteRole.canvas.swiftUI)
        .overlay(alignment: .trailing) {
            if layout.split { Rectangle().fill(PaletteRole.borderSubtle.swiftUI).frame(width: 1) }
        }
    }

    private var header: some View {
        VStack(spacing: 12) {
            HStack(spacing: 10) {
                Text("Playlists").font(.system(size: layout.split ? 26 : 32, weight: .bold))
                    .tracking(-0.8).lineLimit(1).accessibilityAddTraits(.isHeader)
                if model.busy && model.selection == nil {
                    ProgressView().controlSize(.small).accessibilityLabel("Updating playlists")
                }
                Spacer(minLength: 0)
                if layout.gridWidth >= 580 && !model.playlists.isEmpty { search.frame(width: 228) }
                if let save = model.save {
                    HistoryButton("playlists.save", action: { save() }) {
                        HStack(spacing: 5) {
                            Image(systemName: "plus")
                            if layout.gridWidth >= 360 { Text("Save Queue…") }
                        }
                        .font(.system(size: 13, weight: .semibold)).frame(minWidth: 18)
                        .padding(.horizontal, 8).frame(height: 30)
                        .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 9))
                    }
                    .disabled(model.busy).help("Save the current queue")
                    .accessibilityLabel("Save the current queue")
                }
            }
            if layout.gridWidth < 580 && !model.playlists.isEmpty { search }
        }
    }

    private var search: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass").foregroundStyle(PaletteRole.textMuted.swiftUI)
            TextField("Search playlists and tracks", text: $model.query)
                .browserFindTarget(.playlists)
                .textFieldStyle(.plain).accessibilityLabel("Search playlists and tracks")
            if !model.query.isEmpty {
                Button { model.query = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .accessibilityLabel("Clear playlist search")
            }
        }
        .padding(.horizontal, 10).frame(height: 31)
        .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 9))
        .overlay(RoundedRectangle(cornerRadius: 9).stroke(PaletteRole.borderSubtle.swiftUI))
        .historyBounds("playlists.search")
    }
}

private struct SavedPlaylistTile: View {
    let model: SavedPlaylistsModel
    let playlist: SavedPlaylist
    @State private var hovering = false

    var body: some View {
        let selected = model.selection?.id == playlist.id
        let caption = playlist.playlistCaption
        let sources = playlist.playlistSources
        let hint = sources.count > 1 ? caption + "\n" + sources.joined(separator: ", ") : caption
        HistoryButton("playlists.show:" + playlist.id.uuidString, action: { model.select(playlist) }) {
            VStack(alignment: .leading, spacing: 8) {
                SavedPlaylistCover(playlist: playlist)
                    .overlay {
                        if selected || hovering {
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .stroke(PaletteRole.link.swiftUI.opacity(selected ? 1 : 0.55), lineWidth: 2)
                                .padding(-3)
                        }
                    }
                VStack(alignment: .leading, spacing: 3) {
                    Text(playlist.label).font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(selected ? PaletteRole.link.swiftUI : PaletteRole.text.swiftUI)
                    Text(caption).font(.system(size: 13)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                }.lineLimit(1).frame(height: 40, alignment: .topLeading)
            }
            .contentShape(Rectangle())
        }
        .accessibilityLabel("Open " + playlist.label + ", " + hint)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help(playlist.label + "\n" + hint)
        .overlay(alignment: .bottomTrailing) {
            HistoryButton("playlists.play:" + playlist.id.uuidString, action: { model.start(playlist) }) {
                Image(systemName: "play.fill")
                    .font(.system(size: 14, weight: .bold))
                    .foregroundStyle(hovering ? PaletteRole.onAccent.swiftUI : .white)
                    .frame(width: 34, height: 34)
                    .background(hovering ? PaletteRole.accent.swiftUI : Color.black.opacity(0.72), in: Circle())
                    .overlay(Circle().stroke(.white.opacity(0.82)))
                    .contentShape(Circle())
            }
            .accessibilityLabel("Play " + playlist.label).help("Play " + playlist.label)
            .padding(.trailing, 8).padding(.bottom, 56)
        }
        .disabled(model.busy)
        .onHover { hovering = $0 }
    }
}

/// Artwork is generated from the saved identity. Browsing never reads files,
/// opens URLs or contacts an account to assemble a cover.
struct SavedPlaylistCover: View {
    let playlist: SavedPlaylist

    var body: some View {
        let mask = RoundedRectangle(cornerRadius: 10, style: .continuous)
        let accent = [PaletteRole.accent, .link, .info, .focus][Int(playlist.id.uuid.0) % 4]
        mask.fill(LinearGradient(colors: [accent.swiftUI, PaletteRole.surfaceRaised.swiftUI],
                                 startPoint: .topLeading, endPoint: .bottomTrailing))
            .aspectRatio(1, contentMode: .fit)
            .overlay {
                GeometryReader { bounds in
                    let side = bounds.size.width
                    ZStack {
                        Circle().fill(Color.black.opacity(0.68))
                        ForEach(0 ..< 5, id: \.self) { ring in
                            Circle().stroke(Color.white.opacity(0.15), lineWidth: 0.8)
                                .padding(side * (0.04 + CGFloat(ring) * 0.045))
                        }
                        Circle().fill(accent.swiftUI).padding(side * 0.30)
                        if case .original = playlist.content {
                            Image(systemName: "link").font(.system(size: side * 0.14, weight: .bold))
                        } else {
                            Text(String(playlist.label.prefix(1)).uppercased())
                                .font(.system(size: side * 0.20, weight: .bold, design: .rounded))
                        }
                    }
                    .foregroundStyle(accent == .accent ? PaletteRole.onAccent.swiftUI : PaletteRole.canvas.swiftUI)
                    .padding(side * 0.065)
                }
            }
            .clipShape(mask)
            .overlay(mask.strokeBorder(PaletteRole.border.swiftUI.opacity(0.22), lineWidth: 1))
            .accessibilityHidden(true)
    }
}
