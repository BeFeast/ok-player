import COKPCore
import Foundation

struct SubtitleServicesReply: Decodable, Sendable {
    struct Row: Decodable, Sendable {
        var time, text: String
    }

    struct Release: Decodable, Identifiable, Sendable {
        let id, title, provider, language: String
        var matched: Bool?
    }
    var error, title, path: String?
    var results: [Release]?
    var notice, srt, language: String?
    var ready: Bool?
    var rows: [Row]?
    var count: Int?
    var scribe, paragraphs: Bool?
    var job, transcript: UInt64?
    var status, origin: String?
    var start, end: Double?
}

/// The handle owns a single preview. Service I/O and sidecar writes stay off the main queue.
actor SubtitleServicesClient {
    private let handle: OpaquePointer?

    init(stream: String? = nil) {
        if let stream {
            handle = stream.withCString { okp_subtitle_services_for_stream($0) }
        } else {
            handle = okp_subtitle_services_new()
        }
    }

    deinit { if let handle { okp_subtitle_services_free(handle) } }

    func request(_ bytes: Data) -> SubtitleServicesReply {
        let failure = SubtitleServicesReply(error: "Could not read the subtitle service response.")
        guard let handle,
              let raw = String(decoding: bytes, as: UTF8.self).withCString({
                  okp_subtitle_services_request(handle, $0)
              }) else { return failure }
        defer { okp_string_free(raw) }
        return (try? JSONDecoder().decode(SubtitleServicesReply.self, from: Data(String(cString: raw).utf8))) ?? failure
    }
}

/// Machine-local HTTPS route. Scribe must confirm trusted access over the same
/// connection before each operation. No account or token lives in this file.
struct ScribeRoute: Decodable {
    let server, ip: String

    static func load(from directory: URL) -> Self? {
        let file = directory.appendingPathComponent("scribe-lan.json")
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: file.path),
              attributes[.type] as? FileAttributeType == .typeRegular,
              let size = attributes[.size] as? NSNumber, size.intValue <= 2048,
              let data = try? Data(contentsOf: file),
              let route = try? JSONDecoder().decode(Self.self, from: data),
              route.server.hasPrefix("https://"), !route.ip.isEmpty else { return nil }
        return route
    }
}
