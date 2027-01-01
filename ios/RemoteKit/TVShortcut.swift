import Foundation

/// Only the random return address travels through Shortcuts. The film stays in memory.
public struct TVShortcut: Sendable {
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
    @MainActor public static func start(
        _ item: BrowseItem, from mode: PlayRequest.Start, valid: () -> Bool,
        search: () async throws -> BrowsePage, state: () async throws -> PlaybackStatus,
        play: (PlayRequest) async throws -> Void,
        wait: () async throws -> Void = { try await Task.sleep(for: .seconds(1)) },
        now: () -> ContinuousClock.Instant = { .now }
    ) async throws {
        let deadline = now() + .seconds(30)
        func check() throws {
            try Task.checkCancellation()
            guard valid() else { throw CancellationError() }
        }
        let page: BrowsePage
        while true {
            try check()
            do {
                page = try await search()
                break
            } catch let error as PlayerFault where error.status == 503 && error.code == "unavailable" {
                try check()
                guard now() < deadline else { throw error }
                try await wait()
                guard now() < deadline else { throw error }
            }
        }
        try check()
        guard let request = request(for: item, in: page, start: mode) else { throw Failure.missing }
        let status = try await state()
        try check()
        guard available(status) else { throw status == .error ? Failure.playerError : Failure.busy }
        try await play(request)
    }
}
