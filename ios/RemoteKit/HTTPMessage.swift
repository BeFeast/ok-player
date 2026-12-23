import Foundation

public enum HTTPError: Error, Equatable, Sendable {
    case malformed
    case tooLarge
    case badTarget
}

/// One HTTP/1.1 request as the protocol wants it: a fixed Host, a Content-Length body, one per connection.
public struct HTTPRequest: Equatable, Sendable {
    public static let sizeLimit = 64 * 1024

    public var method: String
    public var target: String
    /// A signature. It has a space, so it is checked apart from the target.
    public var authorization: String?
    public var body: Data?

    public init(method: String = "GET", target: String, authorization: String? = nil, body: Data? = nil) {
        self.method = method
        self.target = target
        self.authorization = authorization
        self.body = body
    }

    /// `path?name=value`, with every reserved character of a value escaped.
    public static func target(_ path: String, _ query: [(String, String?)] = []) -> String {
        let pairs = query.compactMap { name, value in value.map { "\(name)=\(escape($0))" } }
        return pairs.isEmpty ? path : path + "?" + pairs.joined(separator: "&")
    }

    private static let unreserved = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")

    private static func escape(_ text: String) -> String {
        text.addingPercentEncoding(withAllowedCharacters: unreserved) ?? ""
    }

    public func encoded() throws -> Data {
        // A target can come from the player (artwork), so it must not be able to add header lines.
        guard target.hasPrefix("/"), !target.hasPrefix("//"), Self.isPlain(target), Self.isPlain((authorization ?? "").replacingOccurrences(of: " ", with: "")) else {
            throw HTTPError.badTarget
        }
        var head = "\(method) \(target) HTTP/1.1\r\nHost: okplayer.local\r\nAccept: */*\r\nConnection: close\r\n"
        if let authorization { head += "Authorization: \(authorization)\r\n" }
        if let body { head += "Content-Type: application/json\r\nContent-Length: \(body.count)\r\n" }
        let data = Data((head + "\r\n").utf8) + (body ?? Data())
        guard data.count <= Self.sizeLimit else { throw HTTPError.tooLarge }
        return data
    }

    private static func isPlain(_ text: String) -> Bool {
        text.utf8.allSatisfy { $0 > 0x20 && $0 < 0x7F }
    }
}

public struct HTTPResponse: Equatable, Sendable {
    public var status: Int
    public var headers: [String: String]
    public var body: Data

    public init(status: Int, headers: [String: String] = [:], body: Data = Data()) {
        self.status = status
        self.headers = headers
        self.body = body
    }
}

/// Collects bytes until one whole response is there. Refuses chunked bodies,
/// missing or conflicting lengths and anything above the limits.
public struct ResponseParser: Sendable {
    static let headLimit = 16 * 1024
    private let bodyLimit: Int
    private var buffer = Data()
    private var head: (status: Int, headers: [String: String], length: Int)?

    public init(bodyLimit: Int) { self.bodyLimit = bodyLimit }

    /// The response once complete, nil while more bytes are needed.
    public mutating func append(_ bytes: Data) throws -> HTTPResponse? {
        buffer.append(bytes)
        if head == nil {
            guard let end = buffer.range(of: Data("\r\n\r\n".utf8)) else {
                if buffer.count > Self.headLimit { throw HTTPError.tooLarge }
                return nil
            }
            guard end.lowerBound - buffer.startIndex <= Self.headLimit else { throw HTTPError.tooLarge }
            head = try Self.parseHead(buffer[..<end.lowerBound], bodyLimit: bodyLimit)
            buffer = Data(buffer[end.upperBound...])
        }
        guard let head, buffer.count >= head.length else { return nil }
        return HTTPResponse(status: head.status, headers: head.headers, body: Data(buffer.prefix(head.length)))
    }

    private static func parseHead(_ bytes: Data, bodyLimit: Int) throws -> (Int, [String: String], Int) {
        guard let text = String(data: bytes, encoding: .utf8) else { throw HTTPError.malformed }
        var lines = text.components(separatedBy: "\r\n")
        let first = lines.removeFirst().split(separator: " ", maxSplits: 2)
        guard first.count >= 2, first[0].hasPrefix("HTTP/1."), first[1].count == 3, let status = Int(first[1]), status >= 200 else {
            throw HTTPError.malformed
        }
        var headers: [String: String] = [:]
        for line in lines {
            guard let colon = line.firstIndex(of: ":") else { throw HTTPError.malformed }
            let name = line[..<colon].lowercased()
            let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            if name == "content-length", let known = headers[name], known != value { throw HTTPError.malformed }
            headers[name] = value
        }
        guard headers["transfer-encoding"] == nil else { throw HTTPError.malformed }
        if status == 204 { return (status, headers, 0) }
        guard let value = headers["content-length"], !value.isEmpty, value.utf8.allSatisfy({ (0x30...0x39).contains($0) }) else {
            throw HTTPError.malformed
        }
        guard let length = Int(value), length <= bodyLimit else { throw HTTPError.tooLarge }
        return (status, headers, length)
    }
}
