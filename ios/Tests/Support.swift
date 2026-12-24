import Foundation
import OkpPairing
@testable import RemoteKit

/// Answers requests from a closure, so a test decides what each address says.
final class ScriptedTransport: Transport, @unchecked Sendable {
    typealias Answer = @Sendable (HTTPRequest, PlayerEndpoint) async throws -> HTTPReply
    private let lock = NSLock()
    private var log: [(request: HTTPRequest, endpoint: PlayerEndpoint)] = []
    private var answer: Answer
    /// The time limits of the requests over plain HTTP.
    private(set) var patience: [TimeInterval] = []
    private var secureLog: [(request: HTTPRequest, endpoint: PlayerEndpoint)] = []
    /// The certificate at an address. It throws where nothing opens TLS.
    private let certificate: @Sendable (PlayerEndpoint) throws -> Data
    private let secure: Answer

    init(certificate: @escaping @Sendable (PlayerEndpoint) throws -> Data = { _ in throw ConnectionFailure.notSecure },
         secure: @escaping Answer = { _, _ in throw ConnectionFailure.closed }, _ answer: @escaping Answer) {
        self.answer = answer
        self.certificate = certificate
        self.secure = secure
    }

    /// What went over plain HTTP.
    var requests: [(request: HTTPRequest, endpoint: PlayerEndpoint)] { lock.withLock { log } }
    /// What went through TLS.
    var secured: [(request: HTTPRequest, endpoint: PlayerEndpoint)] { lock.withLock { secureLog } }
    func change(_ answer: @escaping Answer) { lock.withLock { self.answer = answer } }

    func send(_ request: HTTPRequest, to endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) async throws -> HTTPReply {
        let answer = lock.withLock { log.append((request, endpoint)); patience.append(timeout); return self.answer }
        return try await answer(request, endpoint)
    }

    /// The same check as in `NetworkTransport`, without a network.
    func sendSecurely(to endpoint: PlayerEndpoint, trust: Trust, timeout: TimeInterval, bodyLimit: Int,
                      request: @escaping @Sendable (Fingerprint) throws -> HTTPRequest) async throws -> HTTPReply {
        let check = CertificateCheck(trust)
        guard check.answer(certificate: try certificate(endpoint)), let seen = check.fingerprint else { throw ConnectionFailure.otherCertificate }
        let request = try request(seen)
        lock.withLock { secureLog.append((request, endpoint)) }
        var reply = try await secure(request, endpoint)
        // A real connection is cut when nobody waits for it any more.
        try Task.checkCancellation()
        reply.fingerprint = seen
        return reply
    }
}

/// Secrets without the Keychain.
final class MemoryItems: SecretItems {
    private(set) var values: [String: Data] = [:]
    var refusesWrites = false
    /// Takes a write and keeps nothing.
    var losesWrites = false

    init(tokens: [String: String] = [:]) { for (player, token) in tokens { values[player] = Data(token.utf8) } }

    func read(_ kind: SecretKind, _ player: String) -> Data? { values[player + kind.rawValue] }
    func write(_ data: Data, _ kind: SecretKind, _ player: String) throws {
        if refusesWrites { throw SecretStorageFailure(status: -1) }
        if !losesWrites { values[player + kind.rawValue] = Data(data) }
    }
    func delete(_ kind: SecretKind, _ player: String) { values[player + kind.rawValue] = nil }
}

/// A player of version 2 without a network: the crate's own side of the pairing behind the routes of the protocol.
final class TestPlayer: @unchecked Sendable {
    let id: String
    var name = "Desk"
    var code = "KTWZBX"
    var certificate = Data("certificate one".utf8)
    /// What the player believes its certificate is. A relay in the middle shows the phone another one.
    var ownCertificate: Data?
    var attempts = 5
    var attemptsToSay: Int?
    /// Changes a reply on its way.
    var tamper: (String, Data) -> Data = { $1 }
    /// Runs before a request is answered; can throw instead of it.
    var before: (HTTPRequest) throws -> Void = { _ in }
    /// Runs after a request took effect; can lose the reply.
    var after: (HTTPRequest) throws -> Void = { _ in }
    private(set) var paths: [String] = []
    private(set) var keys: [String: SecretKey] = [:]
    private var pairing: OpaquePointer?
    private var pairingID = ""
    private var client = ""

    init(id: String = "p1") { self.id = id }
    deinit { okp_pairing_player_free(pairing) }

    var fingerprint: Fingerprint { Fingerprint(certificate: ownCertificate ?? certificate)! }

    func info(paired: Bool) -> String {
        #"{"protocol":2,"id":"\#(id)","name":"\#(name)","platform":"linux","version":"1","paired":\#(paired),"fingerprint":"\#(fingerprint.hex)","#
            + #""session":{"id":"s1","now":100},"addresses":[]}"#
    }

    func forget(_ client: String) { keys[client] = nil }

    func answer(_ request: HTTPRequest) throws -> HTTPReply {
        paths.append(request.target)
        try before(request)
        let reply = respond(request)
        try after(request)
        return HTTPReply(response: HTTPResponse(status: reply.0, body: tamper(request.target, Data(reply.1.utf8))))
    }

    private func respond(_ request: HTTPRequest) -> (Int, String) {
        let body = request.body.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: String] } ?? [:]
        func refuse(_ status: Int, _ code: String) -> (Int, String) {
            (status, #"{"error":{"code":"\#(code)","message":"EVIL WORDS"}}"#)
        }
        switch request.target {
        case "/v2/pair":
            okp_pairing_player_free(pairing)
            pairing = nil
            pairingID = UUID().uuidString.lowercased()
            client = body["client_id"] ?? ""
            let reply = #"{"pairing_id":"\#(pairingID)","expires_in":60,"player":{"id":"\#(id)","name":"\#(name)"}}"#
            let exchange = PairingExchange(clientID: client, playerID: id, fingerprint: fingerprint, request: request.body ?? Data(), response: Data(reply.utf8))
            let status = exchange.borrowed(and: Data(pairingID.utf8), Data(code.utf8)) { okp_pairing_player_start($0, $1[0], $1[1], &pairing) }
            precondition(status == OkpPairingStatus_Ok)
            return (202, reply)
        case "/v2/pair/login":
            guard body["pairing_id"] == pairingID, attempts > 0 else { return refuse(410, "pairing_expired") }
            attempts -= 1
            var ke2 = Data(count: Int(OKP_PAIRING_KE2_SIZE))
            let status = Borrowed.fields([Data(base64url: body["ke1"] ?? "") ?? Data()]) { fields in
                ke2.withUnsafeMutableBytes { okp_pairing_player_respond(pairing, fields[0], $0.bindMemory(to: UInt8.self).baseAddress, $0.count) }
            }
            guard status == OkpPairingStatus_Ok else { return refuse(400, "bad_request") }
            return (200, #"{"ke2":"\#(ke2.base64url)","attempts_left":\#(attemptsToSay ?? attempts)}"#)
        case "/v2/pair/finish":
            var status = OkpPairingStatus_Internal
            let key = SecretKey { key in
                status = Borrowed.fields([Data(base64url: body["ke3"] ?? "") ?? Data()]) {
                    okp_pairing_player_finish(pairing, $0[0], key.bindMemory(to: UInt8.self).baseAddress, key.count)
                }
            }
            guard status == OkpPairingStatus_Ok else { return refuse(403, "wrong_code") }
            keys[client] = key
            return (200, #"{"player":\#(info(paired: true))}"#)
        case "/v2/pair/cancel": return (200, "{}")
        case "/v1/info": return (200, info(paired: signs(request)))
        default: return signs(request) ? (200, stateJSON()) : refuse(401, "unpaired")
        }
    }

    private func signs(_ request: HTTPRequest) -> Bool {
        guard let signature = Signature(request), let key = keys[signature.phone],
              let mac = try? pairingMAC(key: key, player: id, fingerprint: fingerprint, session: signature.session, at: UInt64(signature.at),
                                        nonce: signature.nonce, method: request.method, target: request.target, body: request.body ?? Data()) else { return false }
        return signature.header.hasSuffix("." + mac)
    }
}

func json(_ text: String, status: Int = 200, peer: PlayerAddress? = nil) -> HTTPReply {
    HTTPReply(response: HTTPResponse(status: status, body: Data(text.utf8)), peer: peer)
}

func infoJSON(id: String = "p1", name: String = "Desk", paired: Bool, protocolVersion: Int = 1, session: String? = "s1", now: Int = 100,
              secure: Bool = false, capabilities: String? = #"["browse"]"#) -> String {
    #"{"protocol":\#(protocolVersion),"id":"\#(id)","name":"\#(name)","platform":"linux","version":"1","paired":\#(paired),"#
        + (session.map { #""session":{"id":"\#($0)","now":\#(now)},"# } ?? "")
        + (secure ? #""secure":[2],"# : "")
        + (capabilities.map { #""capabilities":\#($0),"# } ?? "")
        + #""addresses":[{"host":"10.0.0.2","port":44650,"kind":"lan"}]}"#
}

func stateJSON(_ status: String = "playing", position: Double = 10, volume: Int = 80) -> String {
    #"{"revision":1,"status":"\#(status)","item":{"title":"Film"},"position":\#(position),"duration":100,"volume":\#(volume),"#
        + #""muted":false,"fullscreen":false,"can":{"seek":true},"message":null}"#
}

let staleJSON = #"{"error":{"code":"stale","message":"This request is out of date. Try again."}}"#

/// The parts of `OKPlayer <phone>.<session>.<at>.<nonce>.<mac>`.
struct Signature {
    var phone, session, nonce, header: String
    var at: Int64

    init?(_ request: HTTPRequest) {
        guard let header = request.authorization, header.hasPrefix("OKPlayer ") else { return nil }
        let parts = header.dropFirst("OKPlayer ".count).split(separator: ".").map(String.init)
        guard parts.count == 5, let at = Int64(parts[2]) else { return nil }
        (phone, session, nonce, self.header, self.at) = (parts[0], parts[1], parts[3], header, at)
    }
}

/// Whether the request is signed with `token` for player `p1`.
func isSigned(_ request: HTTPRequest, token: String = "secret") -> Bool {
    guard let signature = Signature(request), let signer = try? signer(token: token, phone: signature.phone) else { return false }
    return (try? signer.header(for: request, session: signature.session, at: signature.at, nonce: signature.nonce)) == signature.header
}

func signer(token: String = "secret", phone: String = "phone", now: Int64 = 100,
            clock: @escaping @Sendable () -> ContinuousClock.Instant = { ContinuousClock.now }) throws -> Signer {
    try Signer(phone: phone, token: token, player: PlayerInfo(id: "p1", name: "Desk", session: .init(id: "s1", now: now)), clock: clock)
}

/// A counter tests can bump from any thread.
final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var number = 0
    func next() -> Int { lock.withLock { number += 1; return number } }
    var value: Int { lock.withLock { number } }
}

func freshDefaults() -> UserDefaults {
    let name = "remote-tests-\(UUID().uuidString)"
    let defaults = UserDefaults(suiteName: name)!
    defaults.removePersistentDomain(forName: name)
    return defaults
}

@MainActor
func eventually(_ seconds: Double = 5, _ condition: () -> Bool) async -> Bool {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(10))
    }
    return condition()
}
