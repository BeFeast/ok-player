import Foundation

/// A display row. Only the core can turn a selection into a playable item.
struct TVCard: Identifiable, Equatable {
    let id: String
    let title: String
    var subtitle: String?
    var overview: String?
    var duration: Double?
    var position: Double = 0
    var hasImage = true

    var progress: Double {
        guard let duration, duration > 0 else { return 0 }
        return min(1, max(0, position / duration))
    }

    var resume: Bool { position > 0 && (duration.map { $0 > position } ?? true) }

    /// Continue rows omit the synopsis. Keep it when the player dismisses over details.
    func refreshed(with entry: TVCard?, finished: Bool) -> TVCard {
        var updated = entry ?? self
        updated.overview = updated.overview ?? overview
        updated.subtitle = updated.subtitle ?? subtitle
        updated.duration = updated.duration ?? duration
        if finished { updated.position = 0 }
        return updated
    }

    struct ContinuePage: Decodable {
        struct Entry: Decodable {
            let id, title: String
            let subtitle, artwork: String?
            let duration, progress: Double?
        }
        let items: [Entry]

        var cards: [TVCard] {
            items.compactMap { row in
                let prefix = "jellyfin.video."
                guard row.id.hasPrefix(prefix) else { return nil }
                return TVCard(id: String(row.id.dropFirst(prefix.count)), title: row.title, subtitle: row.subtitle,
                              duration: row.duration, position: (row.duration ?? 0) * (row.progress ?? 0),
                              hasImage: row.artwork != nil)
            }
        }
    }

    struct Latest: Decodable {
        struct Home: Decodable { let films: [Entry] }
        let filmsMissing: Bool?
        struct Entry: Decodable {
            let id, title: String
            let year: Int?
            let overview: String?
            let duration, position: Double?
            let artwork: Bool?
        }
        let home: Home
        var cards: [TVCard] {
            home.films.map { row in
                TVCard(id: row.id, title: row.title, subtitle: row.year.map { String($0) },
                       overview: row.overview, duration: row.duration, position: row.position ?? 0,
                       hasImage: row.artwork == true)
            }
        }
    }
}
