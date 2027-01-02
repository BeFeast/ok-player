import AppKit
import COKPCore
import Observation

/// One line about a file: "Video", "3840 × 2160 · HEVC". The core words both and leaves out what the
/// server does not say.
struct MediaFact: Decodable, Hashable {
    let name, value: String
}

/// What came to a library lately: a title, or an album of a music library.
struct JellyfinArrival: Decodable, Identifiable {
    enum Item { case title(JellyfinTitle), album(JellyfinNode) }

    let id, library, shelf: String
    let added: UInt64
    let item: Item

    private enum Keys: String, CodingKey { case id, library, shelf, added, kind }

    init(from decoder: Decoder) throws {
        let row = try decoder.container(keyedBy: Keys.self)
        id = try row.decode(String.self, forKey: .id)
        library = try row.decode(String.self, forKey: .library)
        shelf = try row.decode(String.self, forKey: .shelf)
        added = try row.decodeIfPresent(UInt64.self, forKey: .added) ?? 0
        item = try row.decode(String.self, forKey: .kind) == "MusicAlbum"
            ? .album(JellyfinNode(from: decoder)) : .title(JellyfinTitle(from: decoder))
    }

    var title: JellyfinTitle? { if case .title(let title) = item { title } else { nil } }
}

/// A row of a shelf: a title that the library knows by itself, or an entry of a list.
struct CinemaRow: Identifiable {
    enum Item { case title(JellyfinTitle), node(JellyfinNode) }

    let id: String
    let item: Item
    /// Why it stands here, and the name of a recording that has several files.
    var why: String?
    var name: String?
    /// Its library, for an album that opens from there.
    var library: String?
    /// The same title with the place that is kept on this computer. The library does not know that place.
    var kept: JellyfinTitle?

    init(_ title: JellyfinTitle) { (id, item) = (title.id, .title(title)) }
    init(_ node: JellyfinNode) { (id, item) = (node.id, .node(node)) }

    var video: JellyfinTitle? {
        switch item {
        case .title(let title): title
        case .node(let node): kept ?? node.video
        }
    }
    var node: JellyfinNode? { if case .node(let node) = item { node } else { nil } }
}

struct CinemaShelf: Identifiable {
    let title: String
    let library: String?
    let leads: Bool
    let rows: [CinemaRow]
    var id: String { title }
}

/// Rules of the shelves are in the core, and the same on every computer.
enum CinemaShelves {
    private struct Answer: Decodable {
        struct Row: Decodable { let id: String; var why, name: String? }
        let title: String
        var library: String?
        var leads: Bool?
        let rows: [Row]
    }

    static func fields(_ title: JellyfinTitle) -> [String: Any] {
        var row: [String: Any] = ["id": title.id, "title": title.title, "kind": title.kind,
                                  "duration": title.duration, "position": title.position, "progress": title.progress]
        if let value = title.season { row["season"] = value }
        if let value = title.episode { row["episode"] = value }
        if let value = title.played { row["played"] = value }
        if let value = title.movieKey { row["movieKey"] = value }
        if let value = title.show ?? title.seriesPoster?.id ?? title.seriesID { row["show"] = value }
        if let value = title.rating { row["rating"] = value }
        if let value = title.edition { row["edition"] = value }
        if let value = title.lastPlayed { row["lastPlayed"] = Int64(value) }
        return row
    }

    static func fields(_ node: JellyfinNode) -> [String: Any] {
        var row: [String: Any] = ["id": node.id, "title": node.title, "kind": node.kind, "folder": node.folder]
        if let video = node.video { row["video"] = fields(video) }
        if let value = node.duration { row["duration"] = value }
        return row
    }

    static func ask(_ request: [String: Any], rows: [String: CinemaRow]) -> [CinemaShelf]? {
        guard let bytes = try? JSONSerialization.data(withJSONObject: request),
              let raw = String(decoding: bytes, as: UTF8.self).withCString({ okp_library_shelves($0) }) else { return nil }
        defer { okp_string_free(raw) }
        guard let answer = try? JSONDecoder().decode([Answer].self, from: Data(bytes: raw, count: strlen(raw))) else {
            return nil
        }
        return answer.map { shelf in
            CinemaShelf(title: shelf.title, library: shelf.library, leads: shelf.leads ?? false,
                        rows: shelf.rows.compactMap { told in
                            guard var row = rows[told.id] else { return nil }
                            row.why = told.why
                            row.name = told.name
                            return row
                        })
        }
    }

    static func overview(continuing: [JellyfinTitle], fresh: [JellyfinArrival], isPrivate: Bool,
                         now: Date = Date()) -> [CinemaShelf] {
        var rows: [String: CinemaRow] = [:]
        for arrival in fresh {
            switch arrival.item {
            case .title(let title): rows[arrival.id] = CinemaRow(title)
            case .album(let album): rows[arrival.id] = CinemaRow(album)
            }
            rows[arrival.id]?.library = arrival.library
        }
        for title in continuing where !isPrivate { rows[title.id] = CinemaRow(title) }
        return ask(["page": "overview", "private": isPrivate, "now": UInt64(max(0, now.timeIntervalSince1970)),
                    "continuing": continuing.map { fields($0) }, "fresh": fresh.map { fields($0) }], rows: rows) ?? []
    }

    private static func fields(_ arrival: JellyfinArrival) -> [String: Any] {
        var row: [String: Any]
        switch arrival.item {
        case .title(let title): row = fields(title)
        case .album(let album): row = fields(album)
        }
        row["library"] = arrival.library
        row["shelf"] = arrival.shelf
        row["added"] = arrival.added
        return row
    }

    /// How many titles are new in each library, by its ID.
    static func news(_ fresh: [JellyfinArrival], isPrivate: Bool, now: Date = Date()) -> [String: Int] {
        let request: [String: Any] = ["private": isPrivate, "now": UInt64(max(0, now.timeIntervalSince1970)),
                                      "fresh": fresh.map { fields($0) }]
        guard let bytes = try? JSONSerialization.data(withJSONObject: request),
              let raw = String(decoding: bytes, as: UTF8.self).withCString({ okp_library_new_titles($0) }) else { return [:] }
        defer { okp_string_free(raw) }
        return (try? JSONDecoder().decode([String: Int].self, from: Data(bytes: raw, count: strlen(raw)))) ?? [:]
    }

    /// Nil for a library that has no shelves of its own.
    static func library(_ root: JellyfinNode, entries: [JellyfinNode], continuing: [JellyfinTitle],
                        next: [JellyfinTitle], isPrivate: Bool) -> [CinemaShelf]? {
        var rows = Dictionary(entries.map { ($0.id, CinemaRow($0)) }, uniquingKeysWith: { first, _ in first })
        var request: [String: Any] = ["private": isPrivate, "entries": entries.map { fields($0) },
                                      "continuing": continuing.map { fields($0) }]
        switch root.collection?.lowercased() {
        case "movies":
            request["page"] = "films"
            for title in continuing where !isPrivate { rows[title.id]?.kept = title }
        case "tvshows":
            request["page"] = "shows"
            request["next"] = next.map { fields($0) }
            for title in continuing + next where rows[title.id] == nil { rows[title.id] = CinemaRow(title) }
        case "music": request["page"] = "albums"
        default: return nil
        }
        return ask(request, rows: rows)
    }
}

/// How a music library looks. Oleg's choice of 2 January 2027: both, a click apart.
enum MusicLook: String, CaseIterable {
    case cinema, collection
    var label: String { self == .cinema ? "Cinema" : "Collection" }
}

/// What the big screen of the Library shows, and the light of the room around it.
@Observable
final class CinemaModel {
    static let musicKey = "JellyfinMusicLook"
    static let lengthKey = "JellyfinShelvesByLength"

    @ObservationIgnored private let defaults: UserDefaults?
    /// A list entry on the screen that is no title: a show, an album, a folder or a photo.
    var node: JellyfinNode?
    /// The screen has gone to the corner while the viewer rolls through what is under it.
    var folded = false
    private(set) var pictures: [String: CinemaPicture] = [:]
    /// Small ones, for the cards of the overview.
    private(set) var tiles: [String: CinemaPicture] = [:]
    /// The server has no picture of these.
    private(set) var bare: Set<String> = []
    /// The light of each cover that was seen, for its spine.
    private(set) var covers: [String: CinemaLight] = [:]
    /// The room as it is now. The row on top of the window has the same walls.
    var light = CinemaLight.dim
    var depth = CinemaLight.Depth.overview
    /// An album that was chosen on the overview, until its library has listed it.
    @ObservationIgnored var wanted: (album: String, plays: Bool)?
    /// What was on the screen last, by page.
    @ObservationIgnored var places: [String: String] = [:]
    /// Shelves by page, with what they were made from. The screen changes with every move of the pointer, and
    /// the lists do not.
    @ObservationIgnored private var shelves: [String: (from: Int, made: [CinemaShelf])] = [:]
    /// How far the list under the screen has gone: zero at its beginning, and less after that.
    @ObservationIgnored var rollTop: CGFloat = 0
    @ObservationIgnored private var order: [String] = []
    @ObservationIgnored private var asked: Set<String> = []
    @ObservationIgnored private var tileQueue: [String] = []
    @ObservationIgnored private var tileRuns = false
    @ObservationIgnored private var epoch = 0
    /// Asks the server for a picture by its ID.
    @ObservationIgnored var load: (String, @escaping (Data?) -> Void) -> Void = { _, done in done(nil) }

    var music: MusicLook { didSet { defaults?.set(music.rawValue, forKey: Self.musicKey) } }
    var byLength: Bool { didSet { defaults?.set(byLength, forKey: Self.lengthKey) } }

    init(defaults: UserDefaults? = nil) {
        self.defaults = defaults
        music = defaults?.string(forKey: Self.musicKey).flatMap(MusicLook.init(rawValue:)) ?? .cinema
        byLength = defaults?.object(forKey: Self.lengthKey) as? Bool ?? true
    }

    func reset() {
        epoch += 1
        (node, folded, wanted, light, depth) = (nil, false, nil, CinemaLight.dim, CinemaLight.Depth.overview)
        (pictures, tiles, bare, covers, places) = ([:], [:], [], [:], [:])
        (order, asked, tileQueue, tileRuns) = ([], [], [], false)
        shelves = [:]
    }

    /// The picture for the screen. Four are kept: the one that is shown, and where the viewer came from.
    func show(_ id: String) {
        guard pictures[id] == nil else { touch(id); return }
        guard !bare.contains(id), asked.insert(id).inserted else { return }
        load(id) { [weak self, epoch = epoch] data in
            guard let self, epoch == self.epoch else { return }
            guard let data else { asked.remove(id); bare.insert(id); return }
            Task.detached(priority: .userInitiated) {
                let picture = CinemaPicture.make(data)
                await MainActor.run { [weak self] in
                    guard let self, epoch == self.epoch else { return }
                    asked.remove(id)
                    guard let picture else { bare.insert(id); return }
                    pictures[id] = picture
                    touch(id)
                }
            }
        }
    }

    private func touch(_ id: String) {
        order.removeAll { $0 == id }
        order.append(id)
        while order.count > 4 { pictures[order.removeFirst()] = nil }
    }

    /// One after another, so that a click never waits behind a row of cards.
    func tile(_ id: String) {
        guard tiles[id] == nil, !bare.contains(id), !tileQueue.contains(id) else { return }
        tileQueue.append(id)
        nextTile()
    }

    private func nextTile() {
        guard !tileRuns, let id = tileQueue.first else { return }
        tileRuns = true
        load(id) { [weak self, epoch = epoch] data in
            guard let self, epoch == self.epoch else { return }
            Task.detached(priority: .utility) {
                let picture = data.flatMap { CinemaPicture.make($0, side: 640) }
                await MainActor.run { [weak self] in
                    guard let self, epoch == self.epoch else { return }
                    tileRuns = false
                    tileQueue.removeAll { $0 == id }
                    if let picture { tiles[id] = picture } else { bare.insert(id) }
                    nextTile()
                }
            }
        }
    }

    func shelves(_ page: String, from: Int, make: () -> [CinemaShelf]) -> [CinemaShelf] {
        if let kept = shelves[page], kept.from == from { return kept.made }
        let made = make()
        shelves[page] = (from, made)
        return made
    }

    func measureCover(_ id: String, _ image: NSImage) {
        guard covers[id] == nil,
              let frame = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else { return }
        covers[id] = CinemaLight(frame)
    }
}
