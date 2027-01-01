import Observation
import RemoteKit
import UIKit

/// A destination for the phone's library. A new session starts on the phone.
@MainActor @Observable
final class TVLaunch {
    var destination = "" { didSet { if destination != oldValue { cancel() } } }
    func name(for id: String) -> String { memory.shortcutName(for: id) }
    func setName(_ value: String, for id: String) {
        memory.setShortcutName(value, for: id)
        cancel()
    }
    let openers = HomeOpeners()
    /// A link that wants to be the way to open a TV. Nothing is kept before the viewer has agreed.
    var offer: OpenerOffer?
    let memory = OpeningMemory(build: Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "")
    private(set) var status: String?
    var problem: String?
    private var shortcut: TVShortcut?
    private var reply: TVShortcut.Result?
    private var job: Task<Void, Never>?
    private var attempt = UUID()
    /// The viewer stopped it in Shortcuts.
    private var wasStopped = false

    func cancel() {
        attempt = UUID()
        job?.cancel()
        job = nil
        status = nil
        shortcut = nil
        reply = nil
    }

    func receive(_ url: URL) {
        if let result = shortcut?.receive(url) { reply = result }
        else if shortcut == nil, status == nil, url.scheme == "okplayerremote", url.host == "wake" {
            problem = "This request has expired. Try again."
        }
    }

    func receive(opener url: URL, players: [RememberedPlayer]) {
        offer = nil
        switch OpenerOffer.read(url, players: players) {
        case .success(let asked): offer = asked
        case .failure(let why): problem = why.message
        }
    }

    /// The viewer has agreed.
    func accept(_ offer: OpenerOffer) -> Bool {
        cancel()
        guard openers.save(offer) else {
            problem = "This iPhone could not save the token. Unlock it and open the link again."
            return false
        }
        memory.startAnew(offer.player.id)
        return true
    }

    /// `byItself`: without the button, the app goes to Shortcuts only when that has worked before.
    func send(_ item: BrowseItem?, from start: PlayRequest.Start, to tv: RememberedPlayer, byItself: Bool = false, model: AppModel) {
        cancel()
        problem = nil
        wasStopped = false
        let current = attempt
        let phonePolicy = model.link.isOwn ? model.own.session.policies : nil
        let source = model.link.player?.id
        let valid = {
            self.attempt == current && model.link.player?.id == source &&
            TVSelection.permits(phonePolicy: phonePolicy, current: model.own.session.policies,
                                isPrivate: model.own.session.privateSession) &&
            model.remembered.contains { $0.id == tv.id && $0.platform == "tvos" }
        }
        status = "Connecting to \(tv.name)…"
        job = Task {
            defer { if attempt == current { cancel() } }
            guard case .key(let key)? = model.secrets.credential(for: tv.id) else {
                problem = "Pair with \(tv.name) again in Settings."
                return
            }
            @MainActor func connect() async -> PlayerClient? {
                guard valid(), model.active else { return nil }
                return try? await PlayerClient.paired(with: tv, at: model.link.endpoints(for: tv),
                                                      credential: .key(key), phone: model.memory.clientID)
            }
            var client = await connect()
            guard valid(), model.active else { return }
            let neededWake = client == nil
            var silence = ""
            if neededWake {
                memory.attempted(tv.id)
                status = "Opening OK Player on \(tv.name)…"
                let opener = openers.opener(for: tv.id)
                let ways = TVOpener.ways(to: tv.id, byItself: byItself, hasHomeOpener: opener != nil, memory: memory)
                var home: (() async -> Bool)?
                if ways.contains(.home), let opener { home = { await opener.open() } }
                var byShortcut: (() async -> Bool)?
                if ways.contains(.shortcut) { byShortcut = { await self.wake(tv, model.autoOpening) } }
                let opened = await TVOpener.open(home: home, shortcut: byShortcut, valid: valid) { patience -> PlayerClient? in
                    if patience > 0 { self.status = "Waiting for \(tv.name)…" }
                    let end = ContinuousClock.now + .seconds(patience)
                    repeat {
                        if let player = await connect() { return player }
                        do { try await Task.sleep(for: .milliseconds(500)) } catch { return nil }
                    } while valid() && .now < end
                    return nil
                }
                client = opened.player
                silence = TVOpener.problem(on: tv.name, hasHomeOpener: opener != nil, way: opened.way)
                // Only what came after Shortcuts says something about the shortcut.
                if valid(), opened.way == .shortcut { memory.note(client == nil ? .playerSilent : .playerAnswered, for: tv.id) }
            }
            guard valid(), model.active else { return }
            guard let client else {
                // Shortcuts has told its own trouble already, and a Cancel there needs no words.
                if problem == nil, !wasStopped { problem = silence }
                return
            }
            do {
                let info = try await client.info().info
                guard valid(), model.active else { return }
                guard info.id == tv.id, info.platform == "tvos", info.paired else {
                    problem = "Pair with \(tv.name) again in Settings."
                    return
                }
                // The film plays as the one who has chosen it. A player with one account plays it as before.
                if model.link.isOwn, info.capabilities?.contains("users") == true, let user = model.own.users.current {
                    status = "Opening the library of \(user.name) on \(tv.name)…"
                    try await UserVisit.open(user.id, on: client, valid: { valid() && model.active }) { await model.own.session.approve($0) }
                }
                guard let item else {
                    status = "Waiting for the library on \(tv.name)…"
                    do {
                        _ = try await TVSelection.ready(valid: { valid() && model.active },
                                                        read: { try await client.browse(node: nil) })
                    } catch let fault as PlayerFault where fault.code == "unavailable" {
                        // Open the normal retry screen if sign-in still has not finished.
                    }
                    if valid(), model.active { model.arrive(at: tv) }
                    return
                }
                status = "Finding the video on \(tv.name)…"
                try await TVSelection.start(item, from: start, replaces: !model.link.isOwn && !neededWake, valid: { valid() && model.active }, search: {
                    try await client.search(source: "jellyfin", text: String(item.title.prefix(200)))
                }, state: {
                    try await client.state().status
                }, play: { request in
                    self.status = "Starting on \(tv.name)…"
                    _ = try await client.play(request)
                }, wait: {
                    self.status = "Waiting for the library on \(tv.name)…"
                    try await Task.sleep(for: .seconds(1))
                })
                guard valid(), model.active else { return }
                model.arrive(at: tv)
                model.sheet = .nowPlaying
            } catch {
                guard valid(), !(error is CancellationError) else { return }
                switch error {
                case TVSelection.Failure.busy: problem = "\(tv.name) already has a video open. Close it first."
                case TVSelection.Failure.playerError: problem = "Dismiss the playback error on \(tv.name) first."
                case UserVisit.Failure.refused: problem = "Jellyfin did not let \(tv.name) in as \(model.ownUser ?? "you"). Check Quick Connect on the server."
                case UserVisit.Failure.silent: problem = "\(tv.name) did not open the library of \(model.ownUser ?? "this user"). Try again."
                case TVSelection.Failure.missing:
                    problem = "The TV search did not return this video. Open the film or episode in the library on \(tv.name)."
                case let fault as PlayerFault where fault.code == "unavailable": problem = fault.message
                default: problem = "Could not start the video on \(tv.name). Check OK Player on the TV."
                }
            }
        }
    }

    private func setupHint(_ tv: RememberedPlayer, otherwise message: String) {
        let key = "tvWakeHint." + tv.id
        if UserDefaults.standard.bool(forKey: key) { problem = message; return }
        UserDefaults.standard.set(true, forKey: key)
        problem = "In Shortcuts, create “OK TV” with Wake Apple TV and Open App on Apple TV → OK Player for \(tv.name). For another name, open Settings in this app."
    }

    private func wake(_ tv: RememberedPlayer, _ opening: AutoOpening) async -> Bool {
        let callback = TVShortcut()
        let configured = name(for: tv.id)
        guard let url = callback.url(name: configured) else {
            setupHint(tv, otherwise: "\(tv.name) is offline. Set a shortcut name in Settings.")
            return false
        }
        shortcut = callback
        status = "Opening OK Player on \(tv.name)…"
        let end = ContinuousClock.now + .seconds(60)
        opening.leavesForShortcuts()
        let opened = await UIApplication.shared.open(url)
        if !opened { opening.staysHere() }
        guard !Task.isCancelled else { return false }
        guard opened else { problem = "Could not open Shortcuts on this iPhone."; return false }
        while !Task.isCancelled, .now < end {
            switch reply {
            case .success: return true
            case .cancel:
                wasStopped = true
                return false
            case .error:
                memory.note(.shortcutFailed, for: tv.id)
                setupHint(tv, otherwise: "Shortcuts could not run “\(configured)”. Check its name and Apple TV actions.")
                return false
            case nil: break
            }
            do { try await Task.sleep(for: .milliseconds(150)) } catch { return false }
        }
        if !Task.isCancelled {
            memory.note(.shortcutFailed, for: tv.id)
            setupHint(tv, otherwise: "Shortcuts did not return in time. Try again.")
        }
        return false
    }
}
