import Foundation

/// The calls of protocol version 1 against one endpoint of one player.
public struct PlayerClient: Sendable {
    static let jsonLimit = 4 * 1024 * 1024
    static let artworkLimit = 8 * 1024 * 1024

    public let endpoint: PlayerEndpoint
    /// Nil for the calls that need no pairing.
    let signer: Signer?
    let transport: Transport

    public init(endpoint: PlayerEndpoint, transport: Transport = NetworkTransport()) {
        self.init(endpoint: endpoint, signer: nil, transport: transport)
    }

    init(endpoint: PlayerEndpoint, signer: Signer?, transport: Transport) {
        self.endpoint = endpoint
        self.signer = signer
        self.transport = transport
    }

    /// Finds a paired player and signs for it. `phone` is the id this phone paired with.
    public static func paired(with player: RememberedPlayer, at endpoints: [PlayerEndpoint], token: String, phone: String,
                              transport: Transport = NetworkTransport()) async throws -> PlayerClient {
        let winner = try await PlayerRace.run(endpoints, expected: player.id, name: player.name, transport: transport)
        return PlayerClient(endpoint: winner.endpoint, signer: try Signer(phone: phone, token: token, player: winner.info), transport: transport)
    }

    public func info(timeout: TimeInterval = 4) async throws -> (info: PlayerInfo, peer: PlayerAddress?) {
        let reply = try await send(HTTPRequest(target: "/v1/info"), timeout: timeout)
        return (try decode(reply.response.body), reply.peer)
    }

    public func state() async throws -> PlayerState { try await get("/v1/state", timeout: 5) }

    public func browse(node: String?, cursor: String? = nil) async throws -> BrowsePage {
        try await get(HTTPRequest.target("/v1/browse", [("node", node), ("cursor", cursor)]), timeout: 20)
    }

    public func search(source: String, text: String, cursor: String? = nil) async throws -> BrowsePage {
        try await get(HTTPRequest.target("/v1/search", [("source", source), ("q", text), ("cursor", cursor)]), timeout: 20)
    }

    /// `path` is the `artwork` value the player gave, for example `/v1/artwork?id=…`.
    public func artwork(path: String) async throws -> Data {
        guard path.hasPrefix("/v1/artwork?") else { throw HTTPError.badTarget }
        return try await send(HTTPRequest(target: path), timeout: 20, limit: Self.artworkLimit).response.body
    }

    public func command(_ command: PlayerCommand) async throws -> PlayerState {
        try await retryingLostReply { try await post("/v1/command", command, timeout: 6) }
    }

    public func play(_ request: PlayRequest) async throws -> PlayerState {
        try await retryingLostReply { try await post("/v1/play", request, timeout: 15) }
    }

    public func pair(clientID: String, clientName: String) async throws -> PairingOffer {
        try await post("/v1/pair", ["client_id": clientID, "client_name": clientName, "method": "code"], timeout: 8)
    }

    public func confirm(pairingID: String, code: String) async throws -> PairingResult {
        try await post("/v1/pair/confirm", ["pairing_id": pairingID, "code": code], timeout: 8)
    }

    /// Takes the code off the player's screen, so another phone can pair at once.
    public func cancelPairing(_ pairingID: String) async throws {
        try await tell("/v1/pair/cancel", ["pairing_id": pairingID])
    }

    /// Removes this phone from the player's list.
    public func unpair() async throws { try await tell("/v1/unpair", [String: String]()) }

    private func tell(_ path: String, _ body: [String: String]) async throws {
        _ = try await send(HTTPRequest(method: "POST", target: path, body: try JSONEncoder().encode(body)), timeout: 5)
    }

    /// The body carries an id the player remembers, so sending it again is safe.
    private func retryingLostReply<T>(_ call: () async throws -> T) async throws -> T {
        do { return try await call() } catch is ConnectionFailure {
            try Task.checkCancellation()
            return try await call()
        }
    }

    private func get<T: Decodable>(_ target: String, timeout: TimeInterval) async throws -> T {
        try decode(try await send(HTTPRequest(target: target), timeout: timeout).response.body)
    }

    private func post<Body: Encodable, T: Decodable>(_ path: String, _ body: Body, timeout: TimeInterval) async throws -> T {
        let request = HTTPRequest(method: "POST", target: path, body: try JSONEncoder().encode(body))
        return try decode(try await send(request, timeout: timeout).response.body)
    }

    private func send(_ request: HTTPRequest, timeout: TimeInterval, limit: Int = jsonLimit) async throws -> HTTPReply {
        guard let signer else { return try await exchange(request, timeout: timeout, limit: limit) }
        do { return try await exchange(signer.sign(request), timeout: timeout, limit: limit) } catch let fault as PlayerFault where fault.isStale {
            // The player started again or the clocks drifted apart. It did not run the request.
            try signer.renew(from: try await PlayerClient(endpoint: endpoint, transport: transport).info().info)
            return try await exchange(signer.sign(request), timeout: timeout, limit: limit)
        }
    }

    private func exchange(_ request: HTTPRequest, timeout: TimeInterval, limit: Int) async throws -> HTTPReply {
        let reply = try await transport.send(request, to: endpoint, timeout: timeout, bodyLimit: limit)
        guard (200..<300).contains(reply.response.status) else {
            throw PlayerFault(status: reply.response.status, body: reply.response.body)
        }
        return reply
    }

    private func decode<T: Decodable>(_ body: Data) throws -> T {
        do { return try JSONDecoder().decode(T.self, from: body) } catch { throw HTTPError.malformed }
    }
}
