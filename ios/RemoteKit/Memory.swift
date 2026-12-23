import Foundation
import Security

public struct RememberedPlayer: Codable, Hashable, Identifiable, Sendable {
    static let addressLimit = 8

    public var id: String
    public var name: String
    public var platform: String
    public var addresses: [PlayerAddress]

    public init(id: String, name: String, platform: String = "", addresses: [PlayerAddress] = []) {
        self.id = id
        self.name = name
        self.platform = platform
        self.addresses = addresses
    }

    /// Takes over what the player just reported. Reported addresses replace old
    /// ones, because a player knows where it listens; typed ones stay, since the
    /// player cannot know every name that leads to it, and nothing it reports
    /// can change them or push them out.
    public func updated(from info: PlayerInfo, answeredAt peer: PlayerAddress?) -> RememberedPlayer {
        let typed = addresses.filter { $0.kind == "manual" }.prefix(Self.addressLimit)
        let reported = info.addresses.compactMap(\.reported)
        var list: [PlayerAddress] = []
        for address in reported + [peer].compactMap({ $0 }) + (reported.isEmpty ? addresses.filter { $0.kind != "manual" } : [])
        where !list.contains(where: { $0.host == address.host }) && !typed.contains(where: { $0.host == address.host && $0.port == address.port }) {
            list.append(address)
        }
        return RememberedPlayer(id: id, name: info.name, platform: info.platform,
                                addresses: Array(list.prefix(Self.addressLimit - typed.count)) + typed)
    }
}

/// Paired players and the one in use. Not secret, so UserDefaults is enough.
public final class PlayerMemory {
    private let defaults: UserDefaults
    private let listKey = "players"
    private let chosenKey = "chosenPlayer"
    private let clientKey = "clientID"

    public init(defaults: UserDefaults = .standard) { self.defaults = defaults }

    public var players: [RememberedPlayer] {
        guard let data = defaults.data(forKey: listKey) else { return [] }
        return (try? JSONDecoder().decode([RememberedPlayer].self, from: data)) ?? []
    }

    public var chosenID: String? {
        get { defaults.string(forKey: chosenKey) }
        set { defaults.set(newValue, forKey: chosenKey) }
    }

    /// This phone's own id for pairing, made once.
    public var clientID: String {
        if let known = defaults.string(forKey: clientKey) { return known }
        let made = UUID().uuidString.lowercased()
        defaults.set(made, forKey: clientKey)
        return made
    }

    public func save(_ player: RememberedPlayer) {
        var list = players
        if let index = list.firstIndex(where: { $0.id == player.id }) { list[index] = player } else { list.append(player) }
        store(list)
    }

    public func forget(_ id: String) {
        store(players.filter { $0.id != id })
        if chosenID == id { chosenID = nil }
    }

    private func store(_ list: [RememberedPlayer]) {
        defaults.set(try? JSONEncoder().encode(list), forKey: listKey)
    }
}

public protocol TokenStore: AnyObject {
    func token(for player: String) -> String?
    func save(_ token: String, for player: String) throws
    func remove(_ player: String)
}

/// Tokens stay on this phone: no iCloud Keychain, no restore to another device.
public final class KeychainTokens: TokenStore {
    public struct Failure: Error { public let status: OSStatus }
    private let service: String

    public init(service: String = "com.befeast.okplayer.remote") { self.service = service }

    private func query(_ player: String) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: player]
    }

    public func token(for player: String) -> String? {
        var query = query(player)
        query[kSecReturnData] = true
        var found: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess, let data = found as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    public func save(_ token: String, for player: String) throws {
        let values: [CFString: Any] = [kSecValueData: Data(token.utf8),
                                       kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly]
        var status = SecItemUpdate(query(player) as CFDictionary, values as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query(player).merging(values) { $1 } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw Failure(status: status) }
    }

    public func remove(_ player: String) { SecItemDelete(query(player) as CFDictionary) }
}

public final class MemoryTokens: TokenStore {
    private var values: [String: String]
    public init(_ values: [String: String] = [:]) { self.values = values }
    public func token(for player: String) -> String? { values[player] }
    public func save(_ token: String, for player: String) { values[player] = token }
    public func remove(_ player: String) { values[player] = nil }
}
