import Foundation
import Observation

/// A state and when it arrived; moves the position itself between two polls.
public struct PlaybackClock: Equatable, Sendable {
    public var state: PlayerState
    public var receivedAt: Date

    public init(state: PlayerState, receivedAt: Date) {
        self.state = state
        self.receivedAt = receivedAt
    }

    public func position(at now: Date) -> Double {
        let moved = state.status == .playing ? max(0, now.timeIntervalSince(receivedAt)) : 0
        let position = max(0, state.position + moved)
        guard let duration = state.duration, duration > 0 else { return position }
        return min(position, duration)
    }
}

public enum LinkPhase: Equatable, Sendable {
    case noPlayer
    case connecting
    case connected
    case needsPairing
    case lost(RemoteProblem)
}

/// Whether what the phone and the player say to each other can be read or faked on the way.
public enum Protection: Equatable, Sendable {
    case protected
    /// Version 1. `canPair`: the player says that it can do better after one new pairing. Nil until it was asked.
    case open(canPair: Bool?)
}

/// A line that stays with the player's name, and whether a new pairing is the way out.
public struct Advice: Equatable, Sendable {
    public var text: String
    public var canPair: Bool
}

/// The connection to the chosen player: finds it, follows its state once a
/// second, sends commands, and comes back by itself after a loss.
@MainActor @Observable
public final class PlayerLink {
    public typealias Sleep = @Sendable (TimeInterval) async throws -> Void

    public private(set) var player: RememberedPlayer?
    public private(set) var phase = LinkPhase.noPlayer
    public private(set) var info: PlayerInfo?
    public private(set) var clock: PlaybackClock?
    /// Nil without a chosen player.
    public private(set) var protection: Protection?
    /// Grows with every new connection, so screens know when to load again.
    public private(set) var connections = 0
    /// The last refused action, one sentence.
    public var notice: String?
    /// The volume under the user's finger, ahead of what the player reports.
    private var volumeDraft: Int?

    /// When the player was last heard before a loss.
    private var lostAt: Date?

    @ObservationIgnored private let memory: PlayerMemory
    @ObservationIgnored private let secrets: PlayerSecrets
    @ObservationIgnored private let transport: Transport
    @ObservationIgnored private let sleep: Sleep
    @ObservationIgnored private var discovered: [String: PlayerEndpoint] = [:]
    private struct Connection {
        /// Another one after every reconnection.
        let id = UUID()
        let calls: PlayerCalls
        /// Nil inside this app.
        let endpoint: PlayerEndpoint?
    }
    @ObservationIgnored private var client: Connection?
    @ObservationIgnored private let lists: Relisting
    @ObservationIgnored private let own: OwnPlayer?
    @ObservationIgnored private var loop: Task<Void, Never>?
    @ObservationIgnored private var lastCommand: Task<Void, Never>?
    @ObservationIgnored private var volumeTask: Task<Void, Never>?
    /// Changes when a command starts and ends; a poll that overlaps one is stale.
    @ObservationIgnored private var epoch = 0
    /// Seeks that wait for an earlier command. Until theirs is sent the player can only report the old place.
    @ObservationIgnored private var waitingSeeks = 0
    /// Titles chosen so far.
    @ObservationIgnored private var plays = 0

    public init(memory: PlayerMemory, secrets: PlayerSecrets, own: OwnPlayer? = nil, transport: Transport = NetworkTransport(),
                sleep: @escaping Sleep = { try await Task.sleep(for: .seconds($0)) }) {
        self.memory = memory
        self.secrets = secrets
        self.own = own
        self.transport = transport
        self.sleep = sleep
        lists = Relisting(sleep: sleep)
    }

    public var state: PlayerState? { clock?.state }
    /// Never for a protected player that is simply away.
    public var advice: Advice? {
        switch phase {
        case .lost(let problem):
            switch problem {
            case .anotherDevice: return Advice(text: problem.title, canPair: true)
            case .updatePlayer, .busy: return Advice(text: problem.title, canPair: false)
            // Over an open link the note about that comes first.
            case .wrongPlayer where protection == .protected: return Advice(text: problem.title, canPair: false)
            default: break
            }
        // The lists from before stay, and nothing in them would open.
        case .needsPairing: return Advice(text: RemoteProblem.pairAgain(player?.name ?? "The player").title, canPair: true)
        default: break
        }
        guard let player, case .open(let canPair)? = protection else { return nil }
        return Advice(text: canPair == false ? "Not protected. Update OK Player on \(player.name)." : "Not protected", canPair: canPair == true)
    }
    public var volume: Int { volumeDraft ?? Int((state?.volume ?? 0).rounded()) }
    /// Where playback is now. It stands still while the player is lost, because nobody knows whether it goes on.
    public func position(at now: Date) -> Double { clock?.position(at: lostAt.map { min($0, now) } ?? now) ?? 0 }
    /// Volume and mute, or full screen, can be set from here. An Apple TV has neither.
    public var controlsVolume: Bool { offers("volume") }
    public var controlsFullscreen: Bool { offers("fullscreen") }
    /// A player that does not say what it can do keeps every control.
    private func offers(_ capability: String) -> Bool { info?.capabilities?.contains(capability) ?? true }
    /// What is chosen plays in this app.
    public var isOwn: Bool { isOwn(player) }
    private func isOwn(_ player: RememberedPlayer?) -> Bool { own != nil && player?.id == own?.id }
    public var hasItem: Bool { state?.item != nil && state?.status != .idle }

    // MARK: Choosing and life cycle

    public func choose(_ player: RememberedPlayer?) {
        if player?.id != self.player?.id {
            clock = nil
            info = nil
            lostAt = nil
            notice = nil
            lists.forget()
            // What the finger still asked of the other player ends with it.
            volumeTask?.cancel()
            volumeTask = nil
            volumeDraft = nil
        }
        // Read every time: a pairing may have replaced the token since.
        switch isOwn(player) ? nil : player.flatMap({ secrets.credential(for: $0.id) }) {
        case .key?: protection = .protected
        case .token?:
            if case .open? = protection, player?.id == self.player?.id { break }
            protection = .open(canPair: nil)
        case nil: protection = nil
        }
        // What was wrong with the last choice says nothing about this one.
        if case .lost = phase { phase = .connecting }
        memory.chosenID = player?.id
        self.player = player
        resume()
    }

    /// Starts over at once: on launch, on return to the foreground, on the user's Try again.
    public func resume() {
        suspend()
        guard let player else { phase = .noPlayer; return }
        if phase == .noPlayer || phase == .needsPairing { phase = .connecting }
        loop = Task { [weak self] in await self?.follow(player) }
    }

    /// The app went to the background. The last state stays on screen for the return.
    public func suspend() {
        loop?.cancel()
        loop = nil
        lists.stop()
        client = nil
        if phase == .connected { phase = .connecting }
    }

    /// New Bonjour results. A lost player that shows up is dialled without waiting.
    public func setDiscovered(_ players: [DiscoveredPlayer]) {
        let before = player.flatMap { discovered[$0.id] }
        discovered = Dictionary(players.map { ($0.id, $0.endpoint) }, uniquingKeysWith: { first, _ in first })
        guard loop != nil, let player, let now = discovered[player.id], now != before, case .lost = phase else { return }
        resume()
    }

    public func endpoints(for player: RememberedPlayer) -> [PlayerEndpoint] {
        PlayerRace.candidates(discovered: discovered[player.id], remembered: player.addresses)
    }

    private func follow(_ chosen: RememberedPlayer) async {
        var schedule = ReconnectSchedule()
        while !Task.isCancelled {
            guard isOwn(chosen) || secrets.credential(for: chosen.id) != nil else { phase = .needsPairing; return }
            var wasConnected = false
            do {
                let client = try await connect(self.player ?? chosen).calls
                wasConnected = true
                schedule.reset()
                while true {
                    try await sleep(1)
                    let started = epoch
                    let state = try await client.state()
                    try Task.checkCancellation()
                    if started == epoch { take(state) }
                }
            } catch {
                guard !Task.isCancelled else { return }
                client = nil
                let problem = RemoteProblem(error, player: self.player?.name ?? chosen.name)
                if case .pairAgain = problem { phase = .needsPairing; return }
                // A drop is tried again at once, before the user hears about it.
                if wasConnected { phase = .connecting; continue }
                if lostAt == nil { lostAt = clock?.receivedAt }
                phase = .lost(problem)
                try? await sleep(schedule.next())
            }
        }
    }

    private func connect(_ player: RememberedPlayer) async throws -> Connection {
        if let own, isOwn(player) {
            // Nothing is stored: neither an address nor a key belongs to it.
            let state = try await own.calls.state()
            try Task.checkCancellation()
            return connected(Connection(calls: own.calls, endpoint: nil), own.info, state)
        }
        let endpoints = endpoints(for: player)
        _ = try await PendingPairing.settle(player.id, at: endpoints, secrets: secrets, phone: memory.clientID, transport: transport)
        guard let credential = secrets.credential(for: player.id) else { throw RemoteProblem.pairAgain(player.name) }
        if case .key = credential { protection = .protected }
        let client: PlayerClient
        do {
            client = try await PlayerClient.paired(with: player, at: endpoints, credential: credential, phone: memory.clientID, transport: transport)
        } catch let failed as PlayerRace.AllFailed {
            throw await Explanation.problem(failed, player: player, transport: transport)
        }
        let (info, peer) = try await client.info()
        guard info.id == player.id else { throw RemoteProblem.wrongPlayer }
        guard info.paired else { throw RemoteProblem.pairAgain(info.name) }
        let state = try await client.state()
        try Task.checkCancellation()
        let updated = player.updated(from: info, answeredAt: peer)
        memory.save(updated)
        self.player = updated
        if case .token = credential { protection = .open(canPair: info.offersSecurePairing) }
        return connected(Connection(calls: client, endpoint: client.endpoint), info, state)
    }

    private func connected(_ client: Connection, _ info: PlayerInfo, _ state: PlayerState) -> Connection {
        self.info = info
        self.client = client
        clock = PlaybackClock(state: state, receivedAt: Date())
        lostAt = nil
        lists.connected()
        connections += 1
        phase = .connected
        return client
    }

    // MARK: Library

    public func browse(node: String?, cursor: String? = nil) async throws -> BrowsePage {
        try await ask { try await self.lists.list(.folder(node), cursor: cursor, ask: Self.asking($0)) }
    }

    public func search(source: String, text: String, cursor: String? = nil) async throws -> BrowsePage {
        try await ask { try await self.lists.list(.search(source: source, text: text), cursor: cursor, ask: Self.asking($0)) }
    }

    /// Takes one of the `turns` for each question, and none while the player gets ready.
    public func artwork(path: String, turns: Turns) async throws -> Data {
        try await ask { calls in
            try await self.lists.listed(path, waits: true, ask: Self.asking(calls)) {
                try await turns.take { try await calls.artwork(path: path) }
            }
        }
    }

    private static func asking(_ calls: PlayerCalls) -> Relisting.Ask {
        { list, cursor in
            switch list {
            case .folder(let node): return try await calls.browse(node: node, cursor: cursor)
            case .search(let source, let text): return try await calls.search(source: source, text: text, cursor: cursor)
            }
        }
    }

    /// Whether the player has several accounts to choose from.
    public var sharesAccounts: Bool { !isOwn && protection == .protected && info?.capabilities?.contains("users") == true }

    public func accounts<T>(_ call: (UserCalls) async throws -> T) async throws -> T {
        try await ask { calls in
            guard let calls = calls as? UserCalls else { throw RemoteProblem.other("This player has one account.") }
            return try await call(calls)
        }
    }

    private func ask<T>(_ call: (PlayerCalls) async throws -> T) async throws -> T {
        guard let client else { throw RemoteProblem.unreachable(player?.name ?? "the player") }
        do { return try await call(client.calls) } catch {
            if error is CancellationError || Task.isCancelled { throw CancellationError() }
            throw note(error, from: client)
        }
    }

    /// A refused signature means pairing again, whichever call found out.
    private func note(_ error: Error, from asked: Connection) -> RemoteProblem {
        let problem = RemoteProblem(error, player: player?.name ?? "the player")
        if case .pairAgain = problem, client?.id == asked.id {
            suspend()
            phase = .needsPairing
        }
        return problem
    }

    // MARK: Commands

    public func send(_ action: PlayerAction) {
        var seeks = false
        // Shown at once, otherwise the position jumps back until the reply.
        if case .seek(let seconds) = action {
            seeks = true
            if var moved = clock {
                moved.state.position = seconds
                moved.receivedAt = Date()
                clock = moved
            }
        }
        // What the finger has seen, and not what is on when its turn comes.
        let command = PlayerCommand(action, from: [.next, .previous].contains(action) ? show?.current : nil)
        enqueue(seeks: seeks) { try await $0.command(command) }
    }

    /// What the player reports, except the place while a chosen one is not sent yet.
    private func take(_ state: PlayerState) {
        let now = Date()
        var state = state
        if waitingSeeks > 0, let clock, clock.state.item == state.item { state.position = clock.position(at: now) }
        clock = PlaybackClock(state: state, receivedAt: now)
    }

    public func play(_ item: BrowseItem, from start: PlayRequest.Start = .resume) {
        let request = PlayRequest(item: item.id, start: start)
        plays += 1
        let chosen = plays
        enqueue { calls in
            var isAgain = false
            return try await self.lists.listed(item.id, waits: false, ask: Self.asking(calls)) {
                // Something else was chosen while the list was read.
                if isAgain, chosen != self.plays { throw CancellationError() }
                isAgain = true
                return try await calls.play(request)
            }
        }
    }

    /// Only the newest value is sent while an earlier one is on its way.
    public func setVolume(_ level: Int) {
        volumeDraft = min(max(level, 0), 100)
        guard volumeTask == nil else { return }
        let chosen = player?.id
        volumeTask = Task {
            var sent: Int?
            while !Task.isCancelled, let wanted = volumeDraft, wanted != sent {
                sent = wanted
                let command = PlayerCommand(.volume(wanted))
                await execute(on: chosen) { try await $0.command(command) }
            }
            guard !Task.isCancelled else { return }
            volumeDraft = nil
            volumeTask = nil
        }
    }

    /// Actions run in the order they were tapped.
    private func enqueue(seeks: Bool = false, _ call: @escaping (PlayerCalls) async throws -> PlayerState) {
        let earlier = lastCommand
        let chosen = player?.id
        if seeks { waitingSeeks += 1 }
        lastCommand = Task {
            await earlier?.value
            if seeks { waitingSeeks -= 1 }
            await execute(on: chosen, call)
        }
    }

    /// `chosen`: the player it was meant for. Another one neither gets the command nor its answer.
    private func execute(on chosen: String?, _ call: (PlayerCalls) async throws -> PlayerState) async {
        guard player?.id == chosen else { return }
        guard let client else {
            notice = "Not connected to \(player?.name ?? "a player")."
            return
        }
        epoch += 1
        defer { epoch += 1 }
        do {
            let state = try await call(client.calls)
            guard player?.id == chosen, self.client?.endpoint == client.endpoint else { return }
            take(state)
            notice = nil
        } catch {
            guard player?.id == chosen, !(error is CancellationError) else { return }
            let problem = note(error, from: client)
            switch problem {
            case .unavailable(let message), .other(let message): notice = message
            default: notice = problem.title + "."
            }
        }
    }
}
