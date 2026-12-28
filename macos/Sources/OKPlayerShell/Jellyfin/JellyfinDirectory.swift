import Observation

/// Object identity keeps controls from a dismissed screen tied to that screen,
/// even if another account has a library with the same name and ID.
final class JellyfinNode: Decodable, Identifiable {
    let id, title, kind: String
    let folder: Bool
    let collection: String?
    let artists: [String]?
    let number, disc, year: Int?
    let artwork: Bool?
    let artworkTag: String?
    let duration: Double?
    let video: JellyfinTitle?

    /// A song or audiobook chapter that the core can hand to the music player.
    var playableTrack: Bool { !folder && video == nil && (kind == "Audio" || kind == "AudioBook") }
}

@Observable
final class JellyfinDirectory {
    let node: JellyfinNode
    var entries: [JellyfinNode] = []
    private var seen: Set<String> = []
    private(set) var files: [String: [JellyfinTitle]] = [:]

    // The core supplies the grouping key. Preserve the first row's identity
    // and scroll position when another file arrives on a later page.
    func append(_ nodes: [JellyfinNode]) {
        for fresh in nodes where seen.insert(fresh.id).inserted {
            // A reordered list keeps the objects a queue or Home card holds.
            let node = retained.removeValue(forKey: fresh.id) ?? fresh
            if let video = node.video, let key = video.movieKey {
                files[key, default: []].append(video)
                if files[key]?.count != 1 { continue }
            }
            entries.append(node)
        }
    }
    var nextOffset: Int? = 0
    var loading = false
    var error: String?
    var anchor: String?
    // Filtered results have their own scroll target. A match may be far
    // from the row that was visible before the user started typing.
    var filteredAnchor: String?
    var filter = "" {
        didSet { if picking && !filter.isEmpty { filtersPicking = true } }
    }
    var listMode = false
    var photo: JellyfinNode?
    /// Clicks pick videos for a playlist instead of opening them.
    private(set) var picking = false
    private(set) var picked: [String: JellyfinNode] = [:]
    private var pickedLast: String?
    /// This choice of videos has used the filter, so its field stays, even while it is empty.
    private(set) var filtersPicking = false
    /// The server order of this list. Album tracks have none.
    private(set) var sort: JellyfinSort?
    /// Whether the core applies an order here. Unknown until the first page.
    var sortable: Bool?
    /// Replies from before the latest order change are discarded.
    private(set) var generation = 0
    /// Rows of the previous order that have not reappeared yet.
    private var retained: [String: JellyfinNode] = [:]

    init(_ node: JellyfinNode, sort: JellyfinSort? = nil) {
        self.node = node
        self.sort = sort
    }

    /// Whether a row is part of this list, including one of the previous
    /// order that the reloading pages have not reached yet.
    func holds(_ node: JellyfinNode) -> Bool {
        entries.contains(where: { $0 === node }) || retained[node.id] === node
    }

    func startPicking(_ node: JellyfinNode? = nil) {
        picking = true
        if !filter.isEmpty { filtersPicking = true }
        if let node { pick(node, through: false, in: []) }
    }

    func stopPicking() {
        picking = false
        picked = [:]
        pickedLast = nil
        filtersPicking = false
    }

    /// Add or remove one video. With `through`, add every video of `rows`
    /// from the last one picked to this one, as Shift does in Finder.
    func pick(_ node: JellyfinNode, through: Bool, in rows: [JellyfinNode]) {
        guard node.video != nil else { return }
        if through, let last = rows.firstIndex(where: { $0.id == pickedLast }),
           let place = rows.firstIndex(where: { $0 === node }) {
            for row in rows[min(last, place)...max(last, place)] where row.video != nil { picked[row.id] = row }
        } else if picked.removeValue(forKey: node.id) == nil {
            picked[node.id] = node
        }
        pickedLast = node.id
    }

    /// In the order of the list. Rows that a new order has not loaded yet go last.
    /// A card that stands for several files is left out: the viewer has not said which one.
    var pickedVideos: [JellyfinTitle] {
        let shown = entries.filter { picked[$0.id] != nil }
        let ids = Set(shown.map(\.id))
        let rest = picked.values.filter { !ids.contains($0.id) }.sorted { $0.title < $1.title }
        return (shown + rest).compactMap(\.video).filter { video in
            (video.movieKey.flatMap { files[$0]?.count } ?? 1) == 1
        }
    }

    /// Take out the folders the server refuses. A later page may list them again.
    func withdraw(_ closed: (JellyfinNode) -> Bool) -> [JellyfinNode] {
        let gone = (entries + retained.values).filter { $0.folder && closed($0) }
        guard !gone.isEmpty else { return [] }
        // The list stays where it is when its first visible row goes. Each saved row is one of those
        // that its filter shows.
        let term = filter.trimmingCharacters(in: .whitespacesAndNewlines)
        anchor = neighbour(of: anchor, in: entries.filter { $0.kind != "MusicAlbum" || $0.matchesMusicSearch(term) },
                           without: closed)
        filteredAnchor = neighbour(of: filteredAnchor,
                                   in: entries.filter { term.isEmpty || DirectoryCaption($0).matches(term) }, without: closed)
        entries.removeAll { $0.folder && closed($0) }
        for node in gone {
            retained[node.id] = nil
            seen.remove(node.id)
        }
        return gone
    }

    private func neighbour(of id: String?, in rows: [JellyfinNode],
                           without closed: (JellyfinNode) -> Bool) -> String? {
        func stays(_ node: JellyfinNode) -> Bool { !node.folder || !closed(node) }
        guard let id, let place = rows.firstIndex(where: { $0.id == id }), !stays(rows[place]) else { return id }
        return (rows[place...].first(where: stays) ?? rows[..<place].last(where: stays))?.id
    }

    /// Every row of this list, including those of the previous order.
    var held: [JellyfinNode] { entries + retained.values }

    /// Start again from the first server page in another order. Pages already
    /// requested for the old order are dropped when they arrive.
    func restart(_ sort: JellyfinSort) {
        for node in entries where retained[node.id] == nil { retained[node.id] = node }
        self.sort = sort
        generation += 1
        entries = []
        seen = []
        files = [:]
        nextOffset = 0
        loading = false
        error = nil
        anchor = nil
    }
}
