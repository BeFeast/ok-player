import Foundation
import Observation

/// Browsing and previewing a collection never dispatch a playback command.
/// Keep the selection separate from the playing queue, including on refresh.
@Observable
final class SavedPlaylistsModel {
    var isPrivate = true {
        didSet { if oldValue != isPrivate { clear() } }
    }
    var busy = false
    var loadingPreview = false {
        didSet { if loadingPreview { preview = nil } }
    }
    var problem: String?
    var query = ""
    var anchor: UUID?
    var save: (@MainActor () -> Void)?
    var openFile: (@MainActor () -> Void)?
    @ObservationIgnored var reload: @MainActor () -> Void = {}
    @ObservationIgnored var play: @MainActor (SavedPlaylist, Int) -> Void = { _, _ in }
    @ObservationIgnored var replace: @MainActor (SavedPlaylist) -> Void = { _ in }
    @ObservationIgnored var remove: @MainActor (SavedPlaylist) -> Void = { _ in }
    let jellyfinSelection = PlaylistVideoSelection()
    let localSelection = PlaylistVideoSelection()
    let youTubeSelection = PlaylistVideoSelection()
    @ObservationIgnored var addVideos: @MainActor
        (PlaylistVideoSelection, [PlaylistVideoPick], String, SavedPlaylist?) -> Void = { _, _, _, _ in }

    @MainActor func add(_ page: JellyfinDirectory, _ playlist: SavedPlaylist?) {
        addVideos(page.playlistSelection, page.playlistPicks, page.node.title, playlist)
    }

    @ObservationIgnored var details: @MainActor (SavedPlaylist?) -> Void = { _ in }

    private var items: [SavedPlaylist] = []
    private(set) var selection: SavedPlaylist?
    private(set) var preview: [SavedPlaylistEntry]?
    var playlists: [SavedPlaylist] {
        get { items }
        set {
            guard !isPrivate else { return }
            items = newValue
            if items.isEmpty { query = "" }
            if let selected = selection {
                selection = items.first { $0.id == selected.id }
                if selection != selected {
                    preview = nil
                    loadingPreview = false
                }
            }
            if let anchor, !items.contains(where: { $0.id == anchor }) { self.anchor = nil }
        }
    }

    /// An original link follows YouTube, so only copies take more videos.
    var copies: [SavedPlaylist] {
        items.filter { if case .snapshot = $0.content { return true }; return false }
    }

    var visible: [SavedPlaylist] {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        return term.isEmpty ? items : items.filter { $0.matchesPlaylistSearch(term) }
    }

    func clear() {
        jellyfinSelection.stop()
        if isPrivate {
            localSelection.stop()
            youTubeSelection.stop()
        }
        items = []
        selection = nil
        preview = nil
        query = ""
        anchor = nil
        problem = nil
        busy = false
        loadingPreview = false
    }

    @MainActor func select(_ playlist: SavedPlaylist?) {
        guard !isPrivate, selection != playlist else { return }
        if let playlist, busy || !items.contains(playlist) { return }
        if let playlist, !query.isEmpty, !visible.contains(playlist) { query = "" }
        selection = playlist
        preview = nil
        loadingPreview = false
        details(playlist)
    }

    func setPreview(_ entries: [SavedPlaylistEntry], for playlist: SavedPlaylist) {
        guard !isPrivate, selection == playlist, case .original = playlist.content else { return }
        preview = entries
        loadingPreview = false
    }

    @MainActor func start(_ playlist: SavedPlaylist, at index: Int = 0) {
        guard !isPrivate, !busy, items.contains(playlist) else { return }
        switch playlist.content {
        case .original: guard index == 0 else { return }
        case .snapshot(let entries): guard entries.indices.contains(index) else { return }
        }
        play(playlist, index)
    }

    @MainActor func confirmReplacement(_ playlist: SavedPlaylist) {
        guard !isPrivate, !busy, save != nil, selection == playlist, case .snapshot = playlist.content else { return }
        replace(playlist)
    }

    @MainActor func confirmRemoval(_ playlist: SavedPlaylist) {
        // A confirmation may outlive a refresh or a switch to Private Session.
        guard !isPrivate, !busy, selection == playlist else { return }
        remove(playlist)
    }
}

extension SavedPlaylistSource {
    var playlistSourceName: String {
        switch self {
        case .local: "On My Mac"
        case .youtube: "YouTube"
        case .jellyfin: "Jellyfin"
        }
    }
}

extension SavedPlaylist {
    /// The core binds Jellyfin labels to an account and content filter. Once
    /// scoped, the entire copy (including its name) is hidden outside that scope.
    static func jellyfinAdditionWarning(to playlist: SavedPlaylist?) -> String? {
        if let playlist, case .snapshot(let entries) = playlist.content,
           entries.contains(where: { if case .jellyfin = $0.source { return true }; return false }) {
            return nil
        }
        return "This playlist will be visible only with the current Jellyfin account and content settings."
    }

    var playlistSources: [String] {
        switch content {
        case .original: return ["YouTube"]
        case .snapshot(let entries):
            var names: [String] = []
            for entry in entries {
                let name = entry.source.playlistSourceName
                if !names.contains(name) { names.append(name) }
            }
            return names
        }
    }

    var playlistCaption: String {
        switch content {
        case .original: return "YouTube · Original"
        case .snapshot(let entries):
            let sources = playlistSources
            let source = sources.count > 1 ? "Mixed" : sources.first ?? "Queue"
            return source + (entries.count == 1 ? " · 1 item" : " · \(entries.count) items")
        }
    }

    fileprivate func matchesPlaylistSearch(_ term: String) -> Bool {
        if label.localizedStandardContains(term) || playlistCaption.localizedStandardContains(term) { return true }
        guard case .snapshot(let entries) = content else { return false }
        return entries.contains {
            $0.label.localizedStandardContains(term) || $0.source.playlistSourceName.localizedStandardContains(term)
        }
    }
}
