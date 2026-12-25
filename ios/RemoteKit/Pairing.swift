import Foundation
import Observation

/// Pairs with one player by the six letters it shows (docs/remote-protocol.md, version 2). The code never leaves the
/// phone. Until the player has proven that it knows the code, nothing it said is shown or stored.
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

    /// Always these words, whatever the network says.
    public static let notice = "Enter the code from the player’s own screen. If it shows no code, stop."
    static let tries = 5
    /// The code's life by this phone's own clock.
    private let life: TimeInterval
    private static let doubt = "Another device may be answering for this player."

    public private(set) var phase = Phase.starting
    /// A wrong code, said next to the letters.
    public private(set) var hint: String?
    public private(set) var code = ""

    /// Step 1, once the player has answered it.
    private struct Started {
        var client: PlayerClient
        var id: String
        var exchange: PairingExchange
    }

    @ObservationIgnored private let candidates: [PlayerEndpoint]
    @ObservationIgnored private let expected: String?
    @ObservationIgnored private let typed: PlayerAddress?
    @ObservationIgnored private let memory: PlayerMemory
    @ObservationIgnored private let secrets: PlayerSecrets
    @ObservationIgnored private let transport: Transport
    @ObservationIgnored private var started: Started?
    @ObservationIgnored private var used = 0
    /// Codes that were answered with something that does not fit. A lost connection is none of them.
    @ObservationIgnored private var misfits = 0

    /// `expected` is nil for a typed address, where the id is only known after the first reply.
    public init(expected: String?, candidates: [PlayerEndpoint], typed: PlayerAddress? = nil,
                memory: PlayerMemory, secrets: PlayerSecrets, transport: Transport = NetworkTransport(), life: TimeInterval = 60) {
        self.life = life
        self.expected = expected
        self.candidates = candidates
        self.typed = typed
        self.memory = memory
        self.secrets = secrets
        self.transport = transport
    }

    public func start(clientName: String) async {
        phase = .starting
        hint = nil
        code = ""
        used = 0
        misfits = 0
        started = nil
        do {
            // Only a hint which address to use and whether the player knows version 2.
            let found = try await PlayerRace.run(candidates, expected: expected, name: "the player", transport: transport)
            if let paired = try await alreadyPaired(found) { phase = .done(paired); return }
            guard found.info.offersSecurePairing else { throw RemoteProblem.updatePlayer("the player") }
            let first = PlayerClient(endpoint: found.endpoint, channel: .secure(.first), transport: transport)
            // Not cut off when the user leaves: the player would go on showing a code that nobody can take away.
            let phone = memory.clientID
            let step = try await Task { try await first.startPairing(clientID: phone, clientName: clientName) }.value
            let offer = try JSONDecoder().decode(PairingOffer.self, from: step.response)
            // From here on only the certificate of the first connection.
            let client = PlayerClient(endpoint: found.endpoint, channel: .secure(.only(step.fingerprint)), transport: transport)
            if Task.isCancelled {
                await Task { try? await client.cancelPairing(offer.pairing_id) }.value
                throw CancellationError()
            }
            guard offer.player.id == found.info.id else {
                try? await client.cancelPairing(offer.pairing_id)
                throw RemoteProblem.wrongPlayer
            }
            started = Started(client: client, id: offer.pairing_id,
                              exchange: PairingExchange(clientID: memory.clientID, playerID: offer.player.id, fingerprint: step.fingerprint,
                                                        request: step.request, response: step.response))
            phase = .enterCode(expires: Date().addingTimeInterval(life))
        } catch { end(error) }
    }

    /// Takes letters from the field and checks the code when it is whole.
    public func type(_ text: String) async {
        guard case .enterCode(let expires) = phase, let started else { return }
        code = PairingCode.normalize(text)
        if !code.isEmpty { hint = nil }
        guard code.count == PairingCode.length else { return }
        // Counted here, whatever the player says is left: each code lets it guess once.
        used += 1
        phase = .checking(expires: expires)
        do {
            let login = try PairingLogin(started.exchange, code: code)
            let ke2 = try await started.client.login(pairingID: started.id, ke1: login.ke1)
            guard case .checking = phase else { return }
            let (ke3, key) = try login.finish(ke2: ke2)
            // The player knows the code and saw what this phone saw.
            try await finish(started, ke3, PlayerKey(key: key, fingerprint: started.exchange.fingerprint, created: Date()))
        } catch is PairingFailure {
            misfits += 1
            await again(started, expires, "Wrong code.")
        } catch HTTPError.malformed {
            misfits += 1
            await again(started, expires, "Wrong code.")
        } catch let failure as ConnectionFailure where failure != .otherCertificate {
            await again(started, expires, "No answer.")
        } catch let fault as PlayerFault where ["wrong_code", "bad_request"].contains(fault.code) && (fault.attemptsLeft ?? 0) > 0 {
            // The player did not take the last step, but lets the phone log in again.
            await again(started, expires, "Wrong code.")
        } catch {
            guard case .checking = phase else { return }
            end(error)
        }
    }

    private func again(_ started: Started, _ expires: Date, _ what: String) async {
        guard case .checking = phase else { return }
        code = ""
        let left = Self.tries - used, doubt = misfits > 1 ? " \(Self.doubt)" : ""
        if left > 0, expires <= Date() {
            // The countdown reached its end while the code was being checked.
            phase = Self.expired
        } else if left > 0 {
            hint = "\(what) \(left) \(left == 1 ? "try" : "tries") left.\(doubt)"
            phase = .enterCode(expires: expires)
        } else {
            phase = .failed(title: "The code no longer works", detail: "Ask the player for a new one.\(doubt)")
            try? await started.client.cancelPairing(started.id)
        }
    }

    /// The key is stored before the player hears the last word, so a lost reply or a closed app costs nothing.
    private func finish(_ started: Started, _ ke3: Data, _ key: PlayerKey) async throws {
        let id = started.exchange.playerID
        do { try secrets.savePending(key, for: id) } catch {
            try? await started.client.cancelPairing(started.id)
            throw error
        }
        var info: PlayerInfo
        do {
            info = try await started.client.finish(pairingID: started.id, ke3: ke3)
            guard info.id == id else { throw RemoteProblem.wrongPlayer }
        } catch ConnectionFailure.otherCertificate {
            // Seen before anything was sent, so no player has the last step.
            secrets.dropPending(for: id)
            throw ConnectionFailure.otherCertificate
        } catch {
            // The player may have taken the key all the same. It knows best.
            guard let winner = try await PendingPairing.signedInfo(key, id, at: [started.client.endpoint], phone: memory.clientID, transport: transport) else {
                throw Unconfirmed()
            }
            guard winner.info.paired else {
                if error is PlayerFault { secrets.dropPending(for: id) }
                throw error is PlayerFault ? error : Unconfirmed()
            }
            info = winner.info
        }
        try secrets.confirmPending(for: id)
        let player = remember(info, peer: nil)
        if case .checking = phase { phase = .done(player) }
    }

    /// The last reply is missing. The stored key is asked about at the next connection.
    private struct Unconfirmed: Error {}

    /// The user left the code screen. A code nobody needs any more should not stay on the player.
    public func cancel() async {
        switch phase {
        case .enterCode, .checking: break
        default: return
        }
        phase = .failed(title: "Pairing was cancelled", detail: "Ask the player for a new code.")
        if let started { try? await started.client.cancelPairing(started.id) }
    }

    public func expire() {
        if case .enterCode = phase { phase = Self.expired }
    }

    private static let expired = Phase.failed(title: "The code expired", detail: "Ask the player for a new one.")

    /// A player this phone still knows needs no new code. A version 2 key is tried only with its own certificate; a
    /// version 1 token only where the player offers nothing better. A new certificate therefore leads to a new code.
    private func alreadyPaired(_ found: PlayerRace.Winner) async throws -> RememberedPlayer? {
        let id = found.info.id, phone = memory.clientID
        let endpoints = candidates.filter { $0 == found.endpoint } + candidates.filter { $0 != found.endpoint }
        if let winner = try await PendingPairing.settle(id, at: endpoints, secrets: secrets, phone: phone, transport: transport) {
            return remember(winner.info, peer: winner.peer)
        }
        if let key = secrets.key(for: id) {
            guard let winner = try await PendingPairing.signedInfo(key, id, at: endpoints, phone: phone, transport: transport), winner.info.paired else { return nil }
            return remember(winner.info, peer: winner.peer)
        }
        guard !found.info.offersSecurePairing, let token = secrets.token(for: id) else { return nil }
        let signer = try Signer(phone: phone, token: token, player: found.info)
        let (info, _) = try await PlayerClient(endpoint: found.endpoint, signer: signer, transport: transport).info()
        guard info.paired, info.id == id else { return nil }
        return remember(info, peer: found.peer)
    }

    private func remember(_ info: PlayerInfo, peer: PlayerAddress?) -> RememberedPlayer {
        var known = memory.players.first { $0.id == info.id } ?? RememberedPlayer(id: info.id, name: info.name)
        if let typed { known.addresses = [typed] + known.addresses.filter { $0.host != typed.host } }
        let player = known.updated(from: info, answeredAt: peer)
        memory.save(player)
        return player
    }

    /// Own words for every failure: the player's are not proven.
    private func end(_ error: Error) {
        guard !(error is CancellationError) else { return }
        let (title, detail): (String, String)
        switch error {
        case let fault as PlayerFault:
            switch fault.code {
            case "wrong_code", "pairing_expired": (title, detail) = ("The code no longer works", "Ask the player for a new one.")
            case "pairing_busy": (title, detail) = ("Another phone is pairing", "Wait a minute, then try again.")
            case "pairing_locked": (title, detail) = ("Pairing is paused", "Too many codes were not used. Wait a few minutes. It can take up to an hour.")
            case "busy": (title, detail) = ("The player is busy", "It has too many connections at the moment. Try again.")
            case "private_session": (title, detail) = ("The player is in a Private Session", "Pair when it ends.")
            case "unavailable": (title, detail) = ("The player could not save this phone", "Its disk may be full. Free some space there, then pair again.")
            default: (title, detail) = ("Pairing did not work", "The player refused. Try again.")
            }
        case is SecretStorageFailure: (title, detail) = ("Pairing did not work", "This phone could not save the key. Unlock it and try again.")
        case is Unconfirmed: (title, detail) = ("The player did not confirm", "Try again. If it already knows this phone, no new code is needed.")
        case ConnectionFailure.otherCertificate: (title, detail) = ("The connection changed", "Another device answered in the middle of pairing. Nothing was saved. Try again.")
        case RemoteProblem.updatePlayer: (title, detail) = ("Update OK Player", "This player needs a newer version before this phone can pair with it.")
        case RemoteProblem.updateNeeded: (title, detail) = ("Update needed", "The player and this app have different versions of remote control. Update both.")
        case RemoteProblem.localNetworkDenied, RemoteProblem.wrongPlayer, RemoteProblem.unreachable, RemoteProblem.notListening:
            let problem = RemoteProblem(error, player: "the player")
            (title, detail) = (problem.title, problem.detail)
        case ConnectionFailure.localNetworkDenied, ConnectionFailure.refused:
            let problem = RemoteProblem(error, player: "the player")
            (title, detail) = (problem.title, problem.detail)
        case RemoteProblem.busy: (title, detail) = ("The player is busy", "It has too many connections at the moment. Try again.")
        case RemoteProblem.privateSession: (title, detail) = ("The player is in a Private Session", "Pair when it ends.")
        case is ConnectionFailure: (title, detail) = ("Can’t reach the player", "It did not open a protected connection. Try again.")
        default: (title, detail) = ("Pairing did not work", "The player sent a reply this app can’t read.")
        }
        phase = .failed(title: title, detail: detail)
    }
}
