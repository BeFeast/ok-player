import CoreGraphics
import Foundation

// The documents of the okp_remote_* C ABI (rust/crates/okp-ffi/src/remote.rs), which
// are the types of okp-core's `remote` module. They can hold a pairing code or a media
// address: never log them. The Mac and the Apple TV app compile this file, RemoteLink,
// RemoteControl, RemoteAdvertiser, RemoteNetwork and RemoteArtworkFile from here.

enum RemoteJSON {
    static func encode<Value: Encodable>(_ value: Value) -> String? {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        return (try? encoder.encode(value)).map { String(decoding: $0, as: UTF8.self) }
    }

    static func decode<Value: Decodable>(_ type: Value.Type, from text: String) -> Value? {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try? decoder.decode(type, from: Data(text.utf8))
    }
}

/// One plain sentence for the user.
struct RemoteProblem: Error {
    var description: String
}

/// What a player can do beyond its library and transport.
struct RemoteFeatures: Encodable, Equatable {
    var youtube = true
    var volume = true
    var fullscreen = true
    /// It names its tracks in the state and changes them.
    var tracks = false
    /// It names its accounts in the state and changes between them.
    var users = false
    /// It says in the state when it shows "Skip intro", and takes a press of it.
    var skipIntro = false
    /// The core finds the other episodes of a show. A step to one comes as a `PhonePlay`.
    var episodes = false
}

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
    /// The id of a sound or of subtitles, from `RemoteHostState.tracks`.
    case track(String)
    /// The id of the button, from `RemoteHostState.skipIntro`.
    case skipIntro(String)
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
        case "track": self = .track(try fields.decode(String.self, forKey: .value))
        case "skip_intro": self = .skipIntro(try fields.decode(String.self, forKey: .value))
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
        /// The Jellyfin item. Where it goes on is asked of the core when it opens.
        var item: String?
        /// The resume point its list showed. Only the Apple TV still reads it.
        var position: Double?
        /// The file that `position` is a place in, if the list knew it. For the Apple TV too.
        var edition: String?
        /// The YouTube watch page.
        var url: String?
    }

    var id: String
    var title: String
    var media: Media
    /// False starts from the beginning.
    var resume: Bool
}

/// The account of a phone's owner, who has let this player in. Holds a sign-in: never log it.
struct PhoneJoin: Decodable, Equatable {
    var phone: String
    var id: String
    var name: String
    var server: String
    var credential: String
}

/// A phone wants this account to be open now.
struct PhoneUse: Decodable, Equatable {
    var phone: String
    var user: String
}

struct PairingPrompt: Decodable, Equatable {
    var pairingId: String
    var clientName: String
    /// Six letters.
    var code: String
    /// Seconds.
    var expiresIn: Int
}

enum RemoteEvent: Equatable {
    case command(PhoneCommand)
    case play(PhonePlay)
    case showPairing(PairingPrompt)
    case hidePairing(String)
    case join(PhoneJoin)
    case use(PhoneUse)

    /// One entry of a drained list. An entry this shell does not know is skipped.
    struct Entry: Decodable {
        struct Hidden: Decodable { var pairingId: String }
        var command: PhoneCommand?
        var play: PhonePlay?
        var showPairing: PairingPrompt?
        var hidePairing: Hidden?
        var joinUser: PhoneJoin?
        var useUser: PhoneUse?

        var event: RemoteEvent? {
            if let command { return .command(command) }
            if let play { return .play(play) }
            if let showPairing { return .showPairing(showPairing) }
            if let joinUser { return .join(joinUser) }
            if let useUser { return .use(useUser) }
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

    /// `okp_core::playing_tracks::PlayingTracks`.
    struct Tracks: Encodable, Equatable {
        struct Track: Encodable, Equatable {
            var id: String
            var name: String
        }
        var audio: [Track] = []
        /// "Off" first.
        var subtitles: [Track] = []
        var audioOn: String?
        var subtitlesOn: String?
        var pending: String?
        var note: String?
        var problem: String?
    }

    /// `okp_core::remote::HostUser`.
    struct User: Encodable, Equatable {
        var id: String
        var name: String
        /// Open to every paired phone.
        var household: Bool
        var current: Bool
        var phones: [String]
    }

    var status = Status.idle
    var title: String?
    var media: String?
    /// The Jellyfin item that plays, where `media` alone does not lead to it.
    var item: String?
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
    var tracks: Tracks?
    /// 16 hex digits while "Skip intro" is on the screen, others each time it comes.
    var skipIntro: String?
    /// One plain sentence for `error`.
    var message: String?
    /// The last `PhonePlay` that failed before anything was opened.
    var failedPlay: FailedPlay?
    /// Of a player that several people share.
    var users: [User] = []
}

/// The picture the player already shows for what plays. `id` tells one from the next
/// without comparing pixels.
struct RemoteArtworkImage {
    var id: ObjectIdentifier
    var image: () -> CGImage?
}

/// The code on the player's screen while a phone pairs.
protocol RemotePairingPresenting: AnyObject {
    func close()
}

/// What remote control needs from the player. Each app implements it over the
/// paths a click takes; tests stand in for it.
protocol RemotePlayer: AnyObject {
    /// Counts opens, so that opening the same address again is still a new source.
    var remoteOpenCount: UInt64 { get }
    /// The song of an album, which plays beside the session.
    var remoteTrack: ObjectIdentifier? { get }
    var remoteArtwork: RemoteArtworkImage? { get }
    /// Without `source`, `artwork` and `failedPlay`, which the controller keeps.
    func remoteState() -> RemoteHostState
    /// Returns whether the player took it.
    @discardableResult
    func run(_ command: PhoneCommand) -> Bool
    /// Open what the phone chose as if it had been clicked. `wanted` turns false when
    /// another choice or a stop replaced it; `failed` gets one sentence.
    func play(_ request: PhonePlay, wanted: @escaping () -> Bool, failed: @escaping (String) -> Void)
    /// Let the server browse with the library's own client.
    func shareLibrary(with server: OpaquePointer)
    /// The player's own YouTube sign-in may be used.
    var remoteAccountConnected: Bool { get }
    /// The sign-in's cookies as a `WebCookie` list document; `nil` without a sign-in.
    func remoteCookies(_ completion: @escaping (String?) -> Void)
    /// Keep the account that a phone has brought.
    func join(_ user: PhoneJoin)
    /// Open this account now.
    func use(_ wanted: PhoneUse)
}

/// A player with one account.
extension RemotePlayer {
    func join(_ user: PhoneJoin) {}
    func use(_ wanted: PhoneUse) {}
}
