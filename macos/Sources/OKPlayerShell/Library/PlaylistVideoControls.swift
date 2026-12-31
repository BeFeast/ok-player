import AppKit
import SwiftUI

struct PlaylistVideoControls: View {
    let selection: PlaylistVideoSelection
    let playlists: SavedPlaylistsModel
    let width: CGFloat
    let prefix: String
    var jellyfin = false
    let add: @MainActor (SavedPlaylist?) -> Void
    @State private var scopeChange: SavedPlaylist?

    var body: some View {
        HStack(spacing: width < 500 ? 6 : 14) {
            if selection.picking {
                Text(selection.picked.isEmpty ? "Select videos" : "\(selection.picked.count) selected")
                    .font(.system(size: 14, weight: .medium)).monospacedDigit().lineLimit(1).fixedSize()
                    .foregroundStyle(PaletteRole.textMuted.swiftUI)
                    .accessibilityIdentifier(prefix + ".picked")
                Menu {
                    Button("New Playlist…") { add(nil) }
                    if !playlists.copies.isEmpty {
                        Divider()
                        ForEach(playlists.copies) { playlist in
                            Button(playlist.label) {
                                if jellyfin && SavedPlaylist.jellyfinAdditionWarning(to: playlist) != nil {
                                    scopeChange = playlist
                                } else { add(playlist) }
                            }
                        }
                    }
                } label: {
                    if width < 500 { Image(systemName: "text.badge.plus") }
                    else { Label("Add to Playlist", systemImage: "text.badge.plus") }
                }
                .menuStyle(.button).buttonStyle(.borderedProminent).fixedSize()
                .disabled(selection.picked.isEmpty || playlists.busy)
                .accessibilityLabel("Add to Playlist").help("Add the selected videos to a playlist")
                .accessibilityIdentifier(prefix + ".addToPlaylist")
                .historyBounds(prefix + ".addToPlaylist")
                HistoryButton(prefix + ".stopPicking", action: { selection.stop() }) { Text("Cancel") }
                    .buttonStyle(.bordered).fixedSize()
            } else {
                HistoryButton(prefix + ".pick", action: {
                    selection.start()
                }) {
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
        .onChange(of: selection.picking, initial: true) { _, picking in
            if picking { playlists.reload() } else { scopeChange = nil }
        }
        .alert("Change playlist visibility?", isPresented: Binding(
            get: { scopeChange != nil }, set: { if !$0 { scopeChange = nil } }
        ), presenting: scopeChange) { playlist in
            Button("Add Videos") { add(playlist) }
            Button("Cancel", role: .cancel) {}
        } message: { playlist in
            Text(SavedPlaylist.jellyfinAdditionWarning(to: playlist) ?? "")
        }
    }
}

/// Shared click, modifier and accessibility behavior for a selectable card.
struct PlaylistPickCard {
    let selection: PlaylistVideoSelection?
    let row: PlaylistVideoPick?
    let rows: () -> [PlaylistVideoPick]

    var picking: Bool { selection?.picking == true }
    var picked: Bool { row.flatMap { selection?.picked[$0.id] } != nil }
    var label: String { picked ? "Deselect" : "Select" }

    func activate(or open: () -> Void) {
        let keys = NSEvent.modifierFlags
        if picking || !keys.isDisjoint(with: [.command, .shift]), selection != nil, row != nil {
            toggle(through: keys.contains(.shift))
        } else if !picking { open() }
    }

    func toggle(through: Bool = false) {
        guard let selection, let row else { return }
        let range = through && selection.picking
        selection.pick(row, through: range, in: range ? rows() : [])
    }

    @ViewBuilder var menu: some View {
        if selection != nil, row != nil {
            Button(label) { toggle() }
        }
    }

    var hint: String { picking && row != nil ? label : "" }

    var mark: some View {
        Image(systemName: picked ? "checkmark.circle.fill" : "circle")
            .font(.system(size: 22, weight: .medium)).symbolRenderingMode(.palette)
            .foregroundStyle(picked ? PaletteRole.onAccent.swiftUI : PaletteRole.textMuted.swiftUI,
                             PaletteRole.accent.swiftUI)
            .accessibilityHidden(true)
            .allowsHitTesting(false)
    }

    @MainActor func decorate(_ content: some View) -> some View {
        content
            .overlay(alignment: .topTrailing) {
                if picking, row != nil {
                    mark.background(.regularMaterial, in: Circle()).padding(8).allowsHitTesting(false)
                }
            }
            .accessibilityAddTraits(picked ? .isSelected : [])
            .accessibilityHint(hint)
    }
}
