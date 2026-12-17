import COKPCore
import Foundation
import Observation

/// The shell retains only this login's references. A response must never turn
/// an ID from a previous account into an action on the current account.
@Observable
final class JellyfinNavigator {
    private struct Rows: Decodable {
        let favorites, pinned, others: [String]
    }

    @ObservationIgnored private var roots: [String: JellyfinNode] = [:]
    @ObservationIgnored private var entries: [[String: String]] = []
    private(set) var favorites: [String] = []
    private(set) var pinned: [JellyfinNode] = []
    private(set) var others: [JellyfinNode] = []
    var query = "" {
        didSet { if query != oldValue { project() } }
    }
    var firstMatch: JellyfinNode? { pinned.first ?? others.first }

    func setLibraries(_ visible: [JellyfinNode]) {
        roots = Dictionary(visible.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        entries = visible.map { ["id": $0.id, "title": $0.title] }
        project()
    }

    func reset() {
        roots = [:]
        entries = []
        favorites = []
        pinned = []
        others = []
        query = ""
    }

    func toggle(_ root: JellyfinNode) {
        guard roots[root.id] === root else { return }
        project(toggle: root.id)
    }

    private func project(toggle: String? = nil) {
        var request: [String: Any] = ["libraries": entries, "favorites": favorites, "query": query]
        if let toggle { request["toggle"] = toggle }
        guard let bytes = try? JSONSerialization.data(withJSONObject: request),
              let raw = String(decoding: bytes, as: UTF8.self).withCString({ okp_library_navigation($0) }) else {
            pinned = []
            others = []
            return
        }
        defer { okp_string_free(raw) }
        guard let rows = try? JSONDecoder().decode(Rows.self, from: Data(bytes: raw, count: strlen(raw))) else {
            pinned = []
            others = []
            return
        }
        favorites = rows.favorites
        pinned = rows.pinned.compactMap { roots[$0] }
        others = rows.others.compactMap { roots[$0] }
    }
}
