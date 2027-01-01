import Foundation

/// What `PlayerLink` asks of a player it is connected to: one in the network, or the one inside this app.
public protocol PlayerCalls: Sendable {
    func state() async throws -> PlayerState
    func browse(node: String?, cursor: String?) async throws -> BrowsePage
    func search(source: String, text: String, cursor: String?) async throws -> BrowsePage
    func artwork(path: String) async throws -> Data
    func command(_ command: PlayerCommand) async throws -> PlayerState
    func play(_ request: PlayRequest) async throws -> PlayerState
}

/// The player inside this app. It has no address, needs no pairing and is never remembered as a paired one.
public struct OwnPlayer {
    public let id: String
    public let name: String
    let calls: PlayerCalls

    public init(id: String = "this-iphone", name: String = "This iPhone", calls: PlayerCalls) {
        self.id = id
        self.name = name
        self.calls = calls
    }

    public var player: RememberedPlayer { RememberedPlayer(id: id, name: name, platform: "ios") }
    /// The buttons of the phone set the volume, and its video is always full screen.
    var info: PlayerInfo { PlayerInfo(id: id, name: name, platform: "ios", paired: true, capabilities: []) }
}

/// The calls of the protocol against one endpoint of one player.
public struct PlayerClient: PlayerCalls, UserCalls {
    static let jsonLimit = 4 * 1024 * 1024
    static let artworkLimit = 8 * 1024 * 1024
    /// In a fixed order: a repeated command is then the same to the byte.
    private static let encoder = {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        return encoder
    }()

    enum Channel: Equatable, Sendable {
        /// Plain HTTP, version 1.
        case open
        /// TLS with this certificate, version 2.
        case secure(Trust)
    }

    public let endpoint: PlayerEndpoint
    let channel: Channel
    /// Nil for the calls that need no pairing.
    let signer: Signer?
    let transport: Transport

    init(endpoint: PlayerEndpoint, channel: Channel = .open, signer: Signer? = nil, transport: Transport = NetworkTransport()) {
        self.endpoint = endpoint
        self.channel = channel
        self.signer = signer
        self.transport = transport
    }

    /// Finds a paired player and signs for it. `phone` is the id this phone paired with. A version 2 key is never
    /// used over plain HTTP; `PlayerRace.AllFailed` tells what each address did.
    public static func paired(with player: RememberedPlayer, at endpoints: [PlayerEndpoint], credential: Credential, phone: String,
                              transport: Transport = NetworkTransport()) async throws -> PlayerClient {
        switch credential {
        case .token(let token):
            let winner = try await PlayerRace.run(endpoints, expected: player.id, name: player.name, transport: transport)
            return PlayerClient(endpoint: winner.endpoint, signer: try Signer(phone: phone, token: token, player: winner.info), transport: transport)
        case .key(let key):
            let channel = Channel.secure(.only(key.fingerprint))
            let winner = try await PlayerRace.all(endpoints, expected: player.id, channel: channel, transport: transport)
            return PlayerClient(endpoint: winner.endpoint, channel: channel, signer: try Signer(phone: phone, key: key.key, player: winner.info), transport: transport)
        }
    }

    public func info(timeout: TimeInterval = 4) async throws -> (info: PlayerInfo, peer: PlayerAddress?) {
        let reply = try await send(HTTPRequest(target: "/v1/info"), timeout: timeout)
        let info: PlayerInfo = try decode(reply.response.body)
        if case .secure = channel { try Self.check(info, on: reply.fingerprint) }
        return (info, reply.peer)
    }

    /// Inside TLS the player has to name the certificate it was reached with.
    private static func check(_ info: PlayerInfo, on fingerprint: Fingerprint?) throws {
        guard info.protocolVersion == secureProtocol, let fingerprint, info.fingerprint == fingerprint.hex else { throw HTTPError.malformed }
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

    // Accounts. Their replies name people and a server, so they are asked for inside TLS only, as the player wants it.

    public func users() async throws -> PlayerUsers { try await get("/v1/users", timeout: 8) }
    public func approve(code: String) async throws { try await tell("/v1/users/approve", ["code": code], timeout: 20) }
    public func join() async throws -> String {
        struct Shown: Decodable { var code: String }
        return try await (post("/v1/users/join", [String: String](), timeout: 20) as Shown).code
    }
    public func finishJoin() async throws { try await tell("/v1/users/join/finish", [:], timeout: 20) }
    public func use(_ user: String) async throws { try await tell("/v1/users/use", ["user": user]) }

    // Pairing. The bodies of step 1 go into the exchange byte for byte, so they are returned as they were sent and received.

    func startPairing(clientID: String, clientName: String) async throws -> (request: Data, response: Data, fingerprint: Fingerprint) {
        let body = try Self.encoder.encode(["client_id": clientID, "client_name": clientName])
        let reply = try await send(HTTPRequest(method: "POST", target: "/v2/pair", body: body), timeout: 8)
        guard let fingerprint = reply.fingerprint else { throw ConnectionFailure.notSecure }
        return (body, reply.response.body, fingerprint)
    }

    func login(pairingID: String, ke1: Data) async throws -> Data {
        let reply: LoginReply = try await post("/v2/pair/login", ["pairing_id": pairingID, "ke1": ke1.base64url], timeout: 8)
        guard let ke2 = Data(base64url: reply.ke2) else { throw HTTPError.malformed }
        return ke2
    }

    func finish(pairingID: String, ke3: Data) async throws -> PlayerInfo {
        let request = HTTPRequest(method: "POST", target: "/v2/pair/finish", body: try Self.encoder.encode(["pairing_id": pairingID, "ke3": ke3.base64url]))
        let reply = try await send(request, timeout: 8)
        let info = try (decode(reply.response.body) as FinishReply).player
        try Self.check(info, on: reply.fingerprint)
        return info
    }

    /// Takes the code off the player's screen, so another phone can pair at once.
    func cancelPairing(_ pairingID: String) async throws {
        try await tell("/v2/pair/cancel", ["pairing_id": pairingID])
    }

    /// Removes this phone from the player's list.
    public func unpair() async throws { try await tell("/v1/unpair", [String: String]()) }

    private func tell(_ path: String, _ body: [String: String], timeout: TimeInterval = 5) async throws {
        _ = try await send(HTTPRequest(method: "POST", target: path, body: try Self.encoder.encode(body)), timeout: timeout)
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
        let request = HTTPRequest(method: "POST", target: path, body: try Self.encoder.encode(body))
        return try decode(try await send(request, timeout: timeout).response.body)
    }

    private func send(_ request: HTTPRequest, timeout: TimeInterval, limit: Int = jsonLimit) async throws -> HTTPReply {
        guard let signer else { return try await exchange(request, timeout: timeout, limit: limit) }
        do { return try await exchange(request, timeout: timeout, limit: limit) } catch let fault as PlayerFault where fault.isStale {
            // The player started again or the clocks drifted apart. It did not run the request.
            try signer.renew(from: try await PlayerClient(endpoint: endpoint, channel: channel, transport: transport).info().info)
            return try await exchange(request, timeout: timeout, limit: limit)
        }
    }

    private func exchange(_ request: HTTPRequest, timeout: TimeInterval, limit: Int) async throws -> HTTPReply {
        let reply: HTTPReply
        switch channel {
        case .open: reply = try await transport.send(signer?.sign(request) ?? request, to: endpoint, timeout: timeout, bodyLimit: limit)
        case .secure(let trust):
            reply = try await transport.sendSecurely(to: endpoint, trust: trust, timeout: timeout, bodyLimit: limit) { [signer] seen in
                try signer?.sign(request, on: seen) ?? request
            }
        }
        guard (200..<300).contains(reply.response.status) else {
            throw PlayerFault(status: reply.response.status, body: reply.response.body)
        }
        return reply
    }

    private func decode<T: Decodable>(_ body: Data) throws -> T {
        do { return try JSONDecoder().decode(T.self, from: body) } catch { throw HTTPError.malformed }
    }
}
