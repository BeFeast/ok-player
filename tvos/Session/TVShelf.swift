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

/// Resolve the banner from the visible rows even while the second request is in flight.
struct TVShelves {
    let continuing: [TVCard]
    let recent: [TVCard]
    let removed: Set<String>

    init(previous: Set<String>, continuing: [TVCard], recent: [TVCard], removed earlier: Set<String> = []) {
        let shown = Set(continuing.map(\.id))
        // A later refresh can still list the old server position. A new Continue entry
        // takes precedence as soon as the viewer starts watching again.
        let removed = earlier.union(previous).subtracting(shown)
        self.continuing = continuing
        self.removed = removed
        self.recent = recent.filter { !shown.contains($0.id) }.map { card in
            card.refreshed(with: nil, finished: removed.contains(card.id))
        }
    }

    func banner(for id: String?) -> TVCard? {
        continuing.first { $0.id == id } ?? recent.first { $0.id == id } ?? continuing.first ?? recent.first
    }

    static func playbackFocus(fromHero: Bool, hasHero: Bool, origin: String?,
                              continuing: [TVCard], recent: [TVCard]) -> String? {
        if fromHero && hasHero { return "hero" }
        if !fromHero, let origin { return origin }
        if let first = continuing.first { return "continue:" + first.id }
        return recent.first.map { "recent:" + $0.id }
    }

    /// Stay in the original row when a finished film moves back to Recently Added.
    func returnCard(for key: String) -> TVCard? {
        let wide = key.hasPrefix("continue:")
        let row = wide ? continuing : recent
        let other = wide ? recent : continuing
        let prefix = wide ? "continue:" : "recent:"
        if let same = row.first(where: { prefix + $0.id == key }) { return same }
        // A newly paused film can move from Recently Added to Continue Watching.
        if !wide, let moved = other.first(where: { prefix + $0.id == key }) { return moved }
        return row.first ?? other.first
    }

    func details(for card: TVCard) -> TVCard {
        let entry = continuing.first { $0.id == card.id } ?? recent.first { $0.id == card.id }
        return card.refreshed(with: entry, finished: removed.contains(card.id))
    }
}

/// A transient loss of focus, Back and Load More leave the last episode visible.
struct TVEpisodeArtwork {
    private(set) var row = 0
    private var folder: String?

    mutating func update(folder: String?, episodeIndex: Int?) {
        if folder != self.folder {
            self.folder = folder
            row = 0
        }
        if let episodeIndex { row = episodeIndex / Self.columns }
    }

    static let columns = 3

    func includes(_ candidate: Int) -> Bool { abs(candidate - row) <= 1 }
}
