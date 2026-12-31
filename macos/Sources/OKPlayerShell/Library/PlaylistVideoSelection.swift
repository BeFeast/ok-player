import Foundation
import Observation

struct PlaylistVideoPick: Identifiable {
    enum Source {
        case jellyfin
        case saved(SavedPlaylistSource)
    }

    let id: String
    let title: String
    let source: Source
    var severalVersions = false

    init(id: String, title: String, source: Source, severalVersions: Bool = false) {
        self.id = id
        self.title = title
        self.source = source
        self.severalVersions = severalVersions
    }

    init(_ item: JellyfinTitle, severalFiles: Bool = false) {
        self.init(id: item.id, title: item.title, source: .jellyfin,
                  severalVersions: severalFiles || item.multiple == true || item.copies?.isEmpty == false)
    }

    init(_ item: LocalCatalogItem) {
        self.init(id: item.id, title: item.title, source: .saved(.local(path: item.path)))
    }

    init(_ card: YouTubeCard) {
        self.init(id: card.id, title: card.title, source: .saved(.youtube(url: card.url)))
    }

    var isJellyfin: Bool {
        if case .jellyfin = source { return true }
        return false
    }
}

/// The range follows the surface order. Filtering can hide a chosen row;
/// when saved, choices outside the current order follow in selection order.
@Observable
final class PlaylistVideoSelection {
    private(set) var picking = false
    private(set) var picked: [String: PlaylistVideoPick] = [:]
    private var order: [String] = []
    private var anchor: String?
    private(set) var revision = 0

    func start() {
        guard !picking else { return }
        picking = true
        revision += 1
    }

    @discardableResult
    func stop() -> Bool {
        guard picking else { return false }
        picking = false
        picked = [:]
        order = []
        anchor = nil
        revision += 1
        return true
    }

    func pick(_ row: PlaylistVideoPick, through: Bool, in rows: [PlaylistVideoPick]) {
        start()
        if through, let first = rows.firstIndex(where: { $0.id == anchor }),
           let last = rows.firstIndex(where: { $0.id == row.id }) {
            for choice in rows[min(first, last)...max(first, last)] { insert(choice) }
        } else if picked.removeValue(forKey: row.id) != nil {
            order.removeAll { $0 == row.id }
        } else {
            insert(row)
        }
        anchor = row.id
        revision += 1
    }

    func ordered(in rows: [PlaylistVideoPick]) -> [PlaylistVideoPick] {
        var remaining = Set(picked.keys)
        return rows.filter { remaining.remove($0.id) != nil }
            + order.compactMap { remaining.contains($0) ? picked[$0] : nil }
    }

    private func insert(_ row: PlaylistVideoPick) {
        if picked.updateValue(row, forKey: row.id) == nil { order.append(row.id) }
    }
}
