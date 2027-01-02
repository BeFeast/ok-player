import Foundation
import Observation

/// A YouTube address in what somebody typed or pasted.
public enum WebVideoAddress {
    public static func video(in text: String) -> String? {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URLComponents(string: text.contains("://") ? text : "https://" + text), let host = url.host?.lowercased() else { return nil }
        let parts = url.path.split(separator: "/").map(String.init)
        let id: String?
        if host == "youtu.be" {
            id = parts.first
        } else if host == "youtube.com" || host.hasSuffix(".youtube.com") {
            id = parts.first == "watch" ? url.queryItems?.first { $0.name == "v" }?.value
                : parts.count == 2 && ["shorts", "live", "embed"].contains(parts[0]) ? parts[1] : nil
        } else { id = nil }
        return id.flatMap { isVideo($0) ? $0 : nil }
    }

    public static func isVideo(_ id: String) -> Bool {
        id.count == 11 && id.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == "_") }
    }
}

/// Words whose videos are in no list.
public struct HiddenWords: Codable, Equatable, Sendable {
    public private(set) var words: [String]
    public init(_ words: [String] = []) { self.words = words }

    public mutating func add(_ word: String) {
        let word = word.trimmingCharacters(in: .whitespacesAndNewlines)
        if !word.isEmpty, !words.contains(where: { Self.plain($0) == Self.plain(word) }) { words.append(word) }
    }

    public mutating func remove(_ word: String) { words.removeAll { $0 == word } }

    /// In the name of the video or of its channel, in any case, and with е for ё.
    public func hide(_ item: BrowseItem) -> Bool {
        let text = Self.plain("\(item.title) \(item.subtitle ?? "")")
        return words.contains { text.contains(Self.plain($0)) }
    }

    private static func plain(_ text: String) -> String { text.lowercased().replacingOccurrences(of: "ё", with: "е") }
}

/// A stretch of a video that viewers jump over, mostly an ad.
public struct WebJump: Decodable, Equatable, Sendable {
    public var start: Double
    public var until: Double
    public var target: Double

    public init(start: Double, until: Double, target: Double) { (self.start, self.until, self.target) = (start, until, target) }

    /// The one that is offered at this place.
    public static func offered(_ jumps: [WebJump], at place: Double) -> WebJump? { jumps.first { place >= $0.start && place < $0.until } }
}

/// What was watched from YouTube on this phone, and what is hidden. Both stay on it.
@MainActor @Observable
public final class WebVideoMemory {
    public struct Seen: Codable, Equatable, Identifiable, Sendable {
        public var item: BrowseItem
        public var place: Double
        public var id: String { item.id }
    }

    public private(set) var seen: [Seen]
    public private(set) var hidden: HiddenWords
    @ObservationIgnored private let folder: URL
    private static let limit = 100

    public init(folder: URL) {
        self.folder = folder
        seen = Self.read("seen.json", folder) ?? []
        hidden = Self.read("hidden.json", folder) ?? HiddenWords()
    }

    /// The last one first, and nothing that is hidden.
    public var recent: [BrowseItem] { seen.map(\.item).filter { !hidden.hide($0) } }

    /// Nil at its end, too: then it begins anew.
    public func place(of id: String) -> Double? { seen.first { $0.id == id }.flatMap { $0.place > 0 ? $0.place : nil } }

    public func watched(_ item: BrowseItem, at place: Double, of duration: Double) {
        var item = item
        let isOver = duration > 0 && place > duration * 0.97
        if duration > 0 {
            item.duration = duration
            item.progress = isOver ? 1 : min(1, max(0, place / duration))
        }
        seen.removeAll { $0.id == item.id }
        seen.insert(Seen(item: item, place: isOver || place < 5 ? 0 : place), at: 0)
        seen = Array(seen.prefix(Self.limit))
        write(seen, "seen.json")
    }

    public func forget(_ id: String) {
        seen.removeAll { $0.id == id }
        write(seen, "seen.json")
    }

    public func hide(_ word: String) {
        hidden.add(word)
        write(hidden, "hidden.json")
    }

    public func show(_ word: String) {
        hidden.remove(word)
        write(hidden, "hidden.json")
    }

    private static func read<T: Decodable>(_ name: String, _ folder: URL) -> T? {
        (try? Data(contentsOf: folder.appendingPathComponent(name))).flatMap { try? JSONDecoder().decode(T.self, from: $0) }
    }

    private func write(_ value: some Encodable, _ name: String) {
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try? JSONEncoder().encode(value).write(to: folder.appendingPathComponent(name), options: .atomic)
    }
}
