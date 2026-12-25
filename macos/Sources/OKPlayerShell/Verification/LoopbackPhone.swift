import COKPPairing
import CryptoKit
import Foundation
import Network

/// A phone of pairing version 2 on this Mac, for the hosted scenario and the tests, as
/// docs/remote-protocol.md says: one request per connection, inside TLS, signed for the
/// certificate of that connection. It never leaves 127.0.0.1.
///
/// The phone's half of the pairing is in libokp_ffi already, because the player needs the
/// crate `okp-pairing`. So no check has to build or start another program. The signature is
/// written here from the document, so that phone and player do not share that code.
final class LoopbackPhone: @unchecked Sendable {
    /// A phone that breaks a rule. The player has to refuse every one of them.
    enum Fault {
        /// Signs for a certificate other than the one of the connection.
        case foreignCertificate
        /// Sends its key instead of a signature.
        case bareKey
        /// Sends its signature without TLS.
        case inTheClear
    }

    struct Reply {
        var status: Int
        var json: [String: Any]
        fileprivate var body = Data()

        subscript(key: String) -> String? { json[key] as? String }
    }

    /// The player is somewhere else after a restart.
    var port: UInt16
    let client = UUID().uuidString.lowercased()
    /// The certificate it paired with. Another one gets nothing.
    private var certificate: Data?
    private var key: Data?
    /// Both bodies of the first step, byte for byte.
    private var asked: (request: Data, response: Data, player: String, pairing: String)?

    init(port: UInt16) { self.port = port }

    func get(_ path: String, breaking fault: Fault? = nil) async -> Reply? { await ask("GET", path, nil, fault) }
    func post(_ path: String, _ body: [String: Any]) async -> Reply? { await ask("POST", path, body, nil) }

    /// Remembers a certificate that this player does not have.
    func expectAnotherCertificate() { certificate = Data(repeating: 7, count: 32) }

    /// The first step: 202, and the player shows a code.
    func startPairing(name: String) async -> Reply? {
        (certificate, key, asked) = (nil, nil, nil)
        let body = Self.data(["client_id": client, "client_name": name])
        guard let (reply, seen) = await exchange("POST", "/v2/pair", body) else { return nil }
        certificate = seen
        if let pairing = reply["pairing_id"], let player = (reply.json["player"] as? [String: Any])?["id"] as? String {
            asked = (body, reply.body, player, pairing)
        }
        return reply
    }

    /// The code from the player's screen. The reply to the last step, or to the one that was
    /// refused. `nil` also when the player could not prove that it knows the code.
    func enter(_ code: String) async -> Reply? {
        guard let asked, let certificate else { return nil }
        let texts = [Data(client.utf8), Data(asked.player.utf8), certificate, asked.request, asked.response, Data(code.utf8)]
        var login: OpaquePointer?
        var ke1 = Data(count: Int(OKP_PAIRING_KE1_SIZE)), ke3 = Data(count: Int(OKP_PAIRING_KE3_SIZE)), key = Data(count: Int(OKP_PAIRING_KEY_SIZE))
        defer { okp_pairing_phone_free(login) }
        let started = Self.lend(texts) { lent in
            var exchange = OkpPairingExchange(client_id: lent[0], player_id: lent[1], fingerprint: lent[2], request: lent[3], response: lent[4])
            return ke1.withUnsafeMutableBytes { okp_pairing_phone_start(&exchange, lent[5], $0.bindMemory(to: UInt8.self).baseAddress, $0.count, &login) }
        }
        guard started == OkpPairingStatus_Ok else { return nil }
        let answer = await post("/v2/pair/login", ["pairing_id": asked.pairing, "ke1": Self.text(ke1)])
        guard answer?.status == 200, let ke2 = answer?["ke2"].flatMap(Self.bytes) else { return answer }
        let finished = Self.lend([ke2]) { lent in
            ke3.withUnsafeMutableBytes { ke3 in
                key.withUnsafeMutableBytes { key in
                    okp_pairing_phone_finish(login, lent[0], ke3.bindMemory(to: UInt8.self).baseAddress, ke3.count,
                                             key.bindMemory(to: UInt8.self).baseAddress, key.count)
                }
            }
        }
        guard finished == OkpPairingStatus_Ok else { return nil }
        let reply = await post("/v2/pair/finish", ["pairing_id": asked.pairing, "ke3": Self.text(ke3)])
        if reply?.status == 200 { self.key = key }
        return reply
    }

    /// `nil` when nobody listens, or the player hangs up without a word.
    private func ask(_ method: String, _ path: String, _ body: [String: Any]?, _ fault: Fault?) async -> Reply? {
        let content = body.map(Self.data)
        guard let key else { return await exchange(method, path, content)?.reply }
        guard let info = await exchange("GET", "/v1/info", nil)?.reply, let session = info.json["session"] as? [String: Any],
              let id = session["id"] as? String, let now = session["now"] as? Int, let player = info["id"] else { return nil }
        return await exchange(method, path, content, secure: fault != .inTheClear) { [client] seen in
            if fault == .bareKey { return "Bearer \(Self.text(key))" }
            let shown = fault == .foreignCertificate ? Data(repeating: 7, count: 32) : seen
            let nonce = UUID().uuidString.lowercased()
            let text = ["okplayer-2", player, Self.hex(shown), id, "\(now)", nonce, method, path,
                        Self.hex(Data(SHA256.hash(data: content ?? Data())))].joined(separator: "\n")
            let mac = Data(HMAC<SHA256>.authenticationCode(for: Data(text.utf8), using: SymmetricKey(data: key)))
            return "OKPlayer \(client).\(id).\(now).\(nonce).\(Self.text(mac))"
        }?.reply
    }

    // MARK: One request on one connection

    private final class Seen: @unchecked Sendable { var certificate: Data?; var finished = false; var received = Data() }

    private func exchange(_ method: String, _ path: String, _ content: Data?, secure: Bool = true,
                          sign: @escaping (Data) -> String? = { _ in nil }) async -> (reply: Reply, certificate: Data)? {
        // The player answers from the main queue, so nothing here waits on it.
        let queue = DispatchQueue(label: "okplayer.loopback-phone"), seen = Seen(), known = certificate
        let tls = NWProtocolTLS.Options(), options = tls.securityProtocolOptions
        sec_protocol_options_set_min_tls_protocol_version(options, .TLSv13)
        sec_protocol_options_set_tls_server_name(options, "okplayer.local")
        sec_protocol_options_set_tls_resumption_enabled(options, false)
        sec_protocol_options_set_tls_tickets_enabled(options, false)
        sec_protocol_options_set_verify_block(options, { _, trust, complete in
            let chain = SecTrustCopyCertificateChain(sec_trust_copy_ref(trust).takeRetainedValue()) as? [SecCertificate]
            seen.certificate = chain?.first.map { Data(SHA256.hash(data: SecCertificateCopyData($0) as Data)) }
            complete(seen.certificate != nil && (known == nil || known == seen.certificate))
        }, queue)
        guard let port = NWEndpoint.Port(rawValue: port) else { return nil }
        let connection = NWConnection(host: "127.0.0.1", port: port, using: secure ? NWParameters(tls: tls) : .tcp)
        return await withCheckedContinuation { continuation in
            @Sendable func finish(_ reply: Reply?) {
                guard !seen.finished else { return }
                seen.finished = true
                connection.stateUpdateHandler = nil
                connection.cancel()
                continuation.resume(returning: reply.map { ($0, seen.certificate ?? Data()) })
            }
            @Sendable func read() {
                connection.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { data, _, done, error in
                    seen.received += data ?? Data()
                    if done || error != nil { finish(Self.parse(seen.received)) } else { read() }
                }
            }
            queue.asyncAfter(deadline: .now() + 15) { finish(nil) }
            connection.stateUpdateHandler = { state in
                switch state {
                case .ready:
                    // Without a look at the certificate nothing is sent.
                    guard let certificate = secure ? seen.certificate : known else { return finish(nil) }
                    var head = "\(method) \(path) HTTP/1.1\r\nHost: okplayer.local\r\n"
                    if let authorization = sign(certificate) { head += "Authorization: \(authorization)\r\n" }
                    if let content { head += "Content-Type: application/json\r\nContent-Length: \(content.count)\r\n" }
                    connection.send(content: Data((head + "\r\n").utf8) + (content ?? Data()), completion: .idempotent)
                    read()
                // Waiting is the system's word for refused, too.
                case .waiting, .failed: finish(nil)
                default: break
                }
            }
            connection.start(queue: queue)
        }
    }

    private static func parse(_ answer: Data) -> Reply? {
        guard let end = answer.range(of: Data("\r\n\r\n".utf8)),
              let status = String(decoding: answer[..<end.lowerBound], as: UTF8.self).split(separator: " ").dropFirst().first
                .flatMap({ Int($0) }) else { return nil }
        let body = Data(answer[end.upperBound...])
        return Reply(status: status, json: (try? JSONSerialization.jsonObject(with: body) as? [String: Any]) ?? [:], body: body)
    }

    // MARK: Bytes

    private static func data(_ json: [String: Any]) -> Data { (try? JSONSerialization.data(withJSONObject: json)) ?? Data() }

    private static func hex(_ bytes: Data) -> String { bytes.map { String(format: "%02x", $0) }.joined() }

    /// base64url without padding.
    private static func text(_ bytes: Data) -> String {
        bytes.base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    private static func bytes(_ text: String) -> Data? {
        let plain = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        return Data(base64Encoded: plain + String(repeating: "=", count: (4 - plain.count % 4) % 4))
    }

    /// Lends all of them for one call of the C interface.
    private static func lend<T>(_ values: [Data], _ body: ([OkpPairingBytes]) -> T) -> T {
        let joined = [UInt8](values.reduce(Data(), +)) + [0]
        return joined.withUnsafeBufferPointer { all in
            var offset = 0
            return body(values.map { value in
                defer { offset += value.count }
                return OkpPairingBytes(data: all.baseAddress! + offset, length: value.count)
            })
        }
    }
}
