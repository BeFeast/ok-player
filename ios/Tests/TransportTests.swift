#if os(macOS)
import Network
import Security
import XCTest
@testable import RemoteKit

/// The real transport over loopback, against a TLS server with a certificate of its own.
final class TransportTests: XCTestCase {
    /// What a server saw. TLS bytes are counted after decryption, so nothing the phone sent can hide.
    private final class Server: @unchecked Sendable {
        enum Kind { case tls(sec_identity_t), plain(String), silent }
        private let listener: NWListener
        private let queue = DispatchQueue(label: "test.server")
        private let lock = NSLock()
        private var log: (connections: Int, names: [String], bytes: Data) = (0, [], Data())
        var seen: (connections: Int, names: [String], bytes: Data) { lock.withLock { log } }
        var endpoint: PlayerEndpoint { .address(host: "127.0.0.1", port: listener.port?.rawValue ?? 0) }

        init(_ kind: Kind, version: tls_protocol_version_t = .TLSv13) throws {
            var parameters = NWParameters.tcp
            if case .tls(let identity) = kind {
                let tls = NWProtocolTLS.Options()
                sec_protocol_options_set_local_identity(tls.securityProtocolOptions, identity)
                sec_protocol_options_set_min_tls_protocol_version(tls.securityProtocolOptions, version)
                sec_protocol_options_set_max_tls_protocol_version(tls.securityProtocolOptions, version)
                parameters = NWParameters(tls: tls)
            }
            parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
            listener = try NWListener(using: parameters)
            let started = DispatchSemaphore(value: 0)
            listener.stateUpdateHandler = { if case .ready = $0 { started.signal() } }
            listener.newConnectionHandler = { [weak self] connection in
                guard let self else { return }
                self.lock.withLock { self.log.connections += 1 }
                connection.stateUpdateHandler = { [weak connection] in
                    guard case .ready = $0, let data = connection?.metadata(definition: NWProtocolTLS.definition) as? NWProtocolTLS.Metadata else { return }
                    let name = sec_protocol_metadata_get_server_name(data.securityProtocolMetadata).map { String(cString: $0) }
                    self.lock.withLock { self.log.names.append(name ?? "") }
                }
                connection.start(queue: self.queue)
                self.read(connection, kind)
            }
            listener.start(queue: queue)
            guard started.wait(timeout: .now() + 5) == .success else { throw ConnectionFailure.timedOut }
        }

        deinit { listener.cancel() }

        private func read(_ connection: NWConnection, _ kind: Kind) {
            connection.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { data, _, done, error in
                self.lock.withLock { self.log.bytes += data ?? Data() }
                let reply: String
                switch kind {
                case .silent: return self.read(connection, kind)
                case .plain(let text): reply = text
                case .tls: reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi"
                }
                guard data != nil, error == nil else { return }
                connection.send(content: Data(reply.utf8), contentContext: .finalMessage, isComplete: true, completion: .idempotent)
            }
        }
    }

    private static let identities = Result { try (identity(), identity()) }

    /// A new self-signed ECDSA P-256 certificate, in memory only.
    private static func identity() throws -> (identity: sec_identity_t, fingerprint: Fingerprint) {
        let folder = FileManager.default.temporaryDirectory.appending(path: "tls-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        func openssl(_ arguments: String) throws {
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/openssl")
            process.arguments = arguments.split(separator: " ").map(String.init)
            process.currentDirectoryURL = folder
            process.standardError = FileHandle.nullDevice
            try process.run()
            process.waitUntilExit()
            guard process.terminationStatus == 0 else { throw CocoaError(.executableLoad) }
        }
        try openssl("ecparam -name prime256v1 -genkey -noout -out key.pem")
        try openssl("req -x509 -new -key key.pem -subj /CN=Test -days 2 -out cert.pem")
        try openssl("pkcs12 -export -inkey key.pem -in cert.pem -out both.p12 -passout pass:test")
        var options: [CFString: Any] = [kSecImportExportPassphrase: "test"]
        if #available(macOS 15, *) { options[kSecImportToMemoryOnly] = true } else { throw XCTSkip("needs macOS 15, or the key would go into a keychain") }
        var items: CFArray?
        guard SecPKCS12Import(try Data(contentsOf: folder.appending(path: "both.p12")) as CFData, options as CFDictionary, &items) == errSecSuccess,
              let first = (items as? [[CFString: Any]])?.first, let found = first[kSecImportItemIdentity] else { throw CocoaError(.fileReadCorruptFile) }
        let identity = found as! SecIdentity
        var certificate: SecCertificate?
        SecIdentityCopyCertificate(identity, &certificate)
        return (try XCTUnwrap(sec_identity_create(identity)), try XCTUnwrap(certificate.flatMap { Fingerprint(certificate: SecCertificateCopyData($0) as Data) }))
    }

    private func send(to server: Server, trust: Trust, timeout: TimeInterval = 5, asked: Counter = Counter(),
                      by transport: NetworkTransport = NetworkTransport()) async -> Result<HTTPReply, Error> {
        do {
            return .success(try await transport.sendSecurely(to: server.endpoint, trust: trust, timeout: timeout, bodyLimit: 100) { seen in
                _ = asked.next()
                return HTTPRequest(target: "/v1/state?f=" + seen.hex)
            })
        } catch { return .failure(error) }
    }

    private func failure(_ result: Result<HTTPReply, Error>) -> ConnectionFailure? {
        if case .failure(let error) = result { return error as? ConnectionFailure }
        return nil
    }

    func testTheRequestIsMadeForTheCertificateOfItsConnection() async throws {
        let (own, _) = try Self.identities.get()
        let server = try Server(.tls(own.identity))
        for trust in [Trust.first, .only(own.fingerprint)] {
            let reply = try await send(to: server, trust: trust).get()
            XCTAssertEqual(reply.response.body, Data("hi".utf8))
            XCTAssertEqual(reply.fingerprint, own.fingerprint)
            XCTAssertEqual(reply.peer?.host, "127.0.0.1")
        }
        XCTAssertTrue(String(decoding: server.seen.bytes, as: UTF8.self).hasPrefix("GET /v1/state?f=\(own.fingerprint.hex) HTTP/1.1\r\n"))
        XCTAssertEqual(server.seen.names, ["okplayer.local", "okplayer.local"], "whatever address was dialled")
    }

    func testOnlyTLS13IsSpoken() async throws {
        let (own, _) = try Self.identities.get()
        let server = try Server(.tls(own.identity), version: .TLSv12), asked = Counter()
        let result = await send(to: server, trust: .first, asked: asked)
        XCTAssertEqual(failure(result), .notSecure)
        XCTAssertEqual(asked.value, 0)
        XCTAssertEqual(server.seen.bytes, Data())
    }

    /// Check 1.
    func testAnotherCertificateGetsNotOneByte() async throws {
        let (own, other) = try Self.identities.get()
        let server = try Server(.tls(other.identity)), asked = Counter()
        let result = await send(to: server, trust: .only(own.fingerprint), asked: asked)
        XCTAssertEqual(failure(result), .otherCertificate)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(server.seen.connections, 1)
        XCTAssertEqual(server.seen.bytes, Data())
        XCTAssertEqual(asked.value, 0, "the request was not even made")
    }

    /// Check 10.
    func testEveryConnectionChecksTheCertificateAgain() async throws {
        let (own, other) = try Self.identities.get()
        let server = try Server(.tls(own.identity))
        for _ in 0..<2 { _ = try await send(to: server, trust: .only(own.fingerprint)).get() }
        let result = await send(to: server, trust: .only(other.fingerprint))
        XCTAssertEqual(failure(result), .otherCertificate, "a resumed connection would not show its certificate")
        XCTAssertEqual(server.seen.connections, 3)
    }

    /// Check 11, and the time limit.
    func testAServerWithoutTLSIsNotTakenForAnotherPlayer() async throws {
        let (own, _) = try Self.identities.get()
        let plain = try Server(.plain("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n"))
        let refused = await send(to: plain, trust: .only(own.fingerprint))
        XCTAssertEqual(failure(refused), .notSecure)
        let cut = try Server(.plain(""))
        let ended = await send(to: cut, trust: .only(own.fingerprint))
        XCTAssertEqual(failure(ended), .notSecure)
        let mute = try Server(.silent), begin = Date()
        let silent = await send(to: mute, trust: .only(own.fingerprint), timeout: 0.5)
        XCTAssertEqual(failure(silent), .timedOut)
        XCTAssertLessThan(Date().timeIntervalSince(begin), 4)
        for server in [plain, cut] { XCTAssertFalse(String(decoding: server.seen.bytes, as: UTF8.self).contains("GET ")) }
    }

    /// If the system ever skipped the check, there would be no fingerprint, and the transport sends nothing without one.
    func testAConnectionWhoseCertificateWasNotCheckedCarriesNothing() async throws {
        let (own, _) = try Self.identities.get()
        var careless = NetworkTransport()
        careless.verify = { _, _ in true }
        for trust in [Trust.first, .only(own.fingerprint)] {
            let server = try Server(.tls(own.identity)), asked = Counter()
            let result = await send(to: server, trust: trust, asked: asked, by: careless)
            XCTAssertEqual(failure(result), .notSecure)
            try await Task.sleep(for: .milliseconds(100))
            XCTAssertEqual(asked.value, 0)
            XCTAssertEqual(server.seen.bytes, Data())
        }
    }

    func testARequestDoesNotWaitForTheEndOfTheHandshakeToBeConfirmed() throws {
        for tls in [NWProtocolTLS.Options(), nil] {
            let options = NetworkTransport.parameters(tls: tls).defaultProtocolStack.transportProtocol
            XCTAssertTrue(try XCTUnwrap(options as? NWProtocolTCP.Options).noDelay)
        }
    }

    func testWithoutACheckThereIsNoFingerprint() throws {
        let known = try XCTUnwrap(Fingerprint(certificate: Data([1])))
        XCTAssertNil(CertificateCheck(.first).fingerprint)
        XCTAssertFalse(CertificateCheck(.first).refused)
        let missing = CertificateCheck(.first)
        XCTAssertFalse(missing.answer(certificate: nil))
        XCTAssertNil(missing.fingerprint)
        let wrong = CertificateCheck(.only(known))
        XCTAssertFalse(wrong.answer(certificate: Data([2])))
        XCTAssertNil(wrong.fingerprint)
        XCTAssertTrue(wrong.refused)
    }
}
#endif
