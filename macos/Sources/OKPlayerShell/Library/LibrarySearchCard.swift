/// Attach catalogue buttons to the card already projected by History. A
/// catalogue hit alone carries no playback position, eligibility or write grant.
struct LibrarySearchCard: Identifiable {
    let id: String
    var cluster: HistoryCluster?
    var server: [JellyfinTitle] = []
    var files: [LocalCatalogItem] = []

    static func collect(watched: [HistoryEntry], server: [JellyfinTitle], files: [LocalCatalogItem],
                        candidates: [HistoryCandidate], guest: Bool,
                        resolve: (String) -> JellyfinTitle?) -> [Self] {
        // The library filters these paths against user choices in the active
        // profile. Never trust a path from a catalogue response or a title match.
        var proven: [String: Set<String>] = [:]
        for candidate in candidates where !guest && !candidate.nextEpisode && !candidate.equivalentPaths.isEmpty {
            guard let item = resolve(candidate.id) else { continue }
            for path in candidate.equivalentPaths where path.hasPrefix("/") {
                proven[path, default: []].insert(item.id)
            }
        }
        func fileKey(_ path: String) -> String {
            guard let ids = proven[path], ids.count == 1, let id = ids.first else { return "file:" + path }
            return "server:" + id
        }
        var cards: [Self] = []
        var index: [String: Int] = [:]
        for cluster in HistoryCluster.rows(guest ? [] : watched) {
            for entry in cluster.entries {
                if let remote = entry.remoteId, let item = resolve(remote) {
                    index["server:" + item.id] = cards.count
                } else if entry.source.kind == .local {
                    index[fileKey(entry.source.location)] = cards.count
                }
            }
            cards.append(Self(id: "history:" + cluster.id, cluster: cluster))
        }
        func slot(_ key: String) -> Int {
            if let found = index[key] { return found }
            let next = cards.count
            index[key] = next
            cards.append(Self(id: key))
            return next
        }
        for item in server {
            let position = slot("server:" + item.id)
            cards[position].server.append(item)
        }
        for file in files {
            let position = slot(fileKey(file.path))
            cards[position].files.append(file)
        }
        return cards
    }
}
