import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Observation

/// A service in the viewer's own network that wakes an Apple TV and opens OK Player there. It is set up by a link, so a
/// phone needs no new build for it. Its token is in the Keychain only, and no text shows it.
public struct HomeOpener: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    public let url: URL
    let token: String

    /// The time in which it has to say that it took the order.
    static let patience: TimeInterval = 10

    /// Where it is, for a person to recognize.
    public var place: String {
        guard let host = url.host else { return "" }
        return url.port.map { "\(host):\($0)" } ?? host
    }
    public var description: String { "HomeOpener(\(place))" }
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: ["place": place]) }

    /// HTTPS only: the token must not cross the network in the clear, and iOS would not allow it either.
    public init?(address: String, token: String) {
        guard address.count <= 2048, let parts = URLComponents(string: address), parts.scheme?.lowercased() == "https",
              let host = parts.host, !host.isEmpty, host.utf8.allSatisfy({ $0 > 32 && $0 < 127 }),
              parts.user == nil, parts.password == nil, parts.fragment == nil, let url = parts.url,
              (16...512).contains(token.utf8.count), token.utf8.allSatisfy(Self.tokenBytes.contains) else { return nil }
        self.url = url
        self.token = token
    }

    private static let tokenBytes = Set("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~+/=".utf8)

    private struct Stored: Codable {
        var url: String
        var token: String
    }

    var stored: Data? { try? JSONEncoder().encode(Stored(url: url.absoluteString, token: token)) }
    init?(stored data: Data) {
        guard let stored = try? JSONDecoder().decode(Stored.self, from: data) else { return nil }
        self.init(address: stored.url, token: stored.token)
    }

    var request: URLRequest {
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: Self.patience)
        request.httpMethod = "POST"
        request.setValue("Bearer " + token, forHTTPHeaderField: "Authorization")
        request.setValue("0", forHTTPHeaderField: "Content-Length")
        return request
    }

    /// Whether the service took the order. That says nothing about the TV: only an answer of OK Player does.
    public func open(_ configuration: URLSessionConfiguration = .ephemeral) async -> Bool {
        configuration.timeoutIntervalForRequest = Self.patience
        configuration.timeoutIntervalForResource = Self.patience
        configuration.httpShouldSetCookies = false
        let session = URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }
        guard let (_, response) = try? await session.data(for: request) else { return false }
        return (response as? HTTPURLResponse).map { (200...299).contains($0.statusCode) } ?? false
    }

    /// The token is for this address and for no other.
    private final class NoRedirects: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                        newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
            completionHandler(nil)
        }
    }
}

/// `okplayerremote://opener?player=…&url=…&token=…`. Any app can open such a link, so it only asks, and the viewer decides.
public struct OpenerOffer: Equatable, Sendable {
    public enum Refusal: Error, Equatable, Sendable {
        case malformed, unknownPlayer

        public var message: String {
            switch self {
            case .malformed: return "This link cannot be used. It has to name an Apple TV, an https address and a token."
            case .unknownPlayer: return "This link is for an Apple TV that is not paired with this iPhone."
            }
        }
    }

    public let player: RememberedPlayer
    public let opener: HomeOpener

    public static func isOne(_ url: URL) -> Bool { url.scheme?.lowercased() == "okplayerremote" && url.host == "opener" }

    public static func read(_ url: URL, players: [RememberedPlayer]) -> Result<OpenerOffer, Refusal> {
        guard isOne(url), let parts = URLComponents(url: url, resolvingAgainstBaseURL: false), parts.path.isEmpty, parts.fragment == nil,
              parts.user == nil, parts.password == nil, parts.port == nil, let items = parts.queryItems,
              items.map(\.name).sorted() == ["player", "token", "url"] else { return .failure(.malformed) }
        func value(_ name: String) -> String { items.first { $0.name == name }?.value ?? "" }
        guard let opener = HomeOpener(address: value("url"), token: value("token")) else { return .failure(.malformed) }
        guard let player = players.first(where: { $0.id == value("player") && $0.platform == "tvos" }) else { return .failure(.unknownPlayer) }
        return .success(OpenerOffer(player: player, opener: opener))
    }
}

/// The service of each TV, in the Keychain next to what the TV was paired with.
@MainActor @Observable
public final class HomeOpeners {
    @ObservationIgnored private let items: SecretItems
    /// The Keychain tells nobody that it has changed.
    private var changes = 0

    public init(_ items: SecretItems = KeychainItems()) { self.items = items }

    public func opener(for player: String) -> HomeOpener? {
        _ = changes
        return items.read(.opener, player).flatMap(HomeOpener.init(stored:))
    }

    public func save(_ offer: OpenerOffer) -> Bool {
        defer { changes += 1 }
        guard let data = offer.opener.stored, (try? items.write(data, .opener, offer.player.id)) != nil else { return false }
        return opener(for: offer.player.id) == offer.opener
    }

    public func remove(_ player: String) {
        items.delete(.opener, player)
        changes += 1
    }
}

/// Which way is taken first, and when the next one. Both may say that it worked although nothing opened on the TV, so only
/// an answer of OK Player ends it.
public enum TVOpener {
    public enum Way: Equatable, Sendable { case home, shortcut }

    /// A TV that was asleep takes a while until OK Player answers.
    public static let patience: TimeInterval = 25

    /// By itself the app leaves the screen for Shortcuts only if that has worked before and not failed since. The button
    /// goes there without a service, as there is nothing else, and after a service only if the shortcut has worked once.
    @MainActor public static func ways(to id: String, byItself: Bool, hasHomeOpener: Bool, memory: OpeningMemory, at now: Date = Date()) -> [Way] {
        let usesShortcut = byItself ? memory.usesShortcutByItself(id, at: now) : !hasHomeOpener || memory.shortcutHasWorked(id)
        return (hasHomeOpener ? [.home] : []) + (usesShortcut ? [.shortcut] : [])
    }

    /// What to say when no player has answered. `way` is the last one that said that it worked.
    public static func problem(on name: String, hasHomeOpener: Bool, way: Way?) -> String {
        guard hasHomeOpener, way != .shortcut else {
            return "\(name) did not answer. Check Wi-Fi and Phone Remote in OK Player on Apple TV."
        }
        return way == .home
            ? "The service in your home network answered, but OK Player on \(name) did not. Check Phone Remote in OK Player on Apple TV."
            : "The service in your home network did not answer. Try again, or open OK Player on \(name) yourself."
    }

    /// A way that is nil is not there. `find` looks once at least. The way is the last one that said that it worked.
    @MainActor public static func open<Player>(
        home: (() async -> Bool)?, shortcut: (() async -> Bool)?, valid: () -> Bool, find: (TimeInterval) async -> Player?
    ) async -> (player: Player?, way: Way?) {
        var last: Way?
        if let home {
            let isTaken = await home()
            guard valid() else { return (nil, nil) }
            if isTaken { last = .home }
            // Without an answer of the service the TV may have opened all the same.
            if let player = await find(isTaken ? patience : 0) { return (player, .home) }
            guard valid() else { return (nil, nil) }
        }
        guard let shortcut, await shortcut(), valid() else { return (nil, last) }
        return (await find(patience), .shortcut)
    }
}
