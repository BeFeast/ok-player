import Foundation

// The documents of the okp_remote_* C ABI (rust/crates/okp-ffi/src/remote.rs), which
// are the types of okp-core's `remote` module. They can hold a pairing code or a media
// address: never log them.

/// What a phone asked the player to do.
enum PhoneCommand: Equatable {
    case play, pause, toggle, stop, next, previous
    /// Seconds from the start.
    case seek(Double)
    /// Seconds, negative goes back.
    case skip(Double)
    /// 0 to 100.
    case volume(Double)
    case mute(Bool)
    case fullscreen(Bool)
}

extension PhoneCommand: Decodable {
    private enum Key: String, CodingKey { case action, value }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        func number() throws -> Double { try fields.decode(Double.self, forKey: .value) }
        func flag() throws -> Bool { try fields.decode(Bool.self, forKey: .value) }
        let action = try fields.decode(String.self, forKey: .action)
        switch action {
        case "play": self = .play
        case "pause": self = .pause
        case "toggle": self = .toggle
        case "stop": self = .stop
        case "next": self = .next
        case "previous": self = .previous
        case "seek": self = .seek(try number())
        case "skip": self = .skip(try number())
        case "volume": self = .volume(try number())
        case "mute": self = .mute(try flag())
        case "fullscreen": self = .fullscreen(try flag())
        default:
            throw DecodingError.dataCorruptedError(forKey: .action, in: fields, debugDescription: "Unknown action")
        }
    }
}

/// A video a phone chose, as the player opens it.
struct PhonePlay: Decodable, Equatable {
    struct Media: Decodable, Equatable {
        enum Source: String, Decodable { case jellyfin, youtube }
        var source: Source
        /// The Jellyfin item and the resume point its list showed.
        var item: String?
        var position: Double?
        /// The YouTube watch page.
        var url: String?
    }

    var id: String
    var title: String
    var media: Media
    /// False starts from the beginning.
    var resume: Bool
}

struct PairingPrompt: Decodable, Equatable {
    var pairingId: String
    var clientName: String
    /// Six digits.
    var code: String
    /// Seconds.
    var expiresIn: Int
}

enum RemoteEvent: Equatable {
    case command(PhoneCommand)
    case play(PhonePlay)
    case showPairing(PairingPrompt)
    case hidePairing(String)

    /// One entry of a drained list. An entry this shell does not know is skipped.
    struct Entry: Decodable {
        struct Hidden: Decodable { var pairingId: String }
        var command: PhoneCommand?
        var play: PhonePlay?
        var showPairing: PairingPrompt?
        var hidePairing: Hidden?

        var event: RemoteEvent? {
            if let command { return .command(command) }
            if let play { return .play(play) }
            if let showPairing { return .showPairing(showPairing) }
            return hidePairing.map { .hidePairing($0.pairingId) }
        }
    }
}

struct PairedPhone: Decodable, Equatable {
    var id: String
    var name: String
    /// Unix seconds, exact to about ten minutes.
    var lastSeen: Double
}

struct RemoteSettings: Decodable, Equatable {
    var enabled = false
    /// The name the user gave this player; `nil` means the computer's own.
    var name: String?
}

struct RemoteStatusDocument: Decodable, Equatable {
    struct Service: Decodable, Equatable {
        var type: String
        var txt: [String]
    }

    /// `nil` while nothing listens.
    var port: UInt16?
    var addresses: [String] = []
    var service: Service?
}

/// What the player does now (`okp_core::remote::HostState`). `media` and `artwork` stay
/// on this Mac: the server turns them into a title and a picture link.
struct RemoteHostState: Encodable, Equatable {
    enum Status: String, Encodable { case idle, opening, playing, paused, ended, error }
    struct FailedPlay: Encodable, Equatable {
        var id: String
        var message: String
    }

    var status = Status.idle
    var title: String?
    var media: String?
    /// A picture file for the current item.
    var artwork: String?
    /// Changes whenever another source is opened or the source is closed.
    var source: UInt64 = 0
    var position = 0.0
    var duration: Double?
    /// 0 to 100. While muted, the level that comes back.
    var volume = 100.0
    var muted = false
    var fullscreen = false
    var canSeek = false
    var canNext = false
    var canPrevious = false
    /// One plain sentence for `error`.
    var message: String?
    /// The last `PhonePlay` that failed before anything was opened.
    var failedPlay: FailedPlay?
}
