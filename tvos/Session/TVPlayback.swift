import Foundation

struct TVVideo: Equatable, Decodable {
    let id: String
    var series: String?
    var season: Int?
    var episode: Int?
    var year: Int?
}

struct TVPresentation: Identifiable {
    let id = UUID()
    let item: TVItem
    /// Seconds from the start.
    var start = 0.0
}

/// The native player only receives the core's ephemeral loopback manifest.
enum TVStream {
    static func manifest(_ value: String?) -> URL? {
        guard let value, let parts = URLComponents(string: value),
              parts.scheme == "http", parts.host == "127.0.0.1",
              let port = parts.port, (1...65535).contains(port),
              parts.user == nil, parts.password == nil, parts.query == nil, parts.fragment == nil,
              parts.path.hasSuffix("/master.m3u8") else { return nil }
        return parts.url
    }
}

/// No URL, media identity, account or server error text may enter the receipt.
struct TVPlayback: Encodable, Equatable {
    enum Phase: String, Encodable {
        case idle, loading, playing, paused, failed, ended, stopped
    }
    enum FailureStage: String, Encodable {
        case openStream, audioSession, player, playToEnd, timeout
    }
    var phase = Phase.idle
    var playedSeconds = 0.0
    var hasVideo = false
    var failureStage: FailureStage?
    var errorCode: Int?
    var underlyingCode: Int?
    var streamCode: Int?
}

struct TVVideoProgress {
    private var previous: Double?
    private(set) var seconds = 0.0

    mutating func observe(position: Double, playing: Bool, displaying: Bool) {
        defer { previous = playing && displaying && position.isFinite ? position : nil }
        guard playing, displaying, position.isFinite, let previous else { return }
        let delta = position - previous
        // Sampling at 250 ms. Ignore seeks and discontinuities.
        if delta > 0, delta < 1 { seconds += delta }
    }
}
