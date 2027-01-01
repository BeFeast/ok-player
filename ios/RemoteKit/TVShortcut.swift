import Foundation

/// Only the random return address travels through Shortcuts. The film stays in memory.
public struct TVShortcut: Sendable {
    public static let defaultName = "OK TV"
    public enum Result: String, CaseIterable, Sendable { case success, cancel, error }
    private let ticket = UUID().uuidString.lowercased()
    private let expires: ContinuousClock.Instant
    private var waiting = true

    public init(now: ContinuousClock.Instant = .now) {
        expires = now + .seconds(60)
    }

    public func url(name: String) -> URL? {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return nil }
        var parts = URLComponents()
        parts.scheme = "shortcuts"
        parts.host = "x-callback-url"
        parts.path = "/run-shortcut"
        parts.queryItems = [URLQueryItem(name: "name", value: name)] + Result.allCases.map {
            URLQueryItem(name: "x-" + $0.rawValue, value: "okplayerremote://wake/\(ticket)/\($0.rawValue)")
        }
        parts.percentEncodedQuery = parts.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        return parts.url
    }

    public mutating func receive(_ url: URL, now: ContinuousClock.Instant = .now) -> Result? {
        guard waiting, now < expires, url.scheme == "okplayerremote", url.host == "wake",
              url.user == nil, url.password == nil, url.port == nil,
              let result = Result.allCases.first(where: { url.path == "/\(ticket)/" + $0.rawValue }) else { return nil }
        waiting = false
        return result
    }
}

/// The receiving TV has to offer this exact video before it can be played.
public enum TVSelection {
    /// An independent sign-in on the phone must not cancel a command from the TV library.
    public static func permits(phonePolicy: Int?, current: Int, isPrivate: Bool) -> Bool {
        guard let phonePolicy else { return true }
        return !isPrivate && phonePolicy == current
    }

    public static func request(for item: BrowseItem, in page: BrowsePage, start: PlayRequest.Start) -> PlayRequest? {
        guard item.kind == .video, item.id.hasPrefix("jellyfin.video."),
              page.items.contains(where: { $0.kind == .video && $0.id == item.id }) else { return nil }
        return PlayRequest(item: item.id, start: start)
    }

    public static func available(_ status: PlaybackStatus) -> Bool {
        status == .idle || status == .ended
    }
}

extension TVSelection {
    public enum Failure: Error, Equatable { case missing, busy, playerError }

    /// The remote can answer before Jellyfin has restored the TV's session.
    /// Retry only the read. Sending Play twice could restart a film.
    @MainActor public static func ready(
        valid: () -> Bool, read: () async throws -> BrowsePage,
        wait: () async throws -> Void = { try await Task.sleep(for: .seconds(1)) },
        now: () -> ContinuousClock.Instant = { .now }
    ) async throws -> BrowsePage {
        let deadline = now() + .seconds(30)
        func check() throws {
            try Task.checkCancellation()
            guard valid() else { throw CancellationError() }
        }
        while true {
            try check()
            do {
                let page = try await read()
                try check()
                return page
            } catch let error as PlayerFault where error.status == 503 && error.code == "unavailable" {
                try check()
                guard now() < deadline else { throw error }
                try await wait()
                guard now() < deadline else { throw error }
            }
        }
    }

    @MainActor public static func start(
        _ item: BrowseItem, from mode: PlayRequest.Start, replaces: Bool = false, valid: () -> Bool,
        search: () async throws -> BrowsePage, state: () async throws -> PlaybackStatus,
        play: (PlayRequest) async throws -> Void,
        wait: () async throws -> Void = { try await Task.sleep(for: .seconds(1)) },
        now: () -> ContinuousClock.Instant = { .now }
    ) async throws {
        let page = try await ready(valid: valid, read: search, wait: wait, now: now)
        guard let request = request(for: item, in: page, start: mode) else { throw Failure.missing }
        let status = try await state()
        try Task.checkCancellation()
        guard valid() else { throw CancellationError() }
        guard replaces || available(status) else { throw status == .error ? Failure.playerError : Failure.busy }
        try await play(request)
    }
}
