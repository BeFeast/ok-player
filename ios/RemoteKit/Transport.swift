import Foundation
import Network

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

    static func from(_ error: NWError, path: NWPath?) -> ConnectionFailure {
        if path?.unsatisfiedReason == .localNetworkDenied { return .localNetworkDenied }
        switch error {
        case .posix(.ECONNREFUSED): return .refused
        case .posix(.ETIMEDOUT): return .timedOut
        case .posix(.ECONNRESET), .posix(.EPIPE), .posix(.ENOTCONN): return .closed
        case .dns(let code): return isPolicyDenied(code) ? .localNetworkDenied : .nameNotFound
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

    public init(response: HTTPResponse, peer: PlayerAddress? = nil) {
        self.response = response
        self.peer = peer
    }
}

public protocol Transport: Sendable {
    func send(_ request: HTTPRequest, to endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) async throws -> HTTPReply
}

/// HTTP over NWConnection. App Transport Security blocks cleartext URLSession
/// requests to 100.64.0.0/10, and this is also where a pinned TLS key goes later.
public struct NetworkTransport: Transport {
    public init() {}

    public func send(_ request: HTTPRequest, to endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) async throws -> HTTPReply {
        let exchange = Exchange(bytes: try request.encoded(), endpoint: endpoint, timeout: timeout, bodyLimit: bodyLimit)
        return try await exchange.run()
    }
}

/// One request on one connection. All state lives on `queue`.
private final class Exchange: @unchecked Sendable {
    private let queue = DispatchQueue(label: "okplayer.remote.exchange")
    private let connection: NWConnection
    private let bytes: Data
    private let timeout: TimeInterval
    private var parser: ResponseParser
    private var continuation: CheckedContinuation<HTTPReply, Error>?
    private var finished = false
    private var sent = false

    init(bytes: Data, endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) {
        self.bytes = bytes
        self.timeout = timeout
        parser = ResponseParser(bodyLimit: bodyLimit)
        let parameters = NWParameters.tcp
        // The player listens on IPv4 only.
        (parameters.defaultProtocolStack.internetProtocol as? NWProtocolIP.Options)?.version = .v4
        connection = NWConnection(to: endpoint.network, using: parameters)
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
                self.connection.send(content: self.bytes, completion: .contentProcessed { [weak self] error in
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
                    return self.finish(.success(HTTPReply(response: response, peer: self.peer)))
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
