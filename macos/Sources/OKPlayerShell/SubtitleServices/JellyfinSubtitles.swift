import COKPCore
import Foundation
import Observation

struct JellyfinSubtitleTrack: Codable, Equatable, Identifiable, Sendable {
    let index: Int32
    let language: String
    /// What the core calls it in every list: `English · SDH`.
    var name: String? = nil
    var forced: Bool? = nil
    var hearingImpaired: Bool? = nil
    var id: Int32 { index }

    /// Among tracks of one language: the full text, the one for the hard of hearing, and last the
    /// one that has only what is foreign in the film.
    var rank: Int { forced == true ? 2 : hearingImpaired == true ? 1 : 0 }

    var label: String {
        if let name { return name }
        switch language {
        case "und": return "Track \(index)"
        case "ru", "rus": return "Русский"
        case "he", "heb": return "עברית"
        default: return Locale(identifier: "en").localizedString(forLanguageCode: language) ?? language.uppercased()
        }
    }
}

struct JellyfinSubtitleReply: Codable, Sendable {
    /// What the viewer chose on the page of the film. The player has it already.
    enum Chosen: Codable, Equatable, Sendable {
        case off
        case track(id: Int64)
        case file(path: String, index: Int32, language: String)
        /// It could not be read before the film opened, and may still come with the others.
        case missing(index: Int32, language: String)
    }

    var tracks: [JellyfinSubtitleTrack]?
    var chosen: Chosen? = nil
    /// The film and its edition, by the same names however it was opened.
    var item: String? = nil
    var edition: String? = nil
    var srt: String?
    /// An ASS or SSA file as it was written: the player draws it with its own styles.
    var ass: String? = nil

    /// The text of one track, and what kind of file it is.
    var content: (text: String, type: String)? {
        if let ass, !ass.isEmpty { return (ass, "ass") }
        if let srt, !srt.isEmpty { return (srt, "srt") }
        return nil
    }

    /// The list with a negative `index`, or the text of one track.
    static func read(_ location: String, _ index: Int32) async -> Self? {
        guard !location.utf8.contains(0), !Task.isCancelled else { return nil }
        return await Task.detached(priority: .userInitiated) {
            location.withCString { address -> Self? in
                guard let raw = index < 0 ? okp_jellyfin_subtitles(address, index)
                    : okp_jellyfin_subtitle_as_written(address, index) else { return nil }
                defer { okp_string_free(raw) }
                return try? JSONDecoder().decode(Self.self, from: Data(bytes: raw, count: strlen(raw)))
            }
        }.value
    }
}

/// What the open film says of its subtitles, kept for each playback and read without the network.
/// It answers from the moment libmpv has opened the stream, and nobody answers before that.
@MainActor
final class JellyfinSubtitleListing {
    static let attempts = 8
    private let read: (String) async -> JellyfinSubtitleReply?
    private let pause: Duration
    private var location: String?
    private var opening: UInt64 = 0
    private var reply: JellyfinSubtitleReply?
    private var asked = 0
    private var asking = false

    init(pause: Duration = .milliseconds(500), read: @escaping (String) async -> JellyfinSubtitleReply? = { await JellyfinSubtitleReply.read($0, -1) }) {
        self.pause = pause
        self.read = read
    }

    /// Ask for a film that plays. nil until it is known, and `arrived` is called to ask again. A
    /// film that never answers gets a reply without a list, so that nobody waits for ever.
    func reply(for source: String, opening: UInt64 = 0, arrived: @escaping @MainActor () -> Void) -> JellyfinSubtitleReply? {
        if location != source || self.opening != opening {
            (location, self.opening) = (source, opening)
            (reply, asked, asking) = (nil, 0, false)
        }
        if let reply { return reply }
        guard !asking else { return nil }
        guard asked < Self.attempts else { return JellyfinSubtitleReply() }
        (asked, asking) = (asked + 1, true)
        Task { [weak self, read, pause] in
            let answer = await read(source)
            if answer == nil { try? await Task.sleep(for: pause) }
            guard let self, location == source, self.opening == opening else { return }
            (reply, asking) = (answer, false)
            arrived()
        }
        return nil
    }
}

/// The server's own names, its paths and movie identity never enter the filesystem.
final class JellyfinSubtitleFile: Sendable {
    let url: URL
    /// The server's number of the track; negative for a track that is not the server's.
    let index: Int32
    let language: String
    let name: String?

    private init(url: URL, track: JellyfinSubtitleTrack) {
        self.url = url
        index = track.index
        language = track.language
        name = track.name
    }

    private static func create(_ text: String, type: String, for track: JellyfinSubtitleTrack, name: String?) -> JellyfinSubtitleFile? {
        let files = FileManager.default
        let folder = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        guard (2...3).contains(track.language.utf8.count),
              track.language.allSatisfy({ $0.isASCII && $0.isLowercase }) else { return nil }
        let url = folder.appendingPathComponent(name.map { ($0 as NSString).lastPathComponent } ?? "Jellyfin-\(track.index).\(track.language).\(type)")
        do {
            try files.createDirectory(at: folder, withIntermediateDirectories: false,
                                      attributes: [.posixPermissions: 0o700])
        } catch {
            return nil
        }
        guard files.createFile(atPath: url.path, contents: Data(text.utf8),
                               attributes: [.posixPermissions: 0o600]) else {
            try? files.removeItem(at: folder)
            return nil
        }
        return JellyfinSubtitleFile(url: url, track: track)
    }

    /// `name` is that of the viewer's own file, by which the menus know a copy of it.
    static func write(_ text: String, type: String = "srt", for track: JellyfinSubtitleTrack,
                      name: String? = nil) async -> JellyfinSubtitleFile? {
        await Task.detached(priority: .userInitiated) { Self.create(text, type: type, for: track, name: name) }.value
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

    func forget(_ index: Int32) { files[index] = nil }

    func clearUnlessPlaying(_ source: String?) {
        guard location != source else { return }
        files.removeAll()
        location = nil
    }
}
