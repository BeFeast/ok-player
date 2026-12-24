import CryptoKit
import Darwin
import Foundation

/// A phone on this Mac, for the hosted scenario and the tests: one request per
/// connection, as docs/remote-protocol.md says. It never leaves 127.0.0.1.
struct LoopbackPhone {
    struct Reply {
        var status: Int
        var json: [String: Any]

        subscript(key: String) -> String? { json[key] as? String }
    }

    /// The id it pairs with.
    static let client = UUID().uuidString.lowercased()

    let port: UInt16
    var token = ""

    func get(_ path: String) async -> Reply? { await ask("GET", path, nil) }
    func post(_ path: String, _ body: [String: Any]) async -> Reply? { await ask("POST", path, body) }

    /// `nil` when nobody listens, or the player hangs up without a word.
    private func ask(_ method: String, _ path: String, _ body: [String: Any]?) async -> Reply? {
        let content = body.flatMap { try? JSONSerialization.data(withJSONObject: $0) } ?? Data()
        var head = "\(method) \(path) HTTP/1.1\r\nHost: okplayer.local\r\n"
        if !token.isEmpty {
            guard let info = await LoopbackPhone(port: port).get("/v1/info") else { return nil }
            head += "Authorization: \(signature(info, method, path, content))\r\n"
        }
        if body != nil { head += "Content-Type: application/json\r\n" }
        head += "Content-Length: \(content.count)\r\n\r\n"
        let request = Data(head.utf8) + content
        // The player answers from the main queue, so this must not wait on it.
        return await withCheckedContinuation { reply in
            DispatchQueue.global().async { reply.resume(returning: Self.exchange(request, port: port)) }
        }
    }

    /// The player takes a signature and never the token itself.
    private func signature(_ info: Reply, _ method: String, _ path: String, _ content: Data) -> String {
        let session = info.json["session"] as? [String: Any]
        let id = session?["id"] as? String ?? ""
        let now = session?["now"] as? Int ?? 0
        let nonce = UUID().uuidString
        let digest = SHA256.hash(data: content).map { String(format: "%02x", $0) }.joined()
        let text = ["okplayer-1", info["id"] ?? "", id, "\(now)", nonce, method, path, digest].joined(separator: "\n")
        let key = SymmetricKey(data: SHA256.hash(data: Data(token.utf8)))
        let mac = Data(HMAC<SHA256>.authenticationCode(for: Data(text.utf8), using: key)).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        return "OKPlayer \(Self.client).\(id).\(now).\(nonce).\(mac)"
    }

    private static func exchange(_ request: Data, port: UInt16) -> Reply? {
        let connection = socket(AF_INET, SOCK_STREAM, 0)
        guard connection >= 0 else { return nil }
        defer { Darwin.close(connection) }
        var patience = timeval(tv_sec: 15, tv_usec: 0)
        setsockopt(connection, SOL_SOCKET, SO_RCVTIMEO, &patience, socklen_t(MemoryLayout<timeval>.size))
        var quiet: Int32 = 1
        setsockopt(connection, SOL_SOCKET, SO_NOSIGPIPE, &quiet, socklen_t(MemoryLayout<Int32>.size))
        var address = sockaddr_in()
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = port.bigEndian
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        let connected = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                connect(connection, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard connected == 0, request.withUnsafeBytes({ send(connection, $0.baseAddress, $0.count, 0) }) == request.count
        else { return nil }
        var answer = Data()
        var buffer = [UInt8](repeating: 0, count: 16384)
        while case let count = recv(connection, &buffer, buffer.count, 0), count > 0 { answer += buffer[..<count] }
        guard let end = answer.range(of: Data("\r\n\r\n".utf8)),
              let status = String(decoding: answer[..<end.lowerBound], as: UTF8.self).split(separator: " ").dropFirst().first
                .flatMap({ Int($0) }) else { return nil }
        let json = try? JSONSerialization.jsonObject(with: answer[end.upperBound...]) as? [String: Any]
        return Reply(status: status, json: json ?? [:])
    }
}
