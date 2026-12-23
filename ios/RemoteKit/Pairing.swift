import Foundation
import Observation

/// Pairs with one player by the six digits it shows.
@MainActor @Observable
public final class Pairing {
    public enum Phase: Equatable, Sendable {
        case starting
        case enterCode(expires: Date)
        case checking(expires: Date)
        /// The attempt is over; the user can start a new one.
        case failed(title: String, detail: String)
        case done(RememberedPlayer)
    }

    public static let digits = 6

    public private(set) var phase = Phase.starting
    /// A wrong code, said next to the digits.
    public private(set) var hint: String?
    public private(set) var name: String
    public private(set) var code = ""

    @ObservationIgnored private let candidates: [PlayerEndpoint]
    @ObservationIgnored private let expected: String?
    @ObservationIgnored private let typed: PlayerAddress?
    @ObservationIgnored private let memory: PlayerMemory
    @ObservationIgnored private let tokens: TokenStore
    @ObservationIgnored private let transport: Transport
    @ObservationIgnored private var pairingID = ""
    @ObservationIgnored private var winner: PlayerRace.Winner?

    /// `expected` is nil for a typed address, where the id is only known after the first reply.
    public init(name: String, expected: String?, candidates: [PlayerEndpoint], typed: PlayerAddress? = nil,
                memory: PlayerMemory, tokens: TokenStore, transport: Transport = NetworkTransport()) {
        self.name = name
        self.expected = expected
        self.candidates = candidates
        self.typed = typed
        self.memory = memory
        self.tokens = tokens
        self.transport = transport
    }

    public func start(clientName: String) async {
        phase = .starting
        hint = nil
        code = ""
        do {
            let winner = try await PlayerRace.run(candidates, expected: expected, name: name, transport: transport)
            self.winner = winner
            name = winner.info.name
            if let paired = try await alreadyPaired(winner) { phase = .done(paired); return }
            let offer = try await client(winner).pair(clientID: memory.clientID, clientName: clientName)
            pairingID = offer.pairingID
            phase = .enterCode(expires: Date().addingTimeInterval(offer.expiresIn))
        } catch { end(error) }
    }

    /// Takes digits from the field and sends the code when it is whole.
    public func type(_ text: String) async {
        guard case .enterCode(let expires) = phase else { return }
        code = String(text.filter { $0.isASCII && $0.isNumber }.prefix(Self.digits))
        if !code.isEmpty { hint = nil }
        guard code.count == Self.digits, let winner else { return }
        phase = .checking(expires: expires)
        do {
            let result = try await client(winner).confirm(pairingID: pairingID, code: code)
            guard result.player.id == winner.info.id else { throw RemoteProblem.wrongPlayer }
            try tokens.save(result.token, for: result.player.id)
            phase = .done(remember(result.player, winner))
        } catch let fault as PlayerFault where fault.code == "wrong_code" && fault.attemptsLeft != 0 {
            code = ""
            hint = fault.attemptsLeft.map { "Wrong code. \($0) \($0 == 1 ? "try" : "tries") left." } ?? "Wrong code. Try again."
            phase = .enterCode(expires: expires)
        } catch { end(error) }
    }

    /// The user left the code screen. A code nobody needs any more should not stay on the player.
    public func cancel() async {
        switch phase {
        case .enterCode, .checking: break
        default: return
        }
        guard let winner else { return }
        phase = .failed(title: "Pairing was cancelled", detail: "Ask the player for a new code.")
        try? await client(winner).cancelPairing(pairingID)
    }

    public func expire() {
        if case .enterCode = phase { phase = .failed(title: "The code expired", detail: "Ask the player for a new one.") }
    }

    /// A typed address can lead to a player this phone already knows; then a new code is not needed.
    private func alreadyPaired(_ winner: PlayerRace.Winner) async throws -> RememberedPlayer? {
        guard let token = tokens.token(for: winner.info.id) else { return nil }
        let signer = try Signer(phone: memory.clientID, token: token, player: winner.info)
        let (info, _) = try await PlayerClient(endpoint: winner.endpoint, signer: signer, transport: transport).info()
        guard info.paired, info.id == winner.info.id else { return nil }
        return remember(info, winner)
    }

    private func remember(_ info: PlayerInfo, _ winner: PlayerRace.Winner) -> RememberedPlayer {
        var known = memory.players.first { $0.id == info.id } ?? RememberedPlayer(id: info.id, name: info.name)
        if let typed { known.addresses = [typed] + known.addresses.filter { $0.host != typed.host } }
        let player = known.updated(from: info, answeredAt: winner.peer)
        memory.save(player)
        return player
    }

    private func client(_ winner: PlayerRace.Winner) -> PlayerClient {
        PlayerClient(endpoint: winner.endpoint, transport: transport)
    }

    /// A lock lasts from a minute to an hour.
    static func wait(_ seconds: Double?) -> String {
        guard let seconds, seconds > 0 else { return "Try again later." }
        let whole = Int(min(seconds, 24 * 3600).rounded(.up))
        let (count, unit) = whole < 60 ? (whole, "second") : ((whole + 59) / 60, "minute")
        return "Try again in \(count) \(unit)\(count == 1 ? "" : "s")."
    }

    private func end(_ error: Error) {
        guard !(error is CancellationError) else { return }
        if let fault = error as? PlayerFault {
            switch fault.code {
            case "wrong_code", "pairing_expired":
                phase = .failed(title: "The code no longer works", detail: "Ask the player for a new one.")
            case "pairing_busy":
                phase = .failed(title: "Another phone is pairing", detail: "Wait a minute, then try again.")
            case "pairing_locked":
                phase = .failed(title: "Pairing is paused", detail: "Too many codes were not used. \(Self.wait(fault.retryAfter))")
            default: phase = .failed(title: "Pairing did not work", detail: fault.message)
            }
        } else if error is KeychainTokens.Failure {
            phase = .failed(title: "Pairing did not work", detail: "This phone could not save the key. Unlock it and try again.")
        } else {
            let problem = RemoteProblem(error, player: name)
            phase = .failed(title: problem.title, detail: problem.detail)
        }
    }
}
