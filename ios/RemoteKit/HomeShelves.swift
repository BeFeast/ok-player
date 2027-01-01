import Foundation
import Observation

/// What Home shows of the chosen player: rows of titles, in the player's order. It knows nothing of how they look.
@MainActor @Observable
public final class HomeShelves {
    public typealias Browse = @MainActor (_ node: String?) async throws -> BrowsePage

    public struct Shelf: Identifiable, Equatable, Sendable {
        public enum Role: String, Sendable { case resume = "continue", next, recent, suggested, other }
        public var id: String
        public var role: Role
        public var title: String
        public var layout: BrowsePage.Layout
        public var items: [BrowseItem]
    }

    /// The one title that is shown large, and the rows without it.
    public struct Arrangement: Equatable, Sendable {
        public var lead: BrowseItem?
        /// What is said above the large title: the row it was in.
        public var role: Shelf.Role
        public var heading: String
        public var rows: [Shelf]
    }

    /// What was begun last stands large. Without it the next episode does, then something new.
    public var arrangement: Arrangement {
        var rows = shelves
        guard let index = rows.firstIndex(where: { $0.items.contains { $0.kind == .video } }),
              let place = rows[index].items.firstIndex(where: { $0.kind == .video }) else {
            return Arrangement(lead: nil, role: .other, heading: "", rows: rows)
        }
        let shelf = rows[index]
        rows[index].items.remove(at: place)
        rows.removeAll { $0.items.isEmpty }
        return Arrangement(lead: shelf.items[place], role: shelf.role, heading: shelf.title, rows: rows)
    }

    /// A row that did not load, by its title, and why.
    public struct Gap: Identifiable, Equatable, Sendable {
        public var id: String
        public var title: String
        public var problem: RemoteProblem
    }

    public enum Standing: Equatable, Sendable {
        /// Nothing to show yet.
        case loading
        /// Everything was asked, and there is nothing.
        case empty
        case failed(RemoteProblem)
        case shown
    }

    private struct Row {
        var folder: BrowseItem
        var page: BrowsePage?
        var problem: RemoteProblem?
    }

    private var rows: [Row] = []
    private var problem: RemoteProblem?
    private var isLoaded = false
    public private(set) var isLoading = false
    @ObservationIgnored private var run = 0
    @ObservationIgnored private let browse: Browse

    public init(_ browse: @escaping Browse) { self.browse = browse }

    /// Rows with something in them. A title stands in the first row that has it.
    public var shelves: [Shelf] {
        var seen = Set<String>()
        return rows.compactMap { row in
            guard let page = row.page else { return nil }
            let items = page.items.filter { seen.insert($0.id).inserted }
            guard !items.isEmpty else { return nil }
            let role = row.folder.role.flatMap(Shelf.Role.init) ?? .other
            return Shelf(id: row.folder.id, role: role, title: Self.title(role, row.folder, page), layout: page.layout, items: items)
        }
    }

    /// Only while something else is shown. Otherwise `standing` says what is wrong.
    public var gaps: [Gap] {
        guard standing == .shown else { return [] }
        return rows.compactMap { row in
            row.problem.map { Gap(id: row.folder.id, title: Self.title(row.folder.role.flatMap(Shelf.Role.init) ?? .other, row.folder, nil), problem: $0) }
        }
    }

    public var standing: Standing {
        if !shelves.isEmpty { return .shown }
        if isLoading { return .loading }
        if let problem = problem ?? rows.lazy.compactMap(\.problem).first { return .failed(problem) }
        return isLoaded ? .empty : .loading
    }

    private static func title(_ role: Shelf.Role, _ folder: BrowseItem, _ page: BrowsePage?) -> String {
        switch role {
        case .resume: return "Continue Watching"
        case .next: return "Next Episode"
        case .recent: return "Recently Added"
        // The player names the film that led to them.
        case .suggested, .other: return page.map(\.title).flatMap { $0.isEmpty ? nil : $0 } ?? folder.title
        }
    }

    /// Loads every row. What is on the screen stays until its own answer is there.
    public func reload() async {
        run += 1
        let current = run
        isLoading = true
        problem = nil
        let folders: [BrowseItem]
        do {
            folders = try await self.folders()
        } catch {
            guard current == run else { return }
            isLoading = false
            if !(error is CancellationError) { problem = RemoteProblem(error, player: "the player") }
            return
        }
        guard current == run else { return }
        rows = folders.map { folder in
            rows.first { $0.folder.id == folder.id }.map { Row(folder: folder, page: $0.page) } ?? Row(folder: folder)
        }
        // A slow row holds up no other.
        await withTaskGroup(of: Void.self) { group in
            for folder in folders {
                group.addTask { await self.load(folder, current) }
            }
        }
        guard current == run else { return }
        isLoading = false
        isLoaded = !Task.isCancelled
    }

    /// Another player, another account or other libraries: nothing from before may stay, nor come later.
    public func clear() {
        run += 1
        rows = []
        problem = nil
        isLoaded = false
        isLoading = false
    }

    private func load(_ folder: BrowseItem, _ current: Int) async {
        let result: Result<BrowsePage, Error>
        do { result = .success(try await browse(folder.id)) } catch { result = .failure(error) }
        guard current == run, let index = rows.firstIndex(where: { $0.folder.id == folder.id }) else { return }
        switch result {
        case .success(let page): rows[index].page = page
        case .failure(let error) where !(error is CancellationError):
            rows[index].problem = RemoteProblem(error, player: "the player")
        case .failure: break
        }
    }

    /// A player from before Home knows no such page. It still has Continue Watching at its top level.
    private func folders() async throws -> [BrowseItem] {
        do {
            return try await browse("home").items.filter { $0.kind == .folder }
        } catch let error where Self.isUnknownPage(error) {
            return try await browse(nil).items.filter { $0.kind == .folder && $0.role == "continue" && $0.source != "youtube" }
        }
    }

    private static func isUnknownPage(_ error: Error) -> Bool {
        if let fault = error as? PlayerFault { return ["bad_request", "not_found"].contains(fault.code) }
        // The link has already put it into words.
        if case .other? = error as? RemoteProblem { return true }
        return false
    }
}
