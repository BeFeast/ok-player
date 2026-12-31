import COKPCore
import Foundation

struct SavedPlaylist: Identifiable, Codable, Equatable, Sendable {
    let id: UUID
    let label: String
    let content: SavedPlaylistContent
}

struct SavedPlaylistEntry: Codable, Equatable, Sendable {
    let label: String
    let source: SavedPlaylistSource

    static func validLabel(_ label: String) -> Bool {
        !label.utf8.contains(0) && label.withCString { okp_playlist_valid_label($0) }
    }

    func withSafeLabel(at index: Int) -> SavedPlaylistEntry {
        let fallback: String
        var isURLFragment = false
        switch source {
        case .local: fallback = "Local video"
        case .youtube(let url):
            fallback = "YouTube video"
            // An untitled URL can be published as a trailing part of its page.
            isURLFragment = label.contains("?") && url.hasSuffix(label)
        case .jellyfin: fallback = "Jellyfin title"
        }
        guard Self.validLabel(label), !isURLFragment else {
            return SavedPlaylistEntry(label: "\(fallback) \(index + 1)", source: source)
        }
        return self
    }
}

// The core tags its enums with a flat "kind" field. Keep associated values
// typed on the Swift side so a link can never double as a queue snapshot.
enum SavedPlaylistContent: Codable, Equatable, Sendable {
    case original(url: String)
    case snapshot(entries: [SavedPlaylistEntry])

    private enum Keys: CodingKey { case kind, url, entries }
    private enum Kind: String, Codable { case original, snapshot }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: Keys.self)
        switch try values.decode(Kind.self, forKey: .kind) {
        case .original: self = .original(url: try values.decode(String.self, forKey: .url))
        case .snapshot: self = .snapshot(entries: try values.decode([SavedPlaylistEntry].self, forKey: .entries))
        }
    }

    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: Keys.self)
        switch self {
        case .original(let url):
            try values.encode(Kind.original, forKey: .kind)
            try values.encode(url, forKey: .url)
        case .snapshot(let entries):
            try values.encode(Kind.snapshot, forKey: .kind)
            try values.encode(entries, forKey: .entries)
        }
    }
}

enum SavedPlaylistSource: Codable, Equatable, Sendable {
    case local(path: String)
    case youtube(url: String)
    case jellyfin(profile: String, item: UUID, edition: String)

    private enum Keys: CodingKey { case kind, path, url, profile, item, edition }
    private enum Kind: String, Codable { case local, youtube, jellyfin }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: Keys.self)
        switch try values.decode(Kind.self, forKey: .kind) {
        case .local: self = .local(path: try values.decode(String.self, forKey: .path))
        case .youtube: self = .youtube(url: try values.decode(String.self, forKey: .url))
        case .jellyfin:
            self = .jellyfin(profile: try values.decode(String.self, forKey: .profile),
                             item: try values.decode(UUID.self, forKey: .item),
                             edition: try values.decode(String.self, forKey: .edition))
        }
    }

    func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: Keys.self)
        switch self {
        case .local(let path):
            try values.encode(Kind.local, forKey: .kind)
            try values.encode(path, forKey: .path)
        case .youtube(let url):
            try values.encode(Kind.youtube, forKey: .kind)
            try values.encode(url, forKey: .url)
        case .jellyfin(let profile, let item, let edition):
            try values.encode(Kind.jellyfin, forKey: .kind)
            try values.encode(profile, forKey: .profile)
            try values.encode(item, forKey: .item)
            try values.encode(edition, forKey: .edition)
        }
    }
}

/// Serializes this profile's storage operations off the main actor.
actor SavedPlaylistStore {
    enum Failure: String, Decodable, LocalizedError {
        case invalidInput, invalidData, missing, unavailable
        case resolverMissing, playlistUnavailable, playlistTooLong

        var errorDescription: String? {
            switch self {
            case .invalidInput: return "Check the playlist name and sources. Only reusable media links can be saved."
            case .invalidData: return "The playlist library could not be read. Your saved file was left unchanged."
            case .missing: return "This playlist is no longer in your library."
            case .unavailable: return "The playlist library is unavailable. Try again."
            case .resolverMissing: return "YouTube playlist details require yt-dlp, which is currently unavailable."
            case .playlistUnavailable: return "Could not read this playlist. Check that it is public or unlisted."
            case .playlistTooLong: return "This playlist has more than 500 entries. Choose a shorter playlist."
            }
        }
    }

    private struct Request: Encodable {
        let op: String
        var id: UUID?
        var label: String?
        var url: String?
        var entries: [SavedPlaylistEntry]?
    }

    private struct ErrorReply: Decodable { let error: Failure }

    private let configDirectory: URL

    init(configDirectory: URL) {
        self.configDirectory = configDirectory
    }

    func load() throws -> [SavedPlaylist] {
        try execute(Request(op: "load"))
    }

    @discardableResult
    func saveOriginal(label: String, url: String) throws -> UUID {
        try execute(Request(op: "saveOriginal", label: label, url: url))
    }

    @discardableResult
    func saveSnapshot(label: String, entries: [SavedPlaylistEntry]) throws -> UUID {
        try execute(Request(op: "saveSnapshot", label: label, entries: entries))
    }

    func replaceSnapshot(id: UUID, entries: [SavedPlaylistEntry]) throws {
        let replaced: Bool = try execute(Request(op: "replaceSnapshot", id: id, entries: entries))
        guard replaced else { throw Failure.unavailable }
    }

    func append(id: UUID, entries: [SavedPlaylistEntry]) throws {
        let added: Bool = try execute(Request(op: "appendSnapshot", id: id, entries: entries))
        guard added else { throw Failure.unavailable }
    }

    func remove(id: UUID) throws {
        let removed: Bool = try execute(Request(op: "remove", id: id))
        guard removed else { throw Failure.unavailable }
    }

    // A slow network lookup must not delay a local library edit. Rust owns
    // the subprocess and permits concurrent cancellation of just this one
    // request. Both closures retain the handle until they finish.
    private final class Preview: @unchecked Sendable {
        let handle = okp_playlist_preview_new()
        deinit { okp_playlist_preview_free(handle) }
    }

    static func previewOriginal(url: String) async throws -> [SavedPlaylistEntry] {
        try await previewOriginal(url: url, dataDirectory: URL(fileURLWithPath: SessionConfig.forApp().dataDir))
    }

    static func previewOriginal(url: String, dataDirectory: URL) async throws -> [SavedPlaylistEntry] {
        try Task.checkCancellation()
        guard dataDirectory.isFileURL, !dataDirectory.path.utf8.contains(0),
              !url.utf8.contains(0) else { throw Failure.invalidInput }
        let preview = Preview()
        let result: Result<[SavedPlaylistEntry], Error> = await withTaskCancellationHandler {
            await withCheckedContinuation { reply in
                DispatchQueue.global(qos: .utility).async {
                    let raw = dataDirectory.path.withCString { path in
                        url.withCString { okp_playlist_preview_request(preview.handle, path, $0) }
                    }
                    reply.resume(returning: Result { try decode(raw) })
                }
            }
        } onCancel: {
            okp_playlist_preview_cancel(preview.handle)
        }
        try Task.checkCancellation()
        return try result.get()
    }

    private func execute<Result: Decodable>(_ request: Request) throws -> Result {
        try Task.checkCancellation()
        guard configDirectory.isFileURL, !configDirectory.path.utf8.contains(0),
              let bytes = try? JSONEncoder().encode(request) else { throw Failure.invalidInput }
        try Task.checkCancellation()
        let raw = configDirectory.path.withCString { path in
            String(decoding: bytes, as: UTF8.self).withCString { okp_playlist_library_request(path, $0) }
        }
        return try Self.decode(raw)
    }

    private static func decode<Result: Decodable>(_ raw: UnsafeMutablePointer<CChar>?) throws -> Result {
        guard let raw else { throw Failure.unavailable }
        defer { okp_string_free(raw) }
        let data = Data(bytes: raw, count: strlen(raw))
        let decoder = JSONDecoder()
        if let result = try? decoder.decode(Result.self, from: data) { return result }
        if let reply = try? decoder.decode(ErrorReply.self, from: data) { throw reply.error }
        throw Failure.unavailable
    }
}
