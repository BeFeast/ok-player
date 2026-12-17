import SwiftUI

struct SavedPlaylistDetail: View {
    let model: SavedPlaylistsModel
    let playlist: SavedPlaylist
    let width: CGFloat
    let bottom: CGFloat
    @State private var proposedReplacement: SavedPlaylist?
    @State private var proposedRemoval: SavedPlaylist?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                header
                switch playlist.content {
                case .original(let url):
                    VStack(alignment: .leading, spacing: 6) {
                        Label("Play loads the latest order from YouTube.", systemImage: "link")
                        Text(verbatim: url).lineLimit(1).truncationMode(.middle).textSelection(.enabled).help(url)
                    }
                    .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
                    if let preview = model.preview {
                        if preview.isEmpty {
                            Text("No entries available").foregroundStyle(PaletteRole.textMuted.swiftUI)
                        } else {
                            rows(preview, readOnly: true)
                        }
                    } else if model.loadingPreview {
                        ProgressView("Loading playlist…").controlSize(.small)
                    }
                case .snapshot(let entries):
                    if model.save != nil {
                        HistoryButton("playlists.replace", action: { proposedReplacement = playlist }) {
                            Label("Replace with Current Queue…", systemImage: "arrow.triangle.2.circlepath")
                                .foregroundStyle(PaletteRole.link.swiftUI)
                        }
                        .disabled(model.busy)
                        .alert("Replace saved tracks?", isPresented: Binding(
                            get: { proposedReplacement != nil }, set: { if !$0 { proposedReplacement = nil } }
                        ), presenting: proposedReplacement) { candidate in
                            Button("Replace", role: .destructive) { model.confirmReplacement(candidate) }
                            Button("Cancel", role: .cancel) {}
                        } message: { candidate in
                            Text("The current order of Up Next will replace the tracks in “\(candidate.label)”.")
                        }
                    }
                    rows(entries, readOnly: false)
                }
            }
            .padding(.horizontal, width < 440 ? 14 : 22).padding(.top, 18).padding(.bottom, bottom)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(WindowDragBackground())
        }
        .background(WindowDragBackground())
        .background(PaletteRole.canvas.swiftUI)
        .alert("Remove playlist from your library?", isPresented: Binding(
            get: { proposedRemoval != nil }, set: { if !$0 { proposedRemoval = nil } }
        ), presenting: proposedRemoval) { candidate in
            Button("Remove", role: .destructive) { model.confirmRemoval(candidate) }
            Button("Cancel", role: .cancel) {}
        } message: { candidate in
            Text("Removing “\(candidate.label)” keeps your media files and the original source intact.")
        }
    }

    private var header: some View {
        let side = min(186, max(72, width * 0.32))
        return HStack(spacing: width < 460 ? 14 : 20) {
            SavedPlaylistCover(playlist: playlist).frame(width: side, height: side)
            VStack(alignment: .leading, spacing: 7) {
                Text(playlist.label).font(.system(size: min(38, max(22, width * 0.058)), weight: .bold))
                    .tracking(-0.65).lineLimit(2).minimumScaleFactor(0.76).help(playlist.label)
                    .accessibilityAddTraits(.isHeader)
                Text(playlist.playlistCaption).font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
                if playlist.playlistSources.count > 1 {
                    Text(playlist.playlistSources.joined(separator: ", ")).font(.callout).lineLimit(2)
                }
                HStack(spacing: 8) {
                    HistoryButton("playlists.start", action: { model.start(playlist) }) {
                        Label("Play", systemImage: "play.fill").font(.system(size: 14, weight: .semibold))
                            .padding(.horizontal, 15).frame(height: 34)
                            .foregroundStyle(PaletteRole.onAccent.swiftUI)
                            .background(PaletteRole.accent.swiftUI, in: RoundedRectangle(cornerRadius: 10))
                    }
                    HistoryButton("playlists.remove", action: { proposedRemoval = playlist }) {
                        Image(systemName: "trash").frame(width: 34, height: 34)
                            .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 10))
                    }
                    .help("Remove from library…").accessibilityLabel("Remove from library")
                    if model.busy { ProgressView().controlSize(.small) }
                }
                .disabled(model.busy).padding(.top, 4)
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func rows(_ entries: [SavedPlaylistEntry], readOnly: Bool) -> some View {
        LazyVStack(spacing: 0) {
            // Keep duplicate tracks separate. A live source may reorder before
            // playback starts, so only snapshots can start at a specific row.
            ForEach(entries.indices, id: \.self) { index in
                let row = SavedPlaylistRow(entry: entries[index], index: index, readOnly: readOnly)
                if readOnly {
                    row.historyBounds("playlists.preview:\(index)")
                } else {
                    HistoryButton("playlists.track:\(index)", action: { model.start(playlist, at: index) }) { row }
                        .disabled(model.busy)
                        .accessibilityLabel("Play \(entries[index].label), \(entries[index].source.playlistSourceName)")
                        .help("Play " + entries[index].label)
                }
            }
        }
    }
}

private struct SavedPlaylistRow: View {
    let entry: SavedPlaylistEntry
    let index: Int
    let readOnly: Bool
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 12) {
            Group {
                if hovering && !readOnly {
                    Image(systemName: "play.fill")
                } else {
                    Text(String(index + 1)).monospacedDigit()
                }
            }
            .font(.system(size: 14)).frame(minWidth: 24)
            .foregroundStyle(PaletteRole.textMuted.swiftUI)
            Text(entry.label).font(.system(size: 15)).lineLimit(2).multilineTextAlignment(.leading)
            Spacer(minLength: 0)
            Text(entry.source.playlistSourceName).font(.system(size: 13))
                .foregroundStyle(PaletteRole.textMuted.swiftUI).fixedSize()
        }
        .padding(.horizontal, 9).padding(.vertical, 7).frame(maxWidth: .infinity, minHeight: 48)
        .background {
            if hovering && !readOnly {
                RoundedRectangle(cornerRadius: 9).fill(PaletteRole.surfaceRaised.swiftUI)
            } else {
                VStack(spacing: 0) {
                    Spacer()
                    Rectangle().fill(PaletteRole.borderSubtle.swiftUI).frame(height: 0.5)
                }
            }
        }
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
    }
}
