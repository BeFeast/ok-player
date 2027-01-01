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

    private struct Place {
        var list: List
        var page: Int
    }

    /// A list that is being asked for again, page after page. Everything that waits for a page shares it.
    private final class Renewal {
        var pages: [Task<BrowsePage, Error>] = []
        var finished: [Int: Int] = [:]
    }

    /// Where an item, and its picture, was listed.
    private var places: [String: Place] = [:]
    /// The page each cursor asks for.
    private var cursors: [List: [String: Int]] = [:]
    private var renewals: [List: Renewal] = [:]
    /// Refused also right after they were listed.
    private var absent: Set<String> = []
    private var time = 0
    private let sleep: PlayerLink.Sleep
    /// A player that has just started reads its library first and says that it is not available yet.
    private static let waits: [TimeInterval] = [1, 2, 3, 4, 5]

    init(sleep: @escaping PlayerLink.Sleep) { self.sleep = sleep }

    /// Grows with every other player. An answer of an earlier one is not written down.
    private var player = 0

    /// Another player lists other things.
    func forget() {
        player += 1
        places = [:]
        cursors = [:]
        renewals = [:]
        absent = []
    }

    /// The player may have started again.
    func reconnected() {
        renewals = [:]
        absent = []
    }

    func list(_ list: List, cursor: String?, ask: @escaping Ask) async throws -> BrowsePage {
        let player = player
        let page = try await asked(list, cursor, ask)
        guard player == self.player else { throw CancellationError() }
        remember(page, of: list, at: cursor.flatMap { cursors[list]?[$0] } ?? 0)
        return page
    }

    /// `key` is an item id or the `artwork` value of one.
    func listed<T>(_ key: String, ask: @escaping Ask, _ call: () async throws -> T) async throws -> T {
        time += 1
        let began = time
        let player = player
        do { return try await call() } catch let refusal as PlayerFault where refusal.isUnlisted {
            guard !absent.contains(key), let place = places[key] else { throw refusal }
            do { try await renew(place, since: began, ask) } catch { throw refusal }
            try Task.checkCancellation()
            do { return try await call() } catch let again as PlayerFault where again.isUnlisted {
                if player == self.player { absent.insert(key) }
                throw again
            }
        }
    }

    func patiently<T>(_ call: () async throws -> T) async throws -> T {
        for wait in Self.waits {
            do { return try await call() } catch let fault as PlayerFault where fault.code == "unavailable" { try await sleep(wait) }
        }
        return try await call()
    }

    /// A folder opens only when the list it is in was read as well.
    private func asked(_ list: List, _ cursor: String?, _ ask: @escaping Ask) async throws -> BrowsePage {
        guard case .folder(let node?) = list else { return try await ask(list, cursor) }
        return try await listed(node, ask: ask) { try await ask(list, cursor) }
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
                let page = try await patiently { try await self.asked(place.list, cursor, ask) }
                guard player == self.player else { throw CancellationError() }
                remember(page, of: place.list, at: number)
                return page
            })
        }
        _ = try await renewal.pages[place.page].value
    }
}

extension PlayerFault {
    var isUnlisted: Bool { code == "not_found" }
}
