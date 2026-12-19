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
        for node in nodes where seen.insert(node.id).inserted {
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
    var filter = ""
    var listMode = false
    var photo: JellyfinNode?

    init(_ node: JellyfinNode) { self.node = node }
}
