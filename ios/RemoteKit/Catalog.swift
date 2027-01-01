import Foundation
import Observation

/// The tabs, made from the folders at the player's top level.
public struct CatalogTab: Hashable, Identifiable, Sendable {
    public enum Kind: String, Sendable { case movies, shows, youtube, more }

    public var kind: Kind
    /// Shown as a shelf above the folders (Continue watching). Movies and TV Shows share it: each draws `onShelf` of it.
    public var shelf: BrowseItem?
    public var folders: [BrowseItem]
    public var id: Kind { kind }

    public var title: String {
        switch kind {
        case .movies: return "Movies"
        case .shows: return "TV Shows"
        case .youtube: return "YouTube"
        case .more: return "More"
        }
    }

    /// What of the shelf belongs here. The player lists films and episodes in one row.
    public func onShelf(_ items: [BrowseItem]) -> [BrowseItem] {
        switch kind {
        case .movies: return items.filter { !$0.isEpisode }
        case .shows: return items.filter(\.isEpisode)
        case .youtube, .more: return items
        }
    }
}

public enum Catalog {
    /// Folders with a role this app does not know land in More, so a new source needs no new app.
    public static func tabs(_ root: [BrowseItem]) -> [CatalogTab] {
        let folders = root.filter { $0.kind == .folder }
        func kind(_ item: BrowseItem) -> CatalogTab.Kind {
            if item.source == "youtube" { return .youtube }
            switch item.role {
            case "movies": return .movies
            case "shows": return .shows
            default: return .more
            }
        }
        let shelf = folders.first { $0.role == "continue" && $0.source != "youtube" }
        let grouped = Dictionary(grouping: folders.filter { $0.id != shelf?.id }, by: kind)
        var tabs = [CatalogTab.Kind.movies, .shows, .youtube, .more].compactMap { kind in
            grouped[kind].map { CatalogTab(kind: kind, shelf: nil, folders: $0) }
        }
        if let shelf {
            let hosts = tabs.indices.filter { [.movies, .shows].contains(tabs[$0].kind) }
            for host in hosts { tabs[host].shelf = shelf }
            if hosts.isEmpty {
                tabs.append(CatalogTab(kind: .more, shelf: shelf, folders: grouped[.more] ?? []))
                tabs = tabs.filter { $0.kind != .more || $0.shelf != nil }
            }
        }
        return tabs
    }

    public struct Source: Hashable, Identifiable, Sendable {
        public var id: String
        public var title: String
    }

    /// What Search can look through, in the order the player lists its sources.
    public static func searchSources(_ root: [BrowseItem]) -> [Source] {
        var seen = Set<String>()
        return root.compactMap(\.source).filter { seen.insert($0).inserted }.compactMap {
            switch $0 {
            case "jellyfin": return Source(id: $0, title: "Movies & TV")
            case "youtube": return Source(id: $0, title: "YouTube")
            default: return nil
            }
        }
    }
}

/// One folder or search result list, loaded page by page.
@MainActor @Observable
public final class PagedList {
    public typealias Fetch = @MainActor (_ cursor: String?) async throws -> BrowsePage

    public private(set) var items: [BrowseItem] = []
    public private(set) var layout = BrowsePage.Layout.list
    public private(set) var isLoaded = false
    public private(set) var isLoading = false
    public private(set) var problem: RemoteProblem?
    /// Something is not in the list because the player could not check it.
    public private(set) var notice: String?
    @ObservationIgnored private var next: String?
    @ObservationIgnored private var run = 0
    @ObservationIgnored private var fetch: Fetch

    public init(_ fetch: @escaping Fetch) { self.fetch = fetch }

    public var hasMore: Bool { next != nil }
    /// Pages without anything to show that are passed over at once, for example with photos only.
    private static let emptyPages = 20

    /// Loads the first page. What is on screen stays until the answer is there.
    public func reload() async { await load(cursor: nil) }

    public func loadIfNeeded() async { if !isLoaded { await reload() } }

    public func loadMore() async {
        guard let next, !isLoading else { return }
        await load(cursor: next)
    }

    /// Starts an unrelated list, for example another search.
    public func replace(_ fetch: @escaping Fetch) async {
        self.fetch = fetch
        clear()
        await reload()
    }

    public func clear() {
        run += 1
        items = []
        next = nil
        isLoaded = false
        isLoading = false
        problem = nil
        notice = nil
    }

    /// Each page counts for itself, so no sentence of one page is right for two.
    private static func notice(_ told: [String]) -> String? {
        told.count > 1 ? "Some entries could not be checked. Try again." : told.first
    }

    private func load(cursor: String?) async {
        run += 1
        let current = run
        isLoading = true
        problem = nil
        do {
            var page = try await fetch(cursor)
            guard current == run else { return }
            var asked = cursor
            // Also of the pages that are passed over: what is left out can be all there was on one.
            var told = [cursor == nil ? nil : notice, page.missing].compactMap { $0 }
            // A page can repeat an item when the library changed in between.
            var known = Set(cursor == nil ? [] : items.map(\.id))
            var fresh = page.items.filter { known.insert($0.id).inserted }
            var passed = 0
            while fresh.isEmpty, let further = page.next, further != asked, passed < Self.emptyPages {
                passed += 1
                asked = further
                page = try await fetch(further)
                guard current == run else { return }
                if let missing = page.missing { told.append(missing) }
                fresh = page.items.filter { known.insert($0.id).inserted }
            }
            items = cursor == nil ? fresh : items + fresh
            layout = cursor == nil ? page.layout : layout
            next = page.next == asked ? nil : page.next
            notice = Self.notice(told)
            isLoaded = true
            isLoading = false
        } catch {
            guard current == run else { return }
            isLoading = false
            if error is CancellationError { return }
            problem = RemoteProblem(error, player: "the player")
        }
    }
}

/// Times as the player writes them: 5:03, 1:02:09.
public enum TimeText {
    public static func clock(_ seconds: Double) -> String {
        guard seconds.isFinite, seconds > 0 else { return "0:00" }
        let whole = Int(min(seconds, 359_999))
        let (hours, minutes, rest) = (whole / 3600, whole / 60 % 60, whole % 60)
        return hours > 0 ? String(format: "%d:%02d:%02d", hours, minutes, rest) : String(format: "%d:%02d", minutes, rest)
    }

    /// A length for a narrow place: 1h 06m, 47 min.
    public static func short(_ seconds: Double?) -> String? {
        guard let seconds, seconds.isFinite, seconds >= 60 else { return nil }
        let minutes = Int((min(seconds, 359_999) / 60).rounded())
        return minutes < 60 ? "\(minutes) min" : String(format: "%dh %02dm", minutes / 60, minutes % 60)
    }

    /// How long a title is: 1 h 58 min.
    public static func length(_ seconds: Double?) -> String? {
        guard let seconds, seconds.isFinite, seconds >= 60 else { return nil }
        let minutes = Int((min(seconds, 359_999) / 60).rounded())
        return minutes < 60 ? "\(minutes) min" : minutes % 60 == 0 ? "\(minutes / 60) h" : "\(minutes / 60) h \(minutes % 60) min"
    }

    /// Where a title was left: Stopped at 45:12 · 1 h 13 min left. Nil when nobody knows.
    public static func stopped(duration: Double?, progress: Double?) -> String? {
        guard let duration, let progress, let left = left(duration: duration, progress: progress) else { return nil }
        return "Stopped at \(clock(duration * progress)) · \(left)"
    }

    /// What is left of a title that was begun: 1 h 13 min left. Nil when nobody knows.
    public static func left(duration: Double?, progress: Double?) -> String? {
        guard let duration, duration.isFinite, duration > 0, let progress, progress > 0, progress < 1 else { return nil }
        let minutes = max(1, Int((min(duration, 359_999) * (1 - progress) / 60).rounded()))
        return minutes < 60 ? "\(minutes) min left" : minutes % 60 == 0 ? "\(minutes / 60) h left" : "\(minutes / 60) h \(minutes % 60) min left"
    }
}

/// Pictures that fill the width of a phone. What a player passes on is made for a small cover.
public enum WideArtwork {
    /// The best first. A film has a picture for backgrounds, an episode only a frame of its own.
    public static func addresses(of item: BrowseItem, server: String?) -> [String] {
        guard let server, server.hasPrefix("https://"), item.id.hasPrefix("jellyfin.video.") else { return [] }
        let id = item.id.dropFirst("jellyfin.video.".count)
        guard !id.isEmpty, id.allSatisfy({ $0.isHexDigit || $0 == "-" }) else { return [] }
        let base = server.hasSuffix("/") ? String(server.dropLast()) : server
        return (item.isEpisode ? ["Primary"] : ["Backdrop/0", "Primary"]).map {
            "\(base)/Items/\(id)/Images/\($0)?format=Jpg&quality=85&maxWidth=1290"
        }
    }
}

/// Where an `artwork` value is loaded from.
public enum ArtworkSource: Equatable, Sendable {
    case player(path: String)
    case web(URL)

    public init?(_ value: String?) {
        guard let value else { return nil }
        if value.hasPrefix("/v1/artwork?") { self = .player(path: value); return }
        guard let url = URL(string: value), url.scheme == "https", url.host != nil else { return nil }
        self = .web(url)
    }
}
