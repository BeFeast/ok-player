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
    /// The name of the viewer's own file, of which `srt` is a copy.
    var name: String?
    var ready: Bool?
    var rows: [Row]?
    var count: Int?
    var scribe, paragraphs: Bool?
    var job, transcript: UInt64?
    /// The job that this video has at Scribe already. Nothing is sent a second time.
    var known: UInt64?
    /// Whether the player will find the job again after it was closed.
    var remembered: Bool?
    /// Whether the text can also come after a restart. A token is kept only while the player runs.
    var lasting: Bool?
    /// Scribe may have this video already: `unsure`, or `silent` for a job without an answer.
    /// `failed` when an earlier job brought no text. The core says in `message` what is known.
    var doubt, message: String?
    var status, origin: String?
    var start, end: Double?
}

/// Stops the window's running transcription audio fetch or upload. Safe from
/// the main queue while the client's worker blocks in a request.
final class TranscriptionCancel: @unchecked Sendable {
    private let token: OpaquePointer

    init?(_ handle: OpaquePointer?) {
        guard let handle, let token = okp_subtitle_services_cancel_token(handle) else { return nil }
        self.token = token
    }

    /// One of its own, for the questions about the remembered jobs.
    init?() {
        guard let token = okp_transcription_cancel_new() else { return nil }
        self.token = token
    }

    func fire() { okp_transcription_cancel(token) }

    func use<T>(_ body: (OpaquePointer) -> T) -> T { body(token) }

    deinit { okp_transcription_cancel_free(token) }
}

/// The handle owns a single preview. Service I/O and sidecar writes stay off the main queue.
actor SubtitleServicesClient {
    private let handle: OpaquePointer?
    let canceller: TranscriptionCancel?

    init(stream: String? = nil) {
        if let stream {
            handle = stream.withCString { okp_subtitle_services_for_stream($0) }
        } else {
            handle = okp_subtitle_services_new()
        }
        canceller = TranscriptionCancel(handle)
    }

    /// The playing YouTube video. The audio is fetched with the session's
    /// extractor, without the YouTube sign-in or cookies.
    init(youtube session: OpaquePointer?, page: String, title: String, directory: String? = nil) {
        if let session, !page.utf8.contains(0), !title.utf8.contains(0) {
            handle = page.withCString { page in
                title.withCString { okp_subtitle_services_for_youtube(session, page, $0) }
            }
        } else {
            handle = nil
        }
        if let handle, let directory {
            directory.withCString { okp_subtitle_services_remember(handle, $0) }
        }
        canceller = TranscriptionCancel(handle)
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
