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

/// What a version 2 pairing left on this phone: `K`, and the certificate it was made with.
public struct PlayerKey: Sendable {
    let key: SecretKey
    let fingerprint: Fingerprint
    /// When it was stored, to tell a pairing that is still under way from one that never happened.
    let created: Date

    // 2, pending, eight bytes of seconds, F, K. Text would leave copies of K that nobody can wipe.
    private static let size = 10 + Fingerprint.size + SecretKey.size

    func stored(pending: Bool) -> Data {
        var bytes = Data(capacity: Self.size)
        bytes.append(contentsOf: [2, pending ? 1 : 0])
        withUnsafeBytes(of: Int64(created.timeIntervalSince1970).bigEndian) { bytes.append(contentsOf: $0) }
        bytes.append(fingerprint.bytes)
        key.read { bytes.append(contentsOf: $0) }
        return bytes
    }
}

extension PlayerKey {
    init?(stored: Data) {
        let bytes = Data(stored)
        guard bytes.count == Self.size, bytes[0] == 2, let fingerprint = Fingerprint(bytes: bytes[10..<10 + Fingerprint.size]) else { return nil }
        let seconds = bytes[2..<10].reduce(Int64(0)) { $0 << 8 | Int64($1) }
        self.init(key: SecretKey { $0.copyBytes(from: bytes[(10 + Fingerprint.size)...]) }, fingerprint: fingerprint,
                  created: Date(timeIntervalSince1970: TimeInterval(seconds)))
    }
}

public enum SecretKind: String, CaseIterable, Sendable {
    /// The token of a version 1 pairing.
    case token = ""
    case key = ".key"
    /// Written before the player hears the last word of a pairing, next to what was there.
    case pending = ".pending"
    /// The address and the token of a service that opens the player. It goes with the player like the others.
    case opener = ".opener"
}

public protocol SecretItems: AnyObject {
    func read(_ kind: SecretKind, _ player: String) -> Data?
    func write(_ data: Data, _ kind: SecretKind, _ player: String) throws
    func delete(_ kind: SecretKind, _ player: String)
}

public struct SecretStorageFailure: Error { public let status: OSStatus }

/// Secrets stay on this phone: no iCloud Keychain, no restore to another device.
public final class KeychainItems: SecretItems {
    private let service: String

    public init(service: String = "com.befeast.okplayer.remote") { self.service = service }

    private func query(_ kind: SecretKind, _ player: String) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: service + kind.rawValue, kSecAttrAccount: player]
    }

    public func read(_ kind: SecretKind, _ player: String) -> Data? {
        var query = query(kind, player)
        query[kSecReturnData] = true
        var found: CFTypeRef?
        return SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess ? found as? Data : nil
    }

    public func write(_ data: Data, _ kind: SecretKind, _ player: String) throws {
        let values: [CFString: Any] = [kSecValueData: data, kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly]
        var status = SecItemUpdate(query(kind, player) as CFDictionary, values as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query(kind, player).merging(values) { $1 } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw SecretStorageFailure(status: status) }
    }

    public func delete(_ kind: SecretKind, _ player: String) { SecItemDelete(query(kind, player) as CFDictionary) }
}

/// How this phone proves itself to one player.
public enum Credential: Sendable {
    /// Version 1. Works over plain HTTP, and only there.
    case token(String)
    /// Version 2. Never leaves TLS with the certificate it names.
    case key(PlayerKey)
}

public final class PlayerSecrets {
    private let items: SecretItems

    public init(_ items: SecretItems = KeychainItems()) { self.items = items }

    /// A version 2 key wins. One that is not confirmed yet counts only when there is nothing else.
    public func credential(for player: String) -> Credential? {
        if let key = key(for: player) { return .key(key) }
        if let token = token(for: player) { return .token(token) }
        return pending(for: player).map(Credential.key)
    }

    func token(for player: String) -> String? { items.read(.token, player).flatMap { String(data: $0, encoding: .utf8) } }
    func key(for player: String) -> PlayerKey? { items.read(.key, player).flatMap(PlayerKey.init(stored:)) }
    func pending(for player: String) -> PlayerKey? { items.read(.pending, player).flatMap(PlayerKey.init(stored:)) }

    /// Read back, because the last step of a pairing depends on it.
    func savePending(_ key: PlayerKey, for player: String) throws {
        try write(key, .pending, player)
        guard pending(for: player) != nil else { throw SecretStorageFailure(status: errSecItemNotFound) }
    }

    /// The player has confirmed the key. Only now does the older secret go.
    func confirmPending(for player: String) throws {
        guard let key = pending(for: player) else { return }
        try write(key, .key, player)
        items.delete(.token, player)
        items.delete(.pending, player)
    }

    func dropPending(for player: String) { items.delete(.pending, player) }

    public func remove(_ player: String) { SecretKind.allCases.forEach { items.delete($0, player) } }

    private func write(_ key: PlayerKey, _ kind: SecretKind, _ player: String) throws {
        var bytes = key.stored(pending: kind == .pending)
        defer { bytes.withUnsafeMutableBytes(wipe) }
        try items.write(bytes, kind, player)
    }
}
