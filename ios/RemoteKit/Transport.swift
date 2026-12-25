import Foundation
import Network
import Security

/// Where a player may answer: a Bonjour service that was just seen, or an address.
public enum PlayerEndpoint: Hashable, Sendable {
    case service(name: String, type: String, domain: String)
    case address(host: String, port: UInt16)

    public init(_ address: PlayerAddress) { self = .address(host: address.host, port: address.port) }

    var network: NWEndpoint {
        switch self {
        case .service(let name, let type, let domain):
            return .service(name: name, type: type, domain: domain, interface: nil)
        case .address(let host, let port):
            return .hostPort(host: NWEndpoint.Host(host), port: NWEndpoint.Port(rawValue: port) ?? 44650)
        }
    }
}

public enum ConnectionFailure: Error, Equatable, Sendable {
    /// The computer answered, but nothing listens there.
    case refused
    case timedOut
    case unreachable
    case nameNotFound
    case localNetworkDenied
    /// The connection closed before a whole reply arrived.
    case closed
    /// TLS opened, but with another certificate than the one this phone knows. Nothing was sent.
    case otherCertificate
    /// Something answered, but not with TLS. Nothing was sent.
    case notSecure

    static func from(_ error: NWError, path: NWPath?) -> ConnectionFailure {
        if path?.unsatisfiedReason == .localNetworkDenied { return .localNetworkDenied }
        switch error {
        case .posix(.ECONNREFUSED): return .refused
        case .posix(.ETIMEDOUT): return .timedOut
        case .posix(.ECONNRESET), .posix(.EPIPE), .posix(.ENOTCONN): return .closed
        case .dns(let code): return isPolicyDenied(code) ? .localNetworkDenied : .nameNotFound
        case .tls: return .notSecure
        default: return .unreachable
        }
    }

    /// kDNSServiceErr_PolicyDenied: the user did not allow Local Network.
    static func isPolicyDenied(_ code: DNSServiceErrorType) -> Bool { code == -65570 }
}

public struct HTTPReply: Sendable {
    public var response: HTTPResponse
    /// The address that answered, to remember for later.
    public var peer: PlayerAddress?
    /// The certificate of this connection. Nil over plain HTTP.
    public var fingerprint: Fingerprint?

    public init(response: HTTPResponse, peer: PlayerAddress? = nil, fingerprint: Fingerprint? = nil) {
        self.response = response
        self.peer = peer
        self.fingerprint = fingerprint
    }
}

/// Which certificate a connection may have.
public enum Trust: Equatable, Sendable {
    /// The first connection of a pairing, which tells the fingerprint.
    case first
    case only(Fingerprint)

    func accepts(_ seen: Fingerprint) -> Bool {
        switch self {
        case .first: return true
        case .only(let known): return seen == known
        }
    }
}

/// What the certificate check of one connection saw and answered. Errors are read from here,
/// because the system reports a refused certificate like a damaged one.
final class CertificateCheck: @unchecked Sendable {
    private let trust: Trust
    private let lock = NSLock()
    private var record: (seen: Fingerprint, accepted: Bool)?

    init(_ trust: Trust) { self.trust = trust }

    func answer(certificate: Data?) -> Bool {
        guard let seen = certificate.flatMap(Fingerprint.init(certificate:)) else { return false }
        let accepted = trust.accepts(seen)
        lock.withLock { record = (seen, accepted) }
        return accepted
    }

    /// Nil until a certificate was checked and accepted. Without it nothing may be sent.
    var fingerprint: Fingerprint? { lock.withLock { record.flatMap { $0.accepted ? $0.seen : nil } } }
    var refused: Bool { lock.withLock { record?.accepted == false } }
}

public protocol Transport: Sendable {
    /// Plain HTTP, as in version 1.
    func send(_ request: HTTPRequest, to endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) async throws -> HTTPReply
    /// HTTP inside TLS 1.3. `request` is made after the handshake, for the certificate of this very connection.
    func sendSecurely(to endpoint: PlayerEndpoint, trust: Trust, timeout: TimeInterval, bodyLimit: Int,
                      request: @escaping @Sendable (Fingerprint) throws -> HTTPRequest) async throws -> HTTPReply
}

/// HTTP over NWConnection. App Transport Security blocks cleartext URLSession
/// requests to 100.64.0.0/10, and has no place for a player's own certificate.
public struct NetworkTransport: Transport {
    /// Answers for the certificate of a connection. Only a test puts something else here.
    var verify: @Sendable (CertificateCheck, Data?) -> Bool = { $0.answer(certificate: $1) }

    public init() {}

    public func send(_ request: HTTPRequest, to endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) async throws -> HTTPReply {
        let bytes = try request.encoded()
        return try await Exchange(tls: nil, endpoint: endpoint, timeout: timeout, bodyLimit: bodyLimit) { _ in bytes }.run()
    }

    public func sendSecurely(to endpoint: PlayerEndpoint, trust: Trust, timeout: TimeInterval, bodyLimit: Int,
                             request: @escaping @Sendable (Fingerprint) throws -> HTTPRequest) async throws -> HTTPReply {
        let check = CertificateCheck(trust)
        return try await Exchange(tls: (check, Self.tls(check, verify: verify)), endpoint: endpoint, timeout: timeout, bodyLimit: bodyLimit) { seen in
            guard let seen else { throw ConnectionFailure.notSecure }
            return try request(seen).encoded()
        }.run()
    }

    /// TLS 1.3 only. Without tickets and resumption every connection shows its certificate. The name, the dates and
    /// the issuer do not count: the certificate is the player's own, and the phone's clock may be wrong.
    private static func tls(_ check: CertificateCheck, verify: @escaping @Sendable (CertificateCheck, Data?) -> Bool) -> NWProtocolTLS.Options {
        let tls = NWProtocolTLS.Options(), options = tls.securityProtocolOptions
        sec_protocol_options_set_min_tls_protocol_version(options, .TLSv13)
        sec_protocol_options_set_max_tls_protocol_version(options, .TLSv13)
        sec_protocol_options_set_tls_server_name(options, "okplayer.local")
        sec_protocol_options_set_tls_resumption_enabled(options, false)
        sec_protocol_options_set_tls_tickets_enabled(options, false)
        sec_protocol_options_set_verify_block(options, { _, presented, complete in
            let chain = SecTrustCopyCertificateChain(sec_trust_copy_ref(presented).takeRetainedValue()) as? [SecCertificate]
            complete(verify(check, chain?.first.map { SecCertificateCopyData($0) as Data }))
        }, DispatchQueue(label: "okplayer.remote.certificate"))
        return tls
    }

    static func parameters(tls: NWProtocolTLS.Options?) -> NWParameters {
        let parameters = tls.map { NWParameters(tls: $0) } ?? .tcp
        // The player listens on IPv4 only.
        (parameters.defaultProtocolStack.internetProtocol as? NWProtocolIP.Options)?.version = .v4
        // Or the request waits until the player has confirmed the end of the handshake: about 40 ms on Linux.
        (parameters.defaultProtocolStack.transportProtocol as? NWProtocolTCP.Options)?.noDelay = true
        return parameters
    }
}

/// One request on one connection. All state lives on `queue`.
private final class Exchange: @unchecked Sendable {
    private let queue = DispatchQueue(label: "okplayer.remote.exchange")
    private let connection: NWConnection
    /// Nil for plain HTTP.
    private let check: CertificateCheck?
    private let bytes: @Sendable (Fingerprint?) throws -> Data
    private let timeout: TimeInterval
    private var parser: ResponseParser
    private var continuation: CheckedContinuation<HTTPReply, Error>?
    private var finished = false
    private var sent = false

    init(tls: (check: CertificateCheck, options: NWProtocolTLS.Options)?, endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int,
         bytes: @escaping @Sendable (Fingerprint?) throws -> Data) {
        check = tls?.check
        self.bytes = bytes
        self.timeout = timeout
        parser = ResponseParser(bodyLimit: bodyLimit)
        connection = NWConnection(to: endpoint.network, using: NetworkTransport.parameters(tls: tls?.options))
    }

    func run() async throws -> HTTPReply {
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                queue.async {
                    guard !self.finished else { return continuation.resume(throwing: CancellationError()) }
                    self.continuation = continuation
                    self.start()
                }
            }
        } onCancel: {
            queue.async { self.finish(.failure(CancellationError())) }
        }
    }

    private func start() {
        queue.asyncAfter(deadline: .now() + timeout) { [weak self] in self?.finish(.failure(ConnectionFailure.timedOut)) }
        connection.stateUpdateHandler = { [weak self] state in
            guard let self, !self.finished else { return }
            switch state {
            case .ready:
                guard !self.sent else { return }
                self.sent = true
                let bytes: Data
                // Throws when the certificate was not checked, whatever the reason. Then nothing is sent.
                do { bytes = try self.bytes(self.check?.fingerprint) } catch { return self.finish(.failure(error)) }
                self.connection.send(content: bytes, completion: .contentProcessed { [weak self] error in
                    if let error { self?.fail(error) }
                })
                self.receive()
            // Waiting means the system would try again on its own; the reconnect policy does that instead.
            case .waiting(let error), .failed(let error): self.fail(error)
            default: break
            }
        }
        connection.start(queue: queue)
    }

    private func receive() {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { [weak self] data, _, done, error in
            guard let self, !self.finished else { return }
            do {
                if let data, let response = try self.parser.append(data) {
                    return self.finish(.success(HTTPReply(response: response, peer: self.peer, fingerprint: self.check?.fingerprint)))
                }
            } catch {
                return self.finish(.failure(error))
            }
            if let error { return self.fail(error) }
            if done { return self.finish(.failure(ConnectionFailure.closed)) }
            self.receive()
        }
    }

    private var peer: PlayerAddress? {
        guard case .hostPort(let host, let port)? = connection.currentPath?.remoteEndpoint, case .ipv4(let address) = host else { return nil }
        let text = "\(address)".split(separator: "%").first.map(String.init) ?? ""
        return PlayerAddress(host: text, port: port.rawValue)
    }

    private func fail(_ error: NWError) {
        if check?.refused == true { return finish(.failure(ConnectionFailure.otherCertificate)) }
        finish(.failure(ConnectionFailure.from(error, path: connection.currentPath)))
    }

    private func finish(_ result: Result<HTTPReply, Error>) {
        guard !finished else { return }
        finished = true
        connection.stateUpdateHandler = nil
        connection.cancel()
        continuation?.resume(with: result)
        continuation = nil
    }
}
