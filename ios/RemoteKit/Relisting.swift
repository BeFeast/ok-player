import Foundation

/// A player opens a title, and shows its picture, only when it has listed it. It forgets its lists when it starts
/// again or its account changes, while the lists on this phone stay. What it refuses for that is listed once more,
/// unseen, and asked for again.
@MainActor
final class Relisting {
    enum List: Hashable {
        case folder(String?)
        case search(source: String, text: String)
    }

    typealias Ask = @MainActor (List, _ cursor: String?) async throws -> BrowsePage
    typealias Sleep = @Sendable (TimeInterval) async throws -> Void

    private struct Place {
        var list: List
        var page: Int
    }

    /// A list that is being asked for again, page after page. Everything that waits for a page shares it.
    private final class Renewal {
        var pages: [Task<BrowsePage, Error>] = []
        var finished: [Int: Int] = [:]
        var waiting = 0

        func stop() { pages.forEach { $0.cancel() } }
    }

    /// Where an item, and its picture, was listed.
    private var places: [String: Place] = [:]
    /// The page each cursor asks for.
    private var cursors: [List: [String: Int]] = [:]
    private var renewals: [List: Renewal] = [:]
    /// Refused also right after they were listed.
    private var absent: Set<String> = []
    private var time = 0
    /// Grows with every other player. An answer of an earlier one is not written down.
    private var player = 0
    private let sleep: Sleep
    /// While a player that has just started reads the folders of its library. That took 0.7 to 1.3 seconds
    /// with a library of 200 films; 12.5 seconds leave room for a slow device.
    static let waits: [TimeInterval] = [0.5, 1, 2, 4, 5]

    init(sleep: @escaping Sleep) { self.sleep = sleep }

    /// Another player lists other things.
    func forget() {
        stop()
        player += 1
        places = [:]
        cursors = [:]
    }

    /// Nobody looks at the lists, or the player may have started again: what it refused is asked for anew.
    func stop() {
        renewals.values.forEach { $0.stop() }
        renewals = [:]
        absent = []
    }

    func list(_ list: List, cursor: String?, ask: @escaping Ask) async throws -> BrowsePage {
        let player = player
        let page = try await asked(list, cursor, waits: false, ask)
        guard player == self.player else { throw CancellationError() }
        remember(page, of: list, at: cursor.flatMap { cursors[list]?[$0] } ?? 0)
        return page
    }

    /// `key` is an item id or the `artwork` value of one. With `waits` a player that is only starting gets its time.
    func listed<T>(_ key: String, waits: Bool, ask: @escaping Ask, _ call: () async throws -> T) async throws -> T {
        time += 1
        let began = time
        let player = player
        do { return try await call() } catch let refusal as PlayerFault where refusal.isUnlisted {
            guard !absent.contains(key), let place = places[key] else { throw refusal }
            do {
                // What does not wait is not shared with the pictures either, which may be waiting.
                if waits { try await renew(place, since: began, ask) } else { try await Self.end(of: page(place, of: Renewal(), waits: false, ask)) }
            } catch is HTTPError { throw refusal }
            try Task.checkCancellation()
            guard player == self.player else { throw CancellationError() }
            do { return try await call() } catch let again as PlayerFault where again.isUnlisted {
                if player == self.player { absent.insert(key) }
                throw again
            }
        }
    }

    /// A folder opens only when the list it is in was read as well.
    private func asked(_ list: List, _ cursor: String?, waits: Bool, _ ask: @escaping Ask) async throws -> BrowsePage {
        guard case .folder(let node?) = list else { return try await ask(list, cursor) }
        return try await listed(node, waits: waits, ask: ask) { try await ask(list, cursor) }
    }

    private func remember(_ page: BrowsePage, of list: List, at number: Int) {
        if let next = page.next, cursors[list]?[next] == nil { cursors[list, default: [:]][next] = number + 1 }
        for item in page.items where !isInside(list, item.id) {
            places[item.id] = Place(list: list, page: number)
            if let artwork = item.artwork { places[artwork] = Place(list: list, page: number) }
        }
    }

    /// Whether the list was reached through this item. Two folders that name each other would wait for each other.
    private func isInside(_ list: List, _ item: String) -> Bool {
        var above: List? = list
        while case .folder(let node?)? = above {
            if node == item { return true }
            above = places[node]?.list
        }
        return false
    }

    /// Returns when the player has listed the page after the moment `began`.
    private func renew(_ place: Place, since began: Int, _ ask: @escaping Ask) async throws {
        var renewal = renewals[place.list] ?? Renewal()
        if let finished = renewal.finished[place.page], finished < began { renewal = Renewal() }
        renewals[place.list] = renewal
        renewal.waiting += 1
        defer { leave(renewal, place.list) }
        try await Self.end(of: page(place, of: renewal, waits: true, ask))
    }

    /// Unlike `value`, this ends at once for a cover that left the screen.
    private static func end(of page: Task<BrowsePage, Error>) async throws {
        let answer = AsyncThrowingStream<Void, Error> { stream in
            Task { do { _ = try await page.value; stream.finish() } catch { stream.finish(throwing: error) } }
        }
        for try await _ in answer {}
        try Task.checkCancellation()
    }

    /// The last one that goes ends the asking.
    private func leave(_ renewal: Renewal, _ list: List) {
        renewal.waiting -= 1
        guard renewal.waiting == 0, renewal.finished.count < renewal.pages.count else { return }
        renewal.stop()
        if renewals[list] === renewal { renewals[list] = nil }
    }

    private func page(_ place: Place, of renewal: Renewal, waits: Bool, _ ask: @escaping Ask) -> Task<BrowsePage, Error> {
        let player = player
        while renewal.pages.count <= place.page {
            let number = renewal.pages.count
            let earlier = renewal.pages.last
            renewal.pages.append(Task {
                // It may have answered with an error. The next one who asks starts over.
                defer {
                    time += 1
                    renewal.finished[number] = time
                }
                let before = try await earlier?.value
                let cursor = before?.next
                if before != nil, cursor == nil { throw HTTPError.malformed }
                let page = try await patiently(waits) { try await self.asked(place.list, cursor, waits: waits, ask) }
                guard player == self.player else { throw CancellationError() }
                remember(page, of: place.list, at: number)
                return page
            })
        }
        return renewal.pages[place.page]
    }

    private func patiently<T>(_ waits: Bool, _ call: () async throws -> T) async throws -> T {
        for wait in waits ? Self.waits : [] {
            do { return try await call() } catch let fault as PlayerFault where fault.isStarting { try await sleep(wait) }
        }
        return try await call()
    }
}

extension PlayerFault {
    var isUnlisted: Bool { code == "not_found" }
    /// The code is that of a player that is signed out or has lost its server too, and waiting helps neither.
    /// The core's tests hold it to this sentence (`hidden_folders.rs`).
    var isStarting: Bool { code == "unavailable" && message == "Jellyfin folders are still loading. Try again shortly." }
}

/// So many at once. The others wait for their turn.
@MainActor
public final class Turns {
    private var free: Int
    private var waiting: [CheckedContinuation<Void, Never>] = []

    public init(_ count: Int) { free = count }

    public func take<T>(_ work: () async throws -> T) async rethrows -> T {
        if free > 0 { free -= 1 } else { await withCheckedContinuation { waiting.append($0) } }
        defer { if waiting.isEmpty { free += 1 } else { waiting.removeFirst().resume() } }
        return try await work()
    }
}
