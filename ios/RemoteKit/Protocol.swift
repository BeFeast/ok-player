import Foundation

// Models of docs/remote-protocol.md, version 1. Unknown fields are ignored and
// unknown words become a safe default, so a newer player keeps working.

public let supportedProtocol = 1
/// What a player says inside TLS.
public let secureProtocol = 2

public struct PlayerAddress: Codable, Hashable, Sendable {
    public static let defaultPort: UInt16 = 44650
    public var host: String
    public var port: UInt16
    /// `lan`, `overlay`, or `manual` for an address the user typed.
    public var kind: String?

    public init(host: String, port: UInt16 = PlayerAddress.defaultPort, kind: String? = nil) {
        self.host = host
        self.port = port
        self.kind = kind
    }

    /// An address from a reply, if it is one a player in a home or overlay
    /// network can have. The kind is worked out here: a reply must not be able
    /// to store an internet address, or one that counts as typed by the user.
    var reported: PlayerAddress? {
        let parts = host.split(separator: ".", omittingEmptySubsequences: false).compactMap { part in
            UInt8(part).flatMap { String($0) == part ? $0 : nil }
        }
        guard parts.count == 4, parts.map(String.init).joined(separator: ".") == host, port > 0 else { return nil }
        switch (parts[0], parts[1]) {
        case (10, _), (172, 16...31), (192, 168): return PlayerAddress(host: host, port: port, kind: "lan")
        case (100, 64...127): return PlayerAddress(host: host, port: port, kind: "overlay")
        default: return nil
        }
    }
}

public struct PlayerInfo: Decodable, Equatable, Sendable {
    /// One run of the player's server and the time on its clock, for signatures.
    public struct Session: Decodable, Equatable, Sendable {
        public var id: String
        public var now: Int64
        public var receivedAt: ContinuousClock.Instant

        enum CodingKeys: String, CodingKey { case id, now }

        public init(id: String, now: Int64, receivedAt: ContinuousClock.Instant = .now) {
            self.id = id
            self.now = now
            self.receivedAt = receivedAt
        }

        public init(from decoder: Decoder) throws {
            let box = try decoder.container(keyedBy: CodingKeys.self)
            self.init(id: try box.decode(String.self, forKey: .id), now: try box.decode(Int64.self, forKey: .now))
            let plain = id.utf8.allSatisfy { $0 == 0x2D || $0 == 0x5F || (0x30...0x39).contains($0) || (0x41...0x5A).contains($0) || (0x61...0x7A).contains($0) }
            // The limit on the time leaves room to add to it.
            guard plain, (1...64).contains(id.utf8.count), (0...(1 << 53)).contains(now) else {
                throw DecodingError.dataCorruptedError(forKey: .id, in: box, debugDescription: "Not a session")
            }
        }
    }

    public var protocolVersion: Int
    public var id: String
    public var name: String
    public var platform: String
    public var version: String
    public var paired: Bool
    /// Nil when the player does not report them.
    public var capabilities: Set<String>?
    public var addresses: [PlayerAddress]
    /// Missing in a player from before signed requests.
    public var session: Session?
    /// Over plain HTTP: the pairing versions it offers besides. Only a hint: anyone can add or remove it.
    public var secure: [Int]?
    /// Inside TLS: the certificate the player says it has.
    public var fingerprint: String?

    var offersSecurePairing: Bool { secure?.contains(secureProtocol) == true }

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol"
        case id, name, platform, version, paired, capabilities, addresses, session, secure, fingerprint
    }

    public init(id: String, name: String, platform: String = "", version: String = "", paired: Bool = false,
                capabilities: Set<String>? = nil, addresses: [PlayerAddress] = [], session: Session? = nil,
                secure: [Int]? = nil, fingerprint: String? = nil, protocolVersion: Int = supportedProtocol) {
        self.protocolVersion = protocolVersion
        self.id = id
        self.name = name
        self.platform = platform
        self.version = version
        self.paired = paired
        self.capabilities = capabilities
        self.addresses = addresses
        self.session = session
        self.secure = secure
        self.fingerprint = fingerprint
    }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        protocolVersion = try box.decode(Int.self, forKey: .protocolVersion)
        id = try box.decode(String.self, forKey: .id)
        name = try box.decode(String.self, forKey: .name)
        platform = try box.decodeIfPresent(String.self, forKey: .platform) ?? ""
        version = try box.decodeIfPresent(String.self, forKey: .version) ?? ""
        paired = try box.decodeIfPresent(Bool.self, forKey: .paired) ?? false
        capabilities = try box.decodeIfPresent([String].self, forKey: .capabilities).map(Set.init)
        addresses = try box.decodeIfPresent([PlayerAddress].self, forKey: .addresses) ?? []
        session = try box.decodeIfPresent(Session.self, forKey: .session)
        secure = try? box.decodeIfPresent([Int].self, forKey: .secure)
        fingerprint = try? box.decodeIfPresent(String.self, forKey: .fingerprint)
    }
}

public enum PlaybackStatus: String, Sendable {
    case idle, opening, playing, paused, ended, error
}

public struct NowPlayingItem: Decodable, Equatable, Sendable {
    public var title: String
    public var subtitle: String?
    public var artwork: String?

    public init(title: String, subtitle: String? = nil, artwork: String? = nil) {
        self.title = title
        self.subtitle = subtitle
        self.artwork = artwork
    }
}

public struct PlayerState: Decodable, Equatable, Sendable {
    public struct Allowed: Decodable, Equatable, Sendable {
        public var seek = false
        public var next = false
        public var previous = false

        enum CodingKeys: String, CodingKey { case seek, next, previous }

        public init(seek: Bool = false, next: Bool = false, previous: Bool = false) {
            self.seek = seek
            self.next = next
            self.previous = previous
        }

        public init(from decoder: Decoder) throws {
            let box = try decoder.container(keyedBy: CodingKeys.self)
            seek = try box.decodeIfPresent(Bool.self, forKey: .seek) ?? false
            next = try box.decodeIfPresent(Bool.self, forKey: .next) ?? false
            previous = try box.decodeIfPresent(Bool.self, forKey: .previous) ?? false
        }
    }

    public var status: PlaybackStatus
    public var item: NowPlayingItem?
    public var position: Double
    public var duration: Double?
    public var volume: Double
    public var muted: Bool
    public var fullscreen: Bool
    public var can: Allowed
    public var message: String?
    /// Nil from a player that does not name them.
    public var tracks: PlayerTracks?
    /// The account whose lists this phone gets now, on a player that has several.
    public var user: String?
    /// Of an episode, from a player that finds the others.
    public var episodes: PlayingShow?
    /// Another id each time that "Skip intro" comes on the screen.
    public var skipIntro: String?

    enum CodingKeys: String, CodingKey {
        case status, item, position, duration, volume, muted, fullscreen, can, message, tracks, user, episodes
        case skipIntro = "skip_intro"
    }

    public init(status: PlaybackStatus, item: NowPlayingItem? = nil, position: Double = 0, duration: Double? = nil,
                volume: Double = 100, muted: Bool = false, fullscreen: Bool = false, can: Allowed = Allowed(), message: String? = nil,
                tracks: PlayerTracks? = nil) {
        self.status = status
        self.item = item
        self.position = position
        self.duration = duration
        self.volume = volume
        self.muted = muted
        self.fullscreen = fullscreen
        self.can = can
        self.message = message
        self.tracks = tracks
    }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        status = PlaybackStatus(rawValue: try box.decode(String.self, forKey: .status)) ?? .idle
        item = try box.decodeIfPresent(NowPlayingItem.self, forKey: .item)
        position = try box.decodeIfPresent(Double.self, forKey: .position) ?? 0
        duration = try box.decodeIfPresent(Double.self, forKey: .duration)
        volume = try box.decodeIfPresent(Double.self, forKey: .volume) ?? 100
        muted = try box.decodeIfPresent(Bool.self, forKey: .muted) ?? false
        fullscreen = try box.decodeIfPresent(Bool.self, forKey: .fullscreen) ?? false
        can = try box.decodeIfPresent(Allowed.self, forKey: .can) ?? Allowed()
        message = try box.decodeIfPresent(String.self, forKey: .message)
        user = try box.decodeIfPresent(String.self, forKey: .user)
        // Lists that this app cannot read leave the other controls as they are.
        tracks = try? box.decodeIfPresent(PlayerTracks.self, forKey: .tracks)
        episodes = try? box.decodeIfPresent(PlayingShow.self, forKey: .episodes)
        skipIntro = try? box.decodeIfPresent(String.self, forKey: .skipIntro)
    }
}

public struct BrowseItem: Codable, Hashable, Identifiable, Sendable {
    public enum Kind: String, Codable, Sendable { case folder, video }

    public var id: String
    public var kind: Kind
    public var title: String
    public var subtitle: String?
    public var source: String?
    /// What a folder is for. Of a video: `movie` or `episode`, nil from an older player.
    public var role: String?
    public var duration: Double?
    public var progress: Double?
    public var artwork: String?
    /// What it is about. Nil from an older player.
    public var overview: String?
    /// Only in the list of all episodes of a show. Specials are 0.
    public var season: Int?

    enum CodingKeys: String, CodingKey {
        case kind = "type"
        case id, title, subtitle, source, role, duration, progress, artwork, overview, season
    }

    public init(id: String, kind: Kind, title: String, subtitle: String? = nil, source: String? = nil, role: String? = nil,
                duration: Double? = nil, progress: Double? = nil, artwork: String? = nil, overview: String? = nil, season: Int? = nil) {
        self.id = id
        self.kind = kind
        self.title = title
        self.subtitle = subtitle
        self.source = source
        self.role = role
        self.duration = duration
        self.progress = progress
        self.artwork = artwork
        self.overview = overview
        self.season = season
    }

    /// A tap shows what it is first. A tap by accident must not turn a TV on.
    public var hasPage: Bool { kind == .video && source != "youtube" }
    /// An older player does not say it. Under a film it has the year or nothing, under an episode its show and number.
    public var isEpisode: Bool {
        guard kind == .video, source != "youtube" else { return false }
        if let role { return role == "episode" }
        guard let subtitle else { return false }
        return !(subtitle.count == 4 && subtitle.allSatisfy(\.isNumber))
    }
    /// The show and the number of an episode. Players write them under its name: 56 Days · S1 E3.
    private var episode: (show: String, number: String)? {
        guard isEpisode, let subtitle, let gap = subtitle.range(of: " · ", options: .backwards) else { return nil }
        let number = subtitle[gap.upperBound...]
        guard number.range(of: #"^S\d+ E\d+"#, options: .regularExpression) != nil else { return nil }
        return (String(subtitle[..<gap.lowerBound]), String(number))
    }
    /// What it is known by: the film, or the show of an episode.
    public var headline: String { episode?.show ?? title }
    /// On one line under that: S1 E3 · Open Wide, or 2008 · 1h 47m.
    public var facts: String {
        if let episode { return "\(episode.number) · \(title)" }
        return [subtitle, TimeText.short(duration)].compactMap { $0 }.joined(separator: " · ")
    }
    /// What is left of it: 1h 06m left. Nil when it was not begun.
    public var left: String? {
        guard let duration, let progress, progress > 0, progress < 1 else { return nil }
        return TimeText.short(max(60, duration * (1 - progress))).map { "\($0) left" }
    }
    /// There is a place to go on from.
    public var isBegun: Bool { (progress ?? 0) > 0 }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        let word = try box.decode(String.self, forKey: .kind)
        guard let kind = Kind(rawValue: word) else {
            throw DecodingError.dataCorruptedError(forKey: .kind, in: box, debugDescription: "Unknown item type")
        }
        self.kind = kind
        id = try box.decode(String.self, forKey: .id)
        title = try box.decode(String.self, forKey: .title)
        subtitle = try box.decodeIfPresent(String.self, forKey: .subtitle)
        source = try box.decodeIfPresent(String.self, forKey: .source)
        role = try box.decodeIfPresent(String.self, forKey: .role)
        duration = try box.decodeIfPresent(Double.self, forKey: .duration)
        progress = try box.decodeIfPresent(Double.self, forKey: .progress).map { min(max($0, 0), 1) }
        artwork = try box.decodeIfPresent(String.self, forKey: .artwork)
        overview = try box.decodeIfPresent(String.self, forKey: .overview)
        season = try? box.decodeIfPresent(Int.self, forKey: .season)
    }
}

public struct BrowsePage: Codable, Equatable, Sendable {
    public enum Layout: String, Codable, Sendable { case list, posters, videos }

    public var title: String
    public var layout: Layout
    public var next: String?
    public var items: [BrowseItem]
    /// What the player had to leave out of this page, in a sentence for the viewer.
    public var missing: String?

    enum CodingKeys: String, CodingKey { case title, layout, next, items, missing }

    /// Keeps the readable entries when a newer player adds an item type this app does not know.
    private struct Entry: Decodable {
        var item: BrowseItem?
        init(from decoder: Decoder) throws { item = try? BrowseItem(from: decoder) }
    }

    public init(title: String, layout: Layout, next: String? = nil, items: [BrowseItem], missing: String? = nil) {
        self.title = title
        self.layout = layout
        self.next = next
        self.items = items
        self.missing = missing
    }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        title = try box.decodeIfPresent(String.self, forKey: .title) ?? ""
        layout = Layout(rawValue: try box.decodeIfPresent(String.self, forKey: .layout) ?? "") ?? .list
        next = try box.decodeIfPresent(String.self, forKey: .next)
        items = try box.decode([Entry].self, forKey: .items).compactMap(\.item)
        missing = try box.decodeIfPresent(String.self, forKey: .missing)
    }
}

public enum PlayerAction: Equatable, Sendable {
    case play, pause, stop, next, previous
    case seek(Double)
    case skip(Double)
    case volume(Int)
    case mute(Bool)
    case fullscreen(Bool)
    /// The id of a sound or of subtitles, "Off" among them, from `PlayerState.tracks`.
    case track(String)
    /// The id of the button from `PlayerState.skipIntro`.
    case skipIntro(String)
}

/// One user action. Its id stays the same when a lost reply is retried, so the
/// player never runs it twice.
public struct PlayerCommand: Encodable, Sendable {
    public let id: String
    public let action: PlayerAction
    /// With a step: the episode on this screen. A player that is at another one by then does not move.
    public let from: String?

    public init(_ action: PlayerAction, from: String? = nil, id: String = UUID().uuidString.lowercased()) {
        self.id = id
        self.action = action
        self.from = from
    }

    enum CodingKeys: String, CodingKey { case id, action, value, from }

    public func encode(to encoder: Encoder) throws {
        var box = encoder.container(keyedBy: CodingKeys.self)
        try box.encode(id, forKey: .id)
        try box.encodeIfPresent(from, forKey: .from)
        func put(_ name: String) throws { try box.encode(name, forKey: .action) }
        switch action {
        case .play: try put("play")
        case .pause: try put("pause")
        case .stop: try put("stop")
        case .next: try put("next")
        case .previous: try put("previous")
        case .seek(let seconds): try put("seek"); try box.encode(max(0, seconds), forKey: .value)
        case .skip(let seconds): try put("skip"); try box.encode(seconds, forKey: .value)
        case .volume(let level): try put("volume"); try box.encode(min(max(level, 0), 100), forKey: .value)
        case .mute(let on): try put("mute"); try box.encode(on, forKey: .value)
        case .fullscreen(let on): try put("fullscreen"); try box.encode(on, forKey: .value)
        case .track(let id): try put("track"); try box.encode(id, forKey: .value)
        case .skipIntro(let id): try put("skip_intro"); try box.encode(id, forKey: .value)
        }
    }
}

public struct PlayRequest: Encodable, Sendable {
    public enum Start: String, Encodable, Sendable { case resume, beginning }
    public let id: String
    public let item: String
    public let start: Start

    public init(item: String, start: Start = .resume, id: String = UUID().uuidString.lowercased()) {
        self.id = id
        self.item = item
        self.start = start
    }
}

/// The reply to step 1 of a pairing. The phone shows none of it: nothing is proven yet.
struct PairingOffer: Decodable, Equatable, Sendable {
    struct Player: Decodable, Equatable, Sendable { var id: String }
    var pairing_id: String
    var player: Player
}

struct LoginReply: Decodable, Sendable { var ke2: String }
struct FinishReply: Decodable, Sendable { var player: PlayerInfo }

/// An error reply. `message` is a plain sentence the player wrote for the user.
public struct PlayerFault: Error, Equatable, Sendable {
    public var status: Int
    public var code: String
    public var message: String
    public var attemptsLeft: Int?
    /// Seconds until the player wants to be asked again.
    public var retryAfter: Double?

    public init(status: Int, code: String, message: String, attemptsLeft: Int? = nil, retryAfter: Double? = nil) {
        self.status = status
        self.code = code
        self.message = message
        self.attemptsLeft = attemptsLeft
        self.retryAfter = retryAfter
    }

    /// A good signature for another session or time. The phone is still paired.
    var isStale: Bool { status == 401 && code == "stale" }

    /// The contract does not say whether `attempts_left` sits inside `error` or beside it, so both are read.
    init(status: Int, body: Data) {
        struct Reply: Decodable {
            struct Inner: Decodable { var code: String?; var message: String?; var attempts_left: Int?; var retry_after: Double? }
            var error: Inner?
            var attempts_left: Int?
        }
        let reply = try? JSONDecoder().decode(Reply.self, from: body)
        self.init(status: status, code: reply?.error?.code ?? "http_\(status)",
                  message: reply?.error?.message ?? "The player answered with an error (\(status)).",
                  attemptsLeft: reply?.error?.attempts_left ?? reply?.attempts_left, retryAfter: reply?.error?.retry_after)
    }
}
