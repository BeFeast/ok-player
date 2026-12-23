import CryptoKit
import Foundation

/// Signs requests with the phone's token, so the token itself is never sent.
/// Any device can announce a player's id; a signature is of no use to it.
final class Signer: @unchecked Sendable {
    private let phone: String
    private let player: String
    private let key: SymmetricKey
    private let clock: @Sendable () -> ContinuousClock.Instant
    private let lock = NSLock()
    private var session: PlayerInfo.Session

    /// `clock` must run while the phone sleeps, because the player's clock does.
    init(phone: String, token: String, player: PlayerInfo,
         clock: @escaping @Sendable () -> ContinuousClock.Instant = { ContinuousClock.now }) throws {
        guard let session = player.session else { throw RemoteProblem.updateNeeded(player.name) }
        self.phone = phone
        self.player = player.id
        self.session = session
        self.clock = clock
        key = SymmetricKey(data: SHA256.hash(data: Data(token.utf8)))
    }

    /// Takes the session of a new `info` reply, after the player called a signature stale.
    func renew(from info: PlayerInfo) throws {
        guard info.id == player else { throw RemoteProblem.wrongPlayer }
        guard let session = info.session else { throw RemoteProblem.updateNeeded(info.name) }
        lock.withLock { self.session = session }
    }

    /// Every call makes a new nonce: the player accepts each signature once.
    func sign(_ request: HTTPRequest) -> HTTPRequest {
        let session = lock.withLock { self.session }
        let at = session.now + max(0, session.receivedAt.duration(to: clock()).components.seconds)
        var signed = request
        signed.authorization = header(for: request, session: session.id, at: at, nonce: UUID().uuidString.lowercased())
        return signed
    }

    func header(for request: HTTPRequest, session: String, at: Int64, nonce: String) -> String {
        let body = SHA256.hash(data: request.body ?? Data()).map { String(format: "%02x", $0) }.joined()
        let text = ["okplayer-1", player, session, String(at), nonce, request.method, request.target, body].joined(separator: "\n")
        let mac = Data(HMAC<SHA256>.authenticationCode(for: Data(text.utf8), using: key)).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
        return "OKPlayer \(phone).\(session).\(at).\(nonce).\(mac)"
    }
}
