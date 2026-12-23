import Foundation

// Models of docs/remote-protocol.md, version 1. Unknown fields are ignored and
// unknown words become a safe default, so a newer player keeps working.

public let supportedProtocol = 1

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
}

public struct PlayerInfo: Decodable, Equatable, Sendable {
    public var protocolVersion: Int
    public var id: String
    public var name: String
    public var platform: String
    public var version: String
    public var paired: Bool
    public var capabilities: Set<String>
    public var addresses: [PlayerAddress]

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol"
        case id, name, platform, version, paired, capabilities, addresses
    }

    public init(id: String, name: String, platform: String = "", version: String = "", paired: Bool = false,
                capabilities: Set<String> = [], addresses: [PlayerAddress] = [], protocolVersion: Int = supportedProtocol) {
        self.protocolVersion = protocolVersion
        self.id = id
        self.name = name
        self.platform = platform
        self.version = version
        self.paired = paired
        self.capabilities = capabilities
        self.addresses = addresses
    }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        protocolVersion = try box.decode(Int.self, forKey: .protocolVersion)
        id = try box.decode(String.self, forKey: .id)
        name = try box.decode(String.self, forKey: .name)
        platform = try box.decodeIfPresent(String.self, forKey: .platform) ?? ""
        version = try box.decodeIfPresent(String.self, forKey: .version) ?? ""
        paired = try box.decodeIfPresent(Bool.self, forKey: .paired) ?? false
        capabilities = Set(try box.decodeIfPresent([String].self, forKey: .capabilities) ?? [])
        addresses = try box.decodeIfPresent([PlayerAddress].self, forKey: .addresses) ?? []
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

    enum CodingKeys: String, CodingKey {
        case status, item, position, duration, volume, muted, fullscreen, can, message
    }

    public init(status: PlaybackStatus, item: NowPlayingItem? = nil, position: Double = 0, duration: Double? = nil,
                volume: Double = 100, muted: Bool = false, fullscreen: Bool = false, can: Allowed = Allowed(), message: String? = nil) {
        self.status = status
        self.item = item
        self.position = position
        self.duration = duration
        self.volume = volume
        self.muted = muted
        self.fullscreen = fullscreen
        self.can = can
        self.message = message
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
    }
}

public struct BrowseItem: Decodable, Hashable, Identifiable, Sendable {
    public enum Kind: String, Sendable { case folder, video }

    public var id: String
    public var kind: Kind
    public var title: String
    public var subtitle: String?
    public var source: String?
    public var role: String?
    public var duration: Double?
    public var progress: Double?
    public var artwork: String?

    enum CodingKeys: String, CodingKey {
        case kind = "type"
        case id, title, subtitle, source, role, duration, progress, artwork
    }

    public init(id: String, kind: Kind, title: String, subtitle: String? = nil, source: String? = nil, role: String? = nil,
                duration: Double? = nil, progress: Double? = nil, artwork: String? = nil) {
        self.id = id
        self.kind = kind
        self.title = title
        self.subtitle = subtitle
        self.source = source
        self.role = role
        self.duration = duration
        self.progress = progress
        self.artwork = artwork
    }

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
    }
}

public struct BrowsePage: Decodable, Equatable, Sendable {
    public enum Layout: String, Sendable { case list, posters, videos }

    public var title: String
    public var layout: Layout
    public var next: String?
    public var items: [BrowseItem]

    enum CodingKeys: String, CodingKey { case title, layout, next, items }

    /// Keeps the readable entries when a newer player adds an item type this app does not know.
    private struct Entry: Decodable {
        var item: BrowseItem?
        init(from decoder: Decoder) throws { item = try? BrowseItem(from: decoder) }
    }

    public init(title: String, layout: Layout, next: String? = nil, items: [BrowseItem]) {
        self.title = title
        self.layout = layout
        self.next = next
        self.items = items
    }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        title = try box.decodeIfPresent(String.self, forKey: .title) ?? ""
        layout = Layout(rawValue: try box.decodeIfPresent(String.self, forKey: .layout) ?? "") ?? .list
        next = try box.decodeIfPresent(String.self, forKey: .next)
        items = try box.decode([Entry].self, forKey: .items).compactMap(\.item)
    }
}

public enum PlayerAction: Equatable, Sendable {
    case play, pause, stop, next, previous
    case seek(Double)
    case skip(Double)
    case volume(Int)
    case mute(Bool)
    case fullscreen(Bool)
}

/// One user action. Its id stays the same when a lost reply is retried, so the
/// player never runs it twice.
public struct PlayerCommand: Encodable, Sendable {
    public let id: String
    public let action: PlayerAction

    public init(_ action: PlayerAction, id: String = UUID().uuidString.lowercased()) {
        self.id = id
        self.action = action
    }

    enum CodingKeys: String, CodingKey { case id, action, value }

    public func encode(to encoder: Encoder) throws {
        var box = encoder.container(keyedBy: CodingKeys.self)
        try box.encode(id, forKey: .id)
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

public struct PairingOffer: Decodable, Equatable, Sendable {
    public var pairingID: String
    public var expiresIn: Double

    enum CodingKeys: String, CodingKey {
        case pairingID = "pairing_id"
        case expiresIn = "expires_in"
    }

    public init(pairingID: String, expiresIn: Double) {
        self.pairingID = pairingID
        self.expiresIn = expiresIn
    }
}

public struct PairingResult: Decodable, Equatable, Sendable {
    public var token: String
    public var player: PlayerInfo
}

/// An error reply. `message` is a plain sentence the player wrote for the user.
public struct PlayerFault: Error, Equatable, Sendable {
    public var status: Int
    public var code: String
    public var message: String
    public var attemptsLeft: Int?

    public init(status: Int, code: String, message: String, attemptsLeft: Int? = nil) {
        self.status = status
        self.code = code
        self.message = message
        self.attemptsLeft = attemptsLeft
    }

    /// The contract does not say whether `attempts_left` sits inside `error` or beside it, so both are read.
    init(status: Int, body: Data) {
        struct Reply: Decodable {
            struct Inner: Decodable { var code: String?; var message: String?; var attempts_left: Int? }
            var error: Inner?
            var attempts_left: Int?
        }
        let reply = try? JSONDecoder().decode(Reply.self, from: body)
        self.init(status: status, code: reply?.error?.code ?? "http_\(status)",
                  message: reply?.error?.message ?? "The player answered with an error (\(status)).",
                  attemptsLeft: reply?.error?.attempts_left ?? reply?.attempts_left)
    }
}
