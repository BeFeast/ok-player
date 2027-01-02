import Foundation
import Observation

/// Object identity keeps controls from a dismissed screen tied to that screen,
/// even if another account has a library with the same name and ID.
final class JellyfinNode: Decodable, Identifiable {
    let id, title, kind: String
    let folder: Bool
    let collection: String?
    let artists: [String]?
    let number, disc, year: Int?
    fileprivate(set) var folderIndex: Int?
    let artwork: Bool?
    let artworkTag: String?
    let duration: Double?
    let overview: String?
    /// Format, bitrate and sample rate of a song.
    let facts: [MediaFact]?
    let video: JellyfinTitle?

    /// A song or audiobook chapter that the core can hand to the music player.
    var playableTrack: Bool { !folder && video == nil && (kind == "Audio" || kind == "AudioBook") }

    /// A video that a search inside a folder has found, as a row of that folder.
    init(found video: JellyfinTitle) {
        (id, title, kind) = (video.id, video.title, video.kind)
        folder = false
        (collection, artists, number, disc) = (nil, nil, nil, nil)
        folderIndex = nil
        year = video.year
        (artwork, artworkTag, duration) = (video.artwork, video.artworkTag, video.duration)
        (overview, facts) = (video.overview, nil)
        self.video = video
    }

    /// Whether this row can stand for `new`.
    fileprivate func same(as new: JellyfinNode) -> Bool {
        title == new.title && kind == new.kind && folder == new.folder && artworkTag == new.artworkTag
            && artwork == new.artwork && number == new.number && disc == new.disc && year == new.year
            && duration == new.duration && artists == new.artists && video == new.video
    }
}

/// What the server found for the text of the filter in the folders below the open one.
struct JellyfinFound {
    let query: String
    var rows: [JellyfinNode] = []
    var searching = true
    var error: String?
}

@Observable
final class JellyfinDirectory {
    let node: JellyfinNode
    var entries: [JellyfinNode] = []
    private var seen: Set<String> = []
    /// Every row of the core in its order, also the further files of a film, which have no row of their own.
    private var rows: [JellyfinNode] = []
    /// The news of the core that these rows are right for. None: they were not read yet.
    var since: UInt64?
    /// It is read again behind the rows on screen.
    var renewing = false
    /// The viewer came to its end meanwhile.
    var wantsMore = false
    private(set) var files: [String: [JellyfinTitle]] = [:]

    var reloadFolder = false

    // Retry only the unchecked sets of this page. The ordinary cursor keeps advancing.
    private(set) var missingPages: [Int: String] = [:]

    func showPage(_ nodes: [JellyfinNode], offset: Int, retry: Bool, missing: String?) {
        missingPages[offset] = missing
        guard retry else { append(nodes); return }
        for node in nodes {
            guard let index = node.folderIndex, seen.insert(node.id).inserted else { continue }
            let position = entries.firstIndex { ($0.folderIndex ?? -1) > index } ?? entries.endIndex
            entries.insert(node, at: position)
            rows.insert(node, at: rows.firstIndex { ($0.folderIndex ?? -1) > index } ?? rows.endIndex)
        }
    }

    // The core supplies the grouping key. Preserve the first row's identity
    // and scroll position when another file arrives on a later page.
    func append(_ nodes: [JellyfinNode]) {
        for fresh in nodes where seen.insert(fresh.id).inserted {
            // A reordered list keeps the objects a queue or Home card holds.
            let node = retained.removeValue(forKey: fresh.id) ?? fresh
            node.folderIndex = fresh.folderIndex
            rows.append(node)
            if let video = node.video, let key = video.movieKey {
                files[key, default: []].append(video)
                if files[key]?.count != 1 { continue }
            }
            entries.append(node)
        }
    }

    /// Put what came between the rows, and take out what went. False when it does not fit: then nothing
    /// has changed here.
    func take(_ news: JellyfinFolderNews) -> Bool {
        let gone = Set(news.removed)
        var next = rows.filter { !gone.contains($0.id) }
        var ids = Set(next.map(\.id))
        for new in news.added {
            guard ids.insert(new.entry.id).inserted else { return false }
            var place = 0
            if let after = new.after {
                guard let row = next.firstIndex(where: { $0.id == after }) else { return false }
                place = row + 1
            }
            new.entry.folderIndex = nil
            next.insert(new.entry, at: place)
        }
        replace(next)
        nextOffset = news.nextOffset
        return true
    }

    /// These are the rows now. What is the same stays the same object, and the list stays where it is.
    func replace(_ fresh: [JellyfinNode]) {
        let held = Dictionary((rows + retained.values).map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let term = self.term
        let listed = entries.filter { $0.kind != "MusicAlbum" || $0.matchesMusicSearch(term) }
        let filtered = entries.filter { term.isEmpty || DirectoryCaption($0).matches(term) }
        rows = []
        seen = []
        files = [:]
        var shown: [JellyfinNode] = []
        for new in fresh where seen.insert(new.id).inserted {
            // An open folder and a queue hold the object of their row.
            let node = held[new.id].flatMap { $0.same(as: new) ? $0 : nil } ?? new
            node.folderIndex = new.folderIndex
            rows.append(node)
            if let video = node.video, let key = video.movieKey {
                files[key, default: []].append(video)
                if files[key]?.count != 1 { continue }
            }
            shown.append(node)
        }
        let left = Set(shown.map(\.id))
        anchor = neighbour(of: anchor, in: listed) { left.contains($0.id) }
        filteredAnchor = neighbour(of: filteredAnchor, in: filtered) { left.contains($0.id) }
        found?.rows.removeAll { held[$0.id] != nil && !seen.contains($0.id) }
        entries = shown
    }

    /// The same after it was read again from its first page.
    func renew(_ fresh: [JellyfinNode], next: Int?, missing: [Int: String], reload: Bool) {
        replace(fresh)
        missingPages = missing
        reloadFolder = reload
        nextOffset = next
        error = nil
    }

    /// How many rows the core has given.
    var count: Int { rows.count }
    var nextOffset: Int? = 0
    var loading = false
    var error: String?
    var anchor: String?
    // Filtered results have their own scroll target. A match may be far
    // from the row that was visible before the user started typing.
    var filteredAnchor: String?
    var filter = ""
    var term: String { filter.trimmingCharacters(in: .whitespacesAndNewlines) }
    /// The last search for the filter. It can be about the text before this one.
    var found: JellyfinFound?
    /// The same when it is about the text that the filter has now.
    var currentFound: JellyfinFound? { found.flatMap { $0.query == term ? $0 : nil } }
    var photo: JellyfinNode?
    let playlistSelection = PlaylistVideoSelection()
    var picking: Bool { playlistSelection.picking }
    var picked: [String: PlaylistVideoPick] { playlistSelection.picked }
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

    /// What the filter shows: the rows of this list that match, then the videos found deeper inside.
    var shown: [JellyfinNode] {
        let term = self.term
        guard !term.isEmpty else { return entries }
        let listed = entries.filter { DirectoryCaption($0).matches(term) }
        guard let found = currentFound, !found.rows.isEmpty else { return listed }
        let ids = Set(listed.flatMap { row in [row.id] + (row.video.map(files(of:)) ?? []).map(\.id) })
        return listed + found.rows.filter { !ids.contains($0.id) }
    }

    /// Every file of the row that this video is in. Empty for one that was found deeper inside.
    func files(of video: JellyfinTitle) -> [JellyfinTitle] {
        guard let key = video.movieKey, let same = files[key], same.contains(video) else { return [] }
        return same
    }

    func playlistPick(_ node: JellyfinNode) -> PlaylistVideoPick? {
        node.video.map { PlaylistVideoPick($0, severalFiles: files(of: $0).count > 1) }
    }

    func startPicking(_ node: JellyfinNode? = nil) {
        playlistSelection.start()
        if let node { pick(node, through: false, in: []) }
    }

    func stopPicking() { playlistSelection.stop() }

    func pick(_ node: JellyfinNode, through: Bool, in rows: [JellyfinNode]) {
        guard let choice = playlistPick(node) else { return }
        playlistSelection.pick(choice, through: through, in: rows.compactMap(playlistPick))
    }

    var playlistPicks: [PlaylistVideoPick] {
        playlistSelection.ordered(in: (entries + (currentFound?.rows ?? [])).compactMap(playlistPick))
    }

    /// Take out the folders the server refuses. A later page may list them again.
    func withdraw(_ closed: (JellyfinNode) -> Bool) -> [JellyfinNode] {
        let gone = (entries + retained.values).filter { $0.folder && closed($0) }
        guard !gone.isEmpty else { return [] }
        // The list stays where it is when its first visible row goes. Each saved row is one of those
        // that its filter shows.
        let term = self.term
        func stays(_ node: JellyfinNode) -> Bool { !node.folder || !closed(node) }
        anchor = neighbour(of: anchor, in: entries.filter { $0.kind != "MusicAlbum" || $0.matchesMusicSearch(term) },
                           where: stays)
        filteredAnchor = neighbour(of: filteredAnchor,
                                   in: entries.filter { term.isEmpty || DirectoryCaption($0).matches(term) }, where: stays)
        entries.removeAll { !stays($0) }
        rows.removeAll { !stays($0) }
        for node in gone {
            retained[node.id] = nil
            seen.remove(node.id)
        }
        return gone
    }

    private func neighbour(of id: String?, in rows: [JellyfinNode],
                           where stays: (JellyfinNode) -> Bool) -> String? {
        guard let id, let place = rows.firstIndex(where: { $0.id == id }), !stays(rows[place]) else { return id }
        return (rows[place...].first(where: stays) ?? rows[..<place].last(where: stays))?.id
    }

    /// Every row of this list, including those of the previous order.
    var held: [JellyfinNode] { entries + retained.values }

    /// Start again from the first server page in another order. Pages already
    /// requested for the old order are dropped when they arrive.
    func restart(_ sort: JellyfinSort?) {
        for node in entries where retained[node.id] == nil { retained[node.id] = node }
        self.sort = sort
        generation += 1
        entries = []
        rows = []
        since = nil
        renewing = false
        wantsMore = false
        seen = []
        files = [:]
        missingPages.removeAll()
        reloadFolder = false
        nextOffset = 0
        loading = false
        error = nil
        anchor = nil
    }
}
