import XCTest
@testable import RemoteKit

/// The shared test data of rust/crates/okp-pairing.
final class VectorTests: XCTestCase {
    private struct Vectors: Decodable {
        struct Request: Decodable {
            var key, player_id, certificate_utf8, fingerprint, session, nonce, method, target, body_utf8, mac: String
            var at: UInt64
        }
        struct Code: Decodable { var typed, code: String }
        var requests: [Request]
        var codes: [Code]
    }

    private func vectors() throws -> Vectors {
        let file = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appending(path: "../../rust/crates/okp-pairing/tests/vectors.json").standardized
        return try JSONDecoder().decode(Vectors.self, from: Data(contentsOf: file))
    }

    private func bytes(_ hex: String) -> Data {
        Data(stride(from: 0, to: hex.count, by: 2).map { UInt8(hex.dropFirst($0).prefix(2), radix: 16)! })
    }

    func testFingerprintsAndSignatures() throws {
        let requests = try vectors().requests
        XCTAssertGreaterThanOrEqual(requests.count, 5)
        for request in requests {
            let fingerprint = try XCTUnwrap(Fingerprint(certificate: Data(request.certificate_utf8.utf8)))
            XCTAssertEqual(fingerprint.hex, request.fingerprint)
            let key = SecretKey { $0.copyBytes(from: bytes(request.key)) }
            let signer = try Signer(phone: "phone", key: key, player: PlayerInfo(id: request.player_id, name: "", session: .init(id: request.session, now: 0)))
            let header = try signer.header(for: HTTPRequest(method: request.method, target: request.target, body: Data(request.body_utf8.utf8)),
                                           on: fingerprint, session: request.session, at: Int64(request.at), nonce: request.nonce)
            XCTAssertEqual(header, "OKPlayer phone.\(request.session).\(request.at).\(request.nonce).\(request.mac)")
        }
    }

    func testTheCodeFieldKeepsOnlyLettersOfACode() throws {
        let codes = try vectors().codes
        XCTAssertGreaterThanOrEqual(codes.count, 10)
        for code in codes { XCTAssertEqual(PairingCode.normalize(code.typed), code.code, code.typed) }
        XCTAssertEqual(PairingCode.length, 6)
    }

    func testAKeyNeverSignsWithoutTLSAndATokenNeverInIt() throws {
        let info = PlayerInfo(id: "p1", name: "", session: .init(id: "s1", now: 0))
        let request = HTTPRequest(target: "/v1/state")
        XCTAssertThrowsError(try Signer(phone: "phone", key: SecretKey { _ in }, player: info).sign(request))
        XCTAssertThrowsError(try Signer(phone: "phone", token: "secret", player: info).sign(request, on: Fingerprint(certificate: Data([1]))))
    }

    func testAStoredKeyComesBackAndNothingElseDoes() throws {
        let key = PlayerKey(key: SecretKey { $0.copyBytes(from: Data((0..<32).map { UInt8($0) })) }, fingerprint: try XCTUnwrap(Fingerprint(certificate: Data([7]))),
                            created: Date(timeIntervalSince1970: 1_800_000_000))
        let stored = key.stored(pending: true)
        let back = try XCTUnwrap(PlayerKey(stored: stored))
        XCTAssertEqual(back.fingerprint, key.fingerprint)
        XCTAssertEqual(back.created, key.created)
        XCTAssertEqual(back.key.read { Data($0) }, Data((0..<32).map { UInt8($0) }))
        XCTAssertNil(PlayerKey(stored: stored.dropLast()))
        XCTAssertNil(PlayerKey(stored: Data([1]) + stored.dropFirst()))
    }

    func testBase64WithoutPadding() {
        for bytes in [Data(), Data([255]), Data([251, 255]), Data((0..<96).map { UInt8($0) })] {
            XCTAssertEqual(Data(base64url: bytes.base64url), bytes)
            XCTAssertFalse(bytes.base64url.contains { "+/=".contains($0) })
        }
        XCTAssertNil(Data(base64url: "ab=="))
        XCTAssertNil(Data(base64url: "a+b/"))
    }
}
