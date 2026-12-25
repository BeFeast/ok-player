import Foundation
import OkpPairing

// Swift's view of rust/crates/okp-pairing.

/// `F`: the SHA-256 of a player's certificate.
public struct Fingerprint: Hashable, Sendable {
    static let size = Int(OKP_PAIRING_FINGERPRINT_SIZE)
    let bytes: Data

    init?(bytes: Data) {
        guard bytes.count == Self.size else { return nil }
        self.bytes = Data(bytes)
    }

    init?(certificate: Data) {
        var bytes = Data(count: Self.size)
        let status = Borrowed.fields([certificate]) { fields in
            bytes.withUnsafeMutableBytes { okp_pairing_fingerprint(fields[0], $0.bindMemory(to: UInt8.self).baseAddress, $0.count) }
        }
        guard status == OkpPairingStatus_Ok else { return nil }
        self.bytes = bytes
    }

    /// As `info` writes it.
    public var hex: String { bytes.map { String(format: "%02x", $0) }.joined() }
}

/// `K`, which the phone and one player share. It lives in this one buffer and is wiped with it.
final class SecretKey: @unchecked Sendable {
    static let size = Int(OKP_PAIRING_KEY_SIZE)
    private let buffer = UnsafeMutableRawBufferPointer.allocate(byteCount: SecretKey.size, alignment: 1)

    init(_ fill: (UnsafeMutableRawBufferPointer) -> Void) {
        _ = buffer.initializeMemory(as: UInt8.self, repeating: 0)
        fill(buffer)
    }

    deinit {
        wipe(buffer)
        buffer.deallocate()
    }

    func read<T>(_ body: (UnsafeRawBufferPointer) throws -> T) rethrows -> T { try body(UnsafeRawBufferPointer(buffer)) }
}

/// Unlike an ordinary write, this one is not optimised away.
func wipe(_ buffer: UnsafeMutableRawBufferPointer) {
    if let base = buffer.baseAddress { _ = memset_s(base, buffer.count, 0, buffer.count) }
}

enum PairingFailure: Error, Equatable {
    /// Wrong code, or something between the phone and the player was changed.
    case mismatch
    case badInput
    case broken

    init(_ status: OkpPairingStatus) {
        switch status {
        case OkpPairingStatus_Mismatch: self = .mismatch
        case OkpPairingStatus_BadInput: self = .badInput
        default: self = .broken
        }
    }
}

/// The code on a player's screen: six letters, no digits.
public enum PairingCode {
    public static let length = Int(OKP_PAIRING_CODE_SIZE) - 1

    /// What the field shows for what a person typed.
    public static func normalize(_ typed: String) -> String {
        var code = [CChar](repeating: 0, count: length + 1)
        let status = Borrowed.fields([Data(typed.utf8)]) { okp_pairing_code_normalize($0[0], &code, code.count) }
        return status == OkpPairingStatus_Ok ? String(cString: code) : ""
    }
}

/// What the phone and the player must have seen alike. The bodies are kept byte for byte.
struct PairingExchange: Sendable {
    var clientID: String
    var playerID: String
    var fingerprint: Fingerprint
    var request: Data
    var response: Data

    func borrowed<T>(and more: Data..., body: (UnsafePointer<OkpPairingExchange>, [OkpPairingBytes]) -> T) -> T {
        Borrowed.fields([Data(clientID.utf8), Data(playerID.utf8), fingerprint.bytes, request, response] + more) { fields in
            var exchange = OkpPairingExchange(client_id: fields[0], player_id: fields[1], fingerprint: fields[2],
                                              request: fields[3], response: fields[4])
            return body(&exchange, Array(fields.dropFirst(5)))
        }
    }
}

/// The phone's side for one typed code. Another code needs another login.
final class PairingLogin: @unchecked Sendable {
    private var handle: OpaquePointer?
    let ke1: Data

    init(_ exchange: PairingExchange, code: String) throws {
        var handle: OpaquePointer?
        var ke1 = Data(count: Int(OKP_PAIRING_KE1_SIZE))
        let status = exchange.borrowed(and: Data(code.utf8)) { exchange, more in
            ke1.withUnsafeMutableBytes { okp_pairing_phone_start(exchange, more[0], $0.bindMemory(to: UInt8.self).baseAddress, $0.count, &handle) }
        }
        guard status == OkpPairingStatus_Ok else { throw PairingFailure(status) }
        self.handle = handle
        self.ke1 = ke1
    }

    deinit { okp_pairing_phone_free(handle) }

    /// Succeeds only if the player knows the code and saw the same exchange. The key is
    /// stored before `ke3` is sent.
    func finish(ke2: Data) throws -> (ke3: Data, key: SecretKey) {
        var ke3 = Data(count: Int(OKP_PAIRING_KE3_SIZE))
        var status = OkpPairingStatus_Internal
        let key = SecretKey { key in
            status = Borrowed.fields([ke2]) { fields in
                ke3.withUnsafeMutableBytes { out in
                    okp_pairing_phone_finish(handle, fields[0], out.bindMemory(to: UInt8.self).baseAddress, out.count,
                                             key.bindMemory(to: UInt8.self).baseAddress, key.count)
                }
            }
        }
        guard status == OkpPairingStatus_Ok else { throw PairingFailure(status) }
        return (ke3, key)
    }
}

/// The `<mac>` of a version 2 signature.
func pairingMAC(key: SecretKey, player: String, fingerprint: Fingerprint, session: String, at: UInt64, nonce: String,
                method: String, target: String, body: Data) throws -> String {
    var mac = [CChar](repeating: 0, count: Int(OKP_PAIRING_MAC_SIZE))
    let text = [player, session, nonce, method, target].map { Data($0.utf8) }
    let status = Borrowed.fields(text + [fingerprint.bytes, body]) { fields in
        var request = OkpPairingRequest(player_id: fields[0], fingerprint: fields[5], session: fields[1], at: at, nonce: fields[2],
                                        method: fields[3], target: fields[4], body: fields[6])
        return key.read { key in
            okp_pairing_sign(OkpPairingBytes(data: key.bindMemory(to: UInt8.self).baseAddress, length: key.count), &request, &mac, mac.count)
        }
    }
    guard status == OkpPairingStatus_Ok else { throw PairingFailure(status) }
    return String(cString: mac)
}

/// Lends several byte strings for one call. They lie in one buffer, which is wiped: a code can be among them.
enum Borrowed {
    static func fields<T>(_ values: [Data], _ body: ([OkpPairingBytes]) -> T) -> T {
        let buffer = UnsafeMutableRawBufferPointer.allocate(byteCount: max(1, values.reduce(0) { $0 + $1.count }), alignment: 1)
        defer {
            wipe(buffer)
            buffer.deallocate()
        }
        var offset = 0
        let fields = values.map { value in
            let slot = UnsafeMutableRawBufferPointer(rebasing: buffer[offset..<offset + value.count])
            slot.copyBytes(from: value)
            offset += value.count
            return OkpPairingBytes(data: UnsafePointer(slot.baseAddress?.assumingMemoryBound(to: UInt8.self)), length: value.count)
        }
        return body(fields)
    }
}

extension Data {
    /// base64url without padding. Padded or otherwise written text is refused.
    init?(base64url text: String) {
        guard text.utf8.allSatisfy({ $0 == 0x2D || $0 == 0x5F || (0x30...0x39).contains($0) || (0x41...0x5A).contains($0) || (0x61...0x7A).contains($0) }) else { return nil }
        let plain = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        self.init(base64Encoded: plain + String(repeating: "=", count: (4 - plain.count % 4) % 4))
    }

    var base64url: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }
}
