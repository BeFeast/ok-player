import COKPCore
import Foundation
import Observation

struct JellyfinSubtitleTrack: Decodable, Equatable, Identifiable, Sendable {
    let index: Int32
    let language: String
    var id: Int32 { index }

    var label: String {
        switch language {
        case "und": return "Track \(index)"
        case "ru", "rus": return "Русский"
        case "he", "heb": return "עברית"
        default: return Locale(identifier: "en").localizedString(forLanguageCode: language) ?? language.uppercased()
        }
    }
}

struct JellyfinSubtitleReply: Decodable, Sendable {
    var tracks: [JellyfinSubtitleTrack]?
    var srt: String?

    static func read(_ location: String, _ index: Int32) async -> Self? {
        guard !location.utf8.contains(0), !Task.isCancelled else { return nil }
        return await Task.detached(priority: .userInitiated) {
            location.withCString { address -> Self? in
                guard let raw = okp_jellyfin_subtitles(address, index) else { return nil }
                defer { okp_string_free(raw) }
                return try? JSONDecoder().decode(Self.self, from: Data(bytes: raw, count: strlen(raw)))
            }
        }.value
    }
}

/// The original name, server paths and movie identity never enter the filesystem.
final class JellyfinSubtitleFile: Sendable {
    let url: URL
    /// The server's number of the track; negative for a track that is not the server's.
    let index: Int32
    let language: String

    private init(url: URL, track: JellyfinSubtitleTrack) {
        self.url = url
        index = track.index
        language = track.language
    }

    private static func create(_ srt: String, for track: JellyfinSubtitleTrack) -> JellyfinSubtitleFile? {
        let files = FileManager.default
        let folder = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        guard (2...3).contains(track.language.utf8.count),
              track.language.allSatisfy({ $0.isASCII && $0.isLowercase }) else { return nil }
        let url = folder.appendingPathComponent("Jellyfin-\(track.index).\(track.language).srt")
        do {
            try files.createDirectory(at: folder, withIntermediateDirectories: false,
                                      attributes: [.posixPermissions: 0o700])
        } catch {
            return nil
        }
        guard files.createFile(atPath: url.path, contents: Data(srt.utf8),
                               attributes: [.posixPermissions: 0o600]) else {
            try? files.removeItem(at: folder)
            return nil
        }
        return JellyfinSubtitleFile(url: url, track: track)
    }

    static func write(_ srt: String, for track: JellyfinSubtitleTrack) async -> JellyfinSubtitleFile? {
        await Task.detached(priority: .userInitiated) { Self.create(srt, for: track) }.value
    }

    deinit { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
}

/// libmpv can reselect a previously loaded path. Search and replay also reopen
/// that file after the panel closes, so the player owns it until the movie ends.
@MainActor
@Observable
final class JellyfinSubtitleFiles {
    private var location: String?
    private var files: [Int32: JellyfinSubtitleFile] = [:]
    @ObservationIgnored private var nextTemporary: Int32 = -1

    func newTrack(language: String) -> JellyfinSubtitleTrack {
        defer { nextTemporary -= 1 }
        return .init(index: nextTemporary, language: language)
    }

    func file(for index: Int32, at source: String) -> JellyfinSubtitleFile? {
        location == source ? files[index] : nil
    }

    /// The server's own tracks among the files, in its order.
    func sidecars(at source: String) -> [JellyfinSubtitleFile] {
        guard location == source else { return [] }
        return files.values.filter { $0.index >= 0 }.sorted { $0.index < $1.index }
    }

    func keep(_ file: JellyfinSubtitleFile, index: Int32, at source: String) {
        clearUnlessPlaying(source)
        location = source
        files[index] = file
    }

    func clearUnlessPlaying(_ source: String?) {
        guard location != source else { return }
        files.removeAll()
        location = nil
    }
}
