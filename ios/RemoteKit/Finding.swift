import Foundation
import Network
import Observation

public struct DiscoveredPlayer: Hashable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var platform: String
    public var endpoint: PlayerEndpoint

    public init(id: String, name: String, platform: String = "", endpoint: PlayerEndpoint) {
        self.id = id
        self.name = name
        self.platform = platform
        self.endpoint = endpoint
    }

    /// Reads one advertisement. Without an id it cannot be matched with a paired player, so it is left out.
    init?(service name: String, type: String, domain: String, txt: [String: String]) {
        guard let id = txt["id"], !id.isEmpty else { return nil }
        self.init(id: id, name: name, platform: txt["platform"] ?? "", endpoint: .service(name: name, type: type, domain: domain))
    }
}

@MainActor @Observable
public final class PlayerDiscovery {
    public static let serviceType = "_okplayer._tcp"

    public enum Status: Equatable, Sendable { case stopped, searching, denied, failed }

    public private(set) var players: [DiscoveredPlayer] = []
    public private(set) var status = Status.stopped
    @ObservationIgnored public var onChange: () -> Void = {}
    @ObservationIgnored private var browser: NWBrowser?
    @ObservationIgnored private var retry: Task<Void, Never>?

    public init() {}

    public func start() {
        guard browser == nil else { return }
        status = .searching
        let browser = NWBrowser(for: .bonjourWithTXTRecord(type: Self.serviceType, domain: nil), using: .tcp)
        self.browser = browser
        browser.browseResultsChangedHandler = { [weak self, weak browser] results, _ in
            let found = results.compactMap(Self.player)
            Task { @MainActor in
                guard let self, self.browser === browser else { return }
                var seen = Set<String>()
                self.players = found.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
                    .filter { seen.insert($0.id).inserted }
                self.onChange()
            }
        }
        browser.stateUpdateHandler = { [weak self, weak browser] state in
            Task { @MainActor in
                guard let self, self.browser === browser else { return }
                self.handle(state)
            }
        }
        browser.start(queue: .main)
    }

    public func stop() {
        retry?.cancel()
        retry = nil
        browser?.cancel()
        browser = nil
        status = .stopped
    }

    private func handle(_ state: NWBrowser.State) {
        switch state {
        case .ready: status = .searching
        case .waiting(.dns(let code)), .failed(.dns(let code)):
            status = ConnectionFailure.isPolicyDenied(code) ? .denied : .failed
        case .waiting, .failed: status = .failed
        default: return
        }
        // A failed browser never recovers on its own. A denied one is asked
        // again too, because the user may allow it while the app is open.
        if status != .searching {
            retry?.cancel()
            retry = Task { [weak self] in
                try? await Task.sleep(for: .seconds(3))
                guard !Task.isCancelled, let self else { return }
                let last = self.status
                self.stop()
                self.start()
                self.status = last
            }
        }
        onChange()
    }

    private nonisolated static func player(_ result: NWBrowser.Result) -> DiscoveredPlayer? {
        guard case .service(let name, let type, let domain, _) = result.endpoint, case .bonjour(let record) = result.metadata else { return nil }
        return DiscoveredPlayer(service: name, type: type, domain: domain, txt: record.dictionary)
    }
}

/// An address the user typed: `192.0.2.10`, `desk.example`, with an optional port.
public enum TypedAddress {
    public static func parse(_ text: String) -> PlayerAddress? {
        var rest = text.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if rest.hasPrefix("http://") { rest.removeFirst("http://".count) }
        if rest.hasSuffix("/") { rest.removeLast() }
        let parts = rest.split(separator: ":", omittingEmptySubsequences: false)
        guard (1...2).contains(parts.count) else { return nil }
        let host = String(parts[0])
        let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyz0123456789-.")
        guard !host.isEmpty, host.count <= 253, host.unicodeScalars.allSatisfy(allowed.contains),
              host.split(separator: ".", omittingEmptySubsequences: false).allSatisfy({ !$0.isEmpty }) else { return nil }
        // Only digits and dots means an IPv4 address, and then it must be a whole one.
        if host.allSatisfy({ $0.isNumber || $0 == "." }), host.split(separator: ".").count != 4 || IPv4Address(host) == nil { return nil }
        guard parts.count == 2 else { return PlayerAddress(host: host, kind: "manual") }
        guard let port = UInt16(parts[1]), port > 0 else { return nil }
        return PlayerAddress(host: host, port: port, kind: "manual")
    }
}

/// Asks every known address of a player at once and takes the first that is really that player.
public enum PlayerRace {
    public struct Winner: Sendable {
        public var endpoint: PlayerEndpoint
        public var info: PlayerInfo
        public var peer: PlayerAddress?
    }

    /// No address was the player. What each one did, for the choice of words.
    struct AllFailed: Error {
        var failures: [(endpoint: PlayerEndpoint, error: Error)]
    }

    public static func candidates(discovered: PlayerEndpoint?, remembered: [PlayerAddress]) -> [PlayerEndpoint] {
        var seen = Set<PlayerEndpoint>()
        return ([discovered].compactMap { $0 } + remembered.map(PlayerEndpoint.init)).filter { seen.insert($0).inserted }
    }

    /// Over plain HTTP. `expected` nil accepts any player (a typed address before pairing).
    public static func run(_ endpoints: [PlayerEndpoint], expected: String?, name: String, transport: Transport) async throws -> Winner {
        do { return try await all(endpoints, expected: expected, channel: .open, transport: transport) } catch let failed as AllFailed {
            throw RemoteProblem.mostTelling(failed.failures.map(\.error), player: name)
        }
    }

    /// Nothing is signed here: an address may belong to someone else by now.
    static func all(_ endpoints: [PlayerEndpoint], expected: String?, channel: PlayerClient.Channel, transport: Transport) async throws -> Winner {
        try await withThrowingTaskGroup(of: (PlayerEndpoint, Result<Winner, Error>).self) { group in
            for endpoint in endpoints {
                group.addTask {
                    do {
                        let (info, peer) = try await PlayerClient(endpoint: endpoint, channel: channel, transport: transport).info()
                        if let expected, info.id != expected { throw RemoteProblem.wrongPlayer }
                        // Without a session the player cannot check signatures, and a secret is never sent instead.
                        guard info.protocolVersion == (channel == .open ? supportedProtocol : secureProtocol), info.session != nil else {
                            throw RemoteProblem.updateNeeded(info.name)
                        }
                        return (endpoint, .success(Winner(endpoint: endpoint, info: info, peer: peer)))
                    } catch { return (endpoint, .failure(error)) }
                }
            }
            var failed = AllFailed(failures: [])
            for try await (endpoint, result) in group {
                switch result {
                case .success(let winner):
                    group.cancelAll()
                    return winner
                case .failure(let error): failed.failures.append((endpoint, error))
                }
            }
            try Task.checkCancellation()
            // In the order of the addresses, not in the order in which they gave up.
            failed.failures.sort { (endpoints.firstIndex(of: $0.endpoint) ?? 0) < (endpoints.firstIndex(of: $1.endpoint) ?? 0) }
            throw failed
        }
    }
}

/// Why a player with a version 2 key was not found. One address is asked once in the clear, without a signature or this
/// phone's id, and its answer only chooses the words: anyone can give it.
enum Explanation {
    /// A player that is there answers at once, and the user waits.
    static let patience: TimeInterval = 1.5

    static func problem(_ failed: PlayerRace.AllFailed, player: RememberedPlayer, transport: Transport) async -> RemoteProblem {
        let errors = failed.failures.map(\.error)
        if errors.contains(where: { $0 as? ConnectionFailure == .localNetworkDenied }) { return .localNetworkDenied }
        // The address that did most: it showed another certificate, or it answered, or it took the connection and kept
        // silent, as a player from before TLS does.
        func rank(_ error: Error) -> Int { [.otherCertificate: 0, .notSecure: 1, .closed: 2, .timedOut: 3][error as? ConnectionFailure] ?? 4 }
        let otherCertificate = errors.contains { rank($0) == 0 }
        // It has the player's certificate and another id. There is nothing left to ask.
        if !otherCertificate, errors.contains(where: { $0 as? RemoteProblem == .wrongPlayer }) { return .wrongPlayer }
        let gone: [ConnectionFailure] = [.refused, .unreachable, .nameNotFound]
        if errors.allSatisfy({ ($0 as? ConnectionFailure).map(gone.contains) == true }) { return .mostTelling(errors, player: player.name) }
        guard let asked = failed.failures.min(by: { rank($0.error) < rank($1.error) })?.endpoint else { return .unreachable(player.name) }
        do {
            let info = try await PlayerClient(endpoint: asked, transport: transport).info(timeout: patience).info
            if info.id != player.id { return .wrongPlayer }
            if otherCertificate { return .anotherDevice(player.name) }
            return info.offersSecurePairing ? .busy(player.name) : .updatePlayer(player.name)
        } catch {
            if otherCertificate { return .anotherDevice(player.name) }
            // The words of a fault come from the network too. Only its code counts.
            switch (error as? PlayerFault)?.code {
            case "private_session": return .privateSession(player.name)
            case "busy": return .busy(player.name)
            default: return .mostTelling(errors, player: player.name)
            }
        }
    }
}

/// A key that was stored before the player had confirmed it, because the reply was lost or the app was closed.
enum PendingPairing {
    /// How long a player can still take the last step of a pairing.
    static let life: TimeInterval = 60

    /// Asks the player whether it knows the key. Its answer decides; without one everything stays as it is.
    static func settle(_ player: String, at endpoints: [PlayerEndpoint], secrets: PlayerSecrets, phone: String, transport: Transport,
                       now: Date = Date()) async throws -> PlayerRace.Winner? {
        guard let pending = secrets.pending(for: player) else { return nil }
        guard let winner = try await signedInfo(pending, player, at: endpoints, phone: phone, transport: transport) else { return nil }
        if winner.info.paired {
            try secrets.confirmPending(for: player)
            return winner
        }
        // A clock that was set back must not keep it for ever.
        // Another pairing can have stored its own key while the player was asked about this one.
        if abs(now.timeIntervalSince(pending.created)) >= life, secrets.pending(for: player)?.created == pending.created {
            secrets.dropPending(for: player)
        }
        return nil
    }

    /// Nil when no address is the player with this certificate.
    static func signedInfo(_ key: PlayerKey, _ player: String, at endpoints: [PlayerEndpoint], phone: String,
                           transport: Transport) async throws -> PlayerRace.Winner? {
        do {
            let known = RememberedPlayer(id: player, name: "")
            let client = try await PlayerClient.paired(with: known, at: endpoints, credential: .key(key), phone: phone, transport: transport)
            let (info, peer) = try await client.info()
            guard info.id == player else { return nil }
            return PlayerRace.Winner(endpoint: client.endpoint, info: info, peer: peer)
        } catch {
            if error is CancellationError || Task.isCancelled { throw CancellationError() }
            return nil
        }
    }
}

/// Waits between automatic attempts: quick at first, then every ten seconds.
public struct ReconnectSchedule: Sendable {
    static let delays: [TimeInterval] = [1, 2, 3, 5, 10]
    private var failures = 0
    public init() {}
    public mutating func next() -> TimeInterval {
        defer { failures += 1 }
        return Self.delays[min(failures, Self.delays.count - 1)]
    }
    public mutating func reset() { failures = 0 }
}
