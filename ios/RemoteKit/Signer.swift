import CryptoKit
import Foundation

/// Signs requests with what the phone and the player share, so that is never sent.
/// In version 1 any device can announce a player's id. It learns no token from a signature, but it chooses the time
/// the phone signs, so it can keep that one request and use it once later. In version 2 the time comes from inside
/// the checked connection, and the signature names its certificate (docs/remote-protocol.md).
final class Signer: @unchecked Sendable {
    private let phone: String
    private let player: String
    private enum Key {
        case token(SymmetricKey)
        case pairing(SecretKey)
    }
    private let key: Key
    private let clock: @Sendable () -> ContinuousClock.Instant
    private let lock = NSLock()
    private var session: PlayerInfo.Session

    /// `clock` runs while the phone sleeps. The player's stands still while its computer sleeps; it then calls the
    /// signature stale and the phone asks for the time again.
    convenience init(phone: String, token: String, player: PlayerInfo,
                     clock: @escaping @Sendable () -> ContinuousClock.Instant = { ContinuousClock.now }) throws {
        try self.init(phone: phone, key: .token(SymmetricKey(data: SHA256.hash(data: Data(token.utf8)))), player: player, clock: clock)
    }

    convenience init(phone: String, key: SecretKey, player: PlayerInfo,
                     clock: @escaping @Sendable () -> ContinuousClock.Instant = { ContinuousClock.now }) throws {
        try self.init(phone: phone, key: .pairing(key), player: player, clock: clock)
    }

    private init(phone: String, key: Key, player: PlayerInfo, clock: @escaping @Sendable () -> ContinuousClock.Instant) throws {
        guard let session = player.session else { throw RemoteProblem.updateNeeded(player.name) }
        self.phone = phone
        self.player = player.id
        self.session = session
        self.clock = clock
        self.key = key
    }

    /// Takes the session of a new `info` reply, after the player called a signature stale.
    func renew(from info: PlayerInfo) throws {
        guard info.id == player else { throw RemoteProblem.wrongPlayer }
        guard let session = info.session else { throw RemoteProblem.updateNeeded(info.name) }
        lock.withLock { self.session = session }
    }

    /// Every call makes a new nonce: the player accepts each signature once. `fingerprint` is the certificate of the
    /// connection that carries the request, nil over plain HTTP. A version 2 key never signs without it.
    func sign(_ request: HTTPRequest, on fingerprint: Fingerprint? = nil) throws -> HTTPRequest {
        let session = lock.withLock { self.session }
        let at = session.now + max(0, session.receivedAt.duration(to: clock()).components.seconds)
        var signed = request
        signed.authorization = try header(for: request, on: fingerprint, session: session.id, at: at, nonce: UUID().uuidString.lowercased())
        return signed
    }

    func header(for request: HTTPRequest, on fingerprint: Fingerprint? = nil, session: String, at: Int64, nonce: String) throws -> String {
        let mac: String
        switch (key, fingerprint) {
        case (.token(let key), nil):
            let body = SHA256.hash(data: request.body ?? Data()).map { String(format: "%02x", $0) }.joined()
            let text = ["okplayer-1", player, session, String(at), nonce, request.method, request.target, body].joined(separator: "\n")
            mac = Data(HMAC<SHA256>.authenticationCode(for: Data(text.utf8), using: key)).base64url
        case (.pairing(let key), let fingerprint?):
            mac = try pairingMAC(key: key, player: player, fingerprint: fingerprint, session: session, at: UInt64(at), nonce: nonce,
                                 method: request.method, target: request.target, body: request.body ?? Data())
        case (.token, _), (.pairing, nil): throw ConnectionFailure.notSecure
        }
        return "OKPlayer \(phone).\(session).\(at).\(nonce).\(mac)"
    }
}
