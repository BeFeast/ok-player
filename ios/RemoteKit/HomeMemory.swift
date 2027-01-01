import Foundation

/// Home as it was last seen, for each player and each account, so that the next start has something to show at once.
/// What the player answers then takes its place.
@MainActor
public final class HomeMemory {
    private struct Player: Codable {
        /// Whose lists were shown last. Empty for a player with one account.
        var last: String
        var users: [String: HomeShelves.Saved]
    }

    private let file: URL
    private var players: [String: Player]

    public init(file: URL) {
        self.file = file
        players = (try? JSONDecoder().decode([String: Player].self, from: Data(contentsOf: file))) ?? [:]
    }

    public func load(_ player: String, user: String?) -> HomeShelves.Saved? { players[player]?.users[user ?? ""] }

    /// Before the player has said whose lists it shows.
    public func last(_ player: String) -> (user: String?, saved: HomeShelves.Saved)? {
        guard let known = players[player], let saved = known.users[known.last] else { return nil }
        return (known.last.isEmpty ? nil : known.last, saved)
    }

    /// Nil: there is nothing to show any more.
    public func save(_ saved: HomeShelves.Saved?, _ player: String, user: String?) {
        players[player, default: Player(last: "", users: [:])].last = user ?? ""
        players[player]?.users[user ?? ""] = saved
        write()
    }

    public func forget(_ player: String) { if players.removeValue(forKey: player) != nil { write() } }

    /// Who signed out leaves nothing behind.
    public func keep(only users: [String], of player: String) {
        guard let known = players[player], known.users.keys.contains(where: { !users.contains($0) }) else { return }
        players[player]?.users = known.users.filter { users.contains($0.key) }
        write()
    }

    private func write() {
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        guard let data = try? JSONEncoder().encode(players) else { return }
        #if os(iOS)
        try? data.write(to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        #else
        try? data.write(to: file, options: .atomic)
        #endif
    }
}
