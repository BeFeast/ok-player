import Observation
import RemoteKit
import UIKit

/// A destination for the phone's library. A new session starts on the phone.
@MainActor @Observable
final class TVLaunch {
    var destination = "" { didSet { if destination != oldValue { cancel() } } }
    func name(for id: String) -> String { names[id] ?? TVShortcut.defaultName }
    func setName(_ value: String, for id: String) {
        names[id] = value
        UserDefaults.standard.set(names, forKey: "tvShortcutNames")
        cancel()
    }
    private var names = UserDefaults.standard.dictionary(forKey: "tvShortcutNames") as? [String: String] ?? [:]
    let memory = OpeningMemory(build: Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "")
    private(set) var status: String?
    var problem: String?
    private var shortcut: TVShortcut?
    private var reply: TVShortcut.Result?
    private var job: Task<Void, Never>?
    private var attempt = UUID()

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

    func send(_ item: BrowseItem?, from start: PlayRequest.Start, to tv: RememberedPlayer, model: AppModel) {
        cancel()
        problem = nil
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
                problem = "Pair with \(tv.name) again from Home."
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
            if neededWake {
                guard await wake(tv, model.autoOpening), valid() else { return }
                status = "Waiting for \(tv.name)…"
                let end = ContinuousClock.now + .seconds(25)
                while valid(), .now < end {
                    if let player = await connect() { client = player; break }
                    do { try await Task.sleep(for: .milliseconds(500)) } catch { return }
                }
            }
            guard valid(), model.active else { return }
            if neededWake { memory.note(client == nil ? .playerSilent : .playerAnswered, for: tv.id) }
            guard let client else {
                problem = "\(tv.name) did not answer. Check Wi-Fi and Phone Remote in OK Player on Apple TV."
                return
            }
            do {
                let info = try await client.info().info
                guard valid(), model.active else { return }
                guard info.id == tv.id, info.platform == "tvos", info.paired else {
                    problem = "Pair with \(tv.name) again from Home."
                    return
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
        problem = "In Shortcuts, create “OK TV” with Wake Apple TV and Open App on Apple TV → OK Player for \(tv.name). For another name, edit Home."
    }

    private func wake(_ tv: RememberedPlayer, _ opening: AutoOpening) async -> Bool {
        let callback = TVShortcut()
        let configured = name(for: tv.id)
        guard let url = callback.url(name: configured) else {
            setupHint(tv, otherwise: "\(tv.name) is offline. Set a shortcut name in Home.")
            return false
        }
        shortcut = callback
        status = "Opening OK Player on \(tv.name)…"
        let end = ContinuousClock.now + .seconds(60)
        memory.attempted(tv.id)
        opening.leavesForShortcuts()
        let opened = await UIApplication.shared.open(url)
        if !opened { opening.staysHere() }
        guard !Task.isCancelled else { return false }
        guard opened else { problem = "Could not open Shortcuts on this iPhone."; return false }
        while !Task.isCancelled, .now < end {
            switch reply {
            case .success: return true
            case .cancel: return false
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
