import Foundation

/// What went wrong, in the words the user sees.
public enum RemoteProblem: Error, Equatable, Sendable {
    case localNetworkDenied
    case noPlayers
    /// The phone could not look for players.
    case searchFailed
    case unreachable(String)
    /// The computer is on, but the remote server is not: closed player, switched off, or a Private Session.
    case notListening(String)
    case privateSession(String)
    case pairAgain(String)
    case unavailable(String)
    case updateNeeded(String)
    case wrongPlayer
    /// Another certificate than the one this phone paired with.
    case anotherDevice(String)
    /// The player answers without TLS and does not say that it knows it.
    case updatePlayer(String)
    case busy(String)
    case other(String)

    /// OK Player is probably closed there, or the device sleeps. Opening it is the way out.
    public var mayBeClosed: Bool {
        switch self {
        case .unreachable, .notListening: return true
        default: return false
        }
    }

    public var title: String {
        switch self {
        case .localNetworkDenied: return "Local Network is off"
        case .noPlayers: return "Looking for players…"
        case .searchFailed: return "Can’t search this network"
        case .unreachable(let name): return "Can’t reach \(name)"
        case .notListening(let name): return "Open OK Player on \(name)"
        case .privateSession(let name): return "\(name) is in a Private Session"
        case .pairAgain(let name): return "\(name) no longer knows this phone"
        case .unavailable: return "Not available right now"
        case .updateNeeded: return "Update needed"
        case .wrongPlayer: return "A different player answered"
        case .anotherDevice(let name): return "Another device answers as \(name)"
        case .updatePlayer(let name): return "Update OK Player on \(name)"
        case .busy(let name): return "\(name) is busy"
        case .other: return "Something went wrong"
        }
    }

    public var detail: String {
        switch self {
        case .localNetworkDenied:
            return "Allow Local Network for OK Player Remote in Settings, so it can find your players."
        case .noPlayers:
            return "Open OK Player on your Apple TV or computer. It appears here by itself. If it does not, turn on Phone Remote in OK Player on the Apple TV, or Remote control in its Settings on the computer."
        case .searchFailed:
            return "Check that this iPhone is on your Wi-Fi. The app keeps trying."
        case .unreachable(let name):
            return "Open OK Player on \(name), and check that this iPhone is in the same network. It connects by itself."
        case .notListening:
            return "It is closed or in a Private Session, or remotes are turned off: Phone Remote on an Apple TV, Remote control in Settings on a computer. It connects by itself."
        case .privateSession:
            return "Remote control comes back when the Private Session ends."
        case .pairAgain:
            return "Pair again to control it from here."
        case .unavailable(let message), .other(let message): return message
        case .updateNeeded(let name):
            return "\(name) and this app have different versions of remote control. Update both."
        case .wrongPlayer:
            return "Another OK Player now uses this address."
        case .anotherDevice(let name):
            return "This phone sent it nothing. Pair again only if you set up OK Player on \(name) anew."
        case .updatePlayer:
            return "This phone talks to it only over a protected connection, and it did not offer one."
        case .busy:
            return "It has too many connections at the moment. The app keeps trying."
        }
    }

    public init(_ error: Error, player: String) {
        switch error {
        case let problem as RemoteProblem: self = problem
        case let fault as PlayerFault:
            switch fault.code {
            case "unpaired": self = .pairAgain(player)
            case "unavailable": self = .unavailable(fault.message)
            case "private_session": self = .privateSession(player)
            case "busy": self = .busy(player)
            default: self = .other(fault.message)
            }
        case ConnectionFailure.localNetworkDenied: self = .localNetworkDenied
        case ConnectionFailure.refused: self = .notListening(player)
        case is ConnectionFailure: self = .unreachable(player)
        default: self = .other("The player sent a reply this app can’t read.")
        }
    }

    /// Of several failed addresses, the one that explains most to the user.
    static func mostTelling(_ errors: [Error], player: String) -> RemoteProblem {
        let problems = errors.map { RemoteProblem($0, player: player) }
        func rank(_ problem: RemoteProblem) -> Int {
            switch problem {
            case .localNetworkDenied: return 0
            case .updateNeeded, .updatePlayer: return 1
            case .privateSession: return 2
            case .notListening: return 3
            case .unreachable: return 4
            case .wrongPlayer: return 5
            default: return 6
            }
        }
        return problems.min { rank($0) < rank($1) } ?? .unreachable(player)
    }
}
