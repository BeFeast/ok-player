import Observation
import RemoteKit
import SwiftUI
import UIKit

/// Ties the player link, discovery and the library's top level together for the screens.
@MainActor @Observable
final class AppModel {
    enum Sheet: String, Identifiable {
        case players, addAddress, pairAgain, nowPlaying
        var id: String { rawValue }
    }

    let link: PlayerLink
    let discovery = PlayerDiscovery()
    let artwork = ArtworkStore()
    let root: PagedList
    private(set) var remembered: [RememberedPlayer]
    /// Remembered players that answered although Bonjour does not show them, for example over an overlay network.
    private(set) var answering: Set<String> = []
    var sheet: Sheet?

    @ObservationIgnored let memory: PlayerMemory
    @ObservationIgnored let secrets: PlayerSecrets
    @ObservationIgnored private var active = false

    init() {
        let memory = PlayerMemory()
        let secrets = PlayerSecrets()
        let link = PlayerLink(memory: memory, secrets: secrets)
        self.memory = memory
        self.secrets = secrets
        self.link = link
        remembered = memory.players
        root = PagedList { try await link.browse(node: nil, cursor: $0) }
        discovery.onChange = { [weak self] in
            guard let self else { return }
            self.link.setDiscovered(self.discovery.players)
        }
        if let id = memory.chosenID, let player = memory.players.first(where: { $0.id == id }) {
            link.choose(player)
        }
    }

    var tabs: [CatalogTab] { Catalog.tabs(root.items) }
    var searchSources: [Catalog.Source] { Catalog.searchSources(root.items) }

    // MARK: Life cycle

    func enterForeground() {
        guard !active else { return }
        active = true
        discovery.start()
        link.resume()
    }

    func enterBackground() {
        active = false
        discovery.stop()
        link.suspend()
    }

    // MARK: Players

    struct PlayerEntry: Identifiable {
        var id: String
        var name: String
        var platform: String
        var isPaired: Bool
    }

    var running: [PlayerEntry] {
        var list = discovery.players.map { PlayerEntry(id: $0.id, name: $0.name, platform: $0.platform, isPaired: isPaired($0.id)) }
        for player in remembered where !list.contains(where: { $0.id == player.id }) {
            let connected = link.player?.id == player.id && link.phase == .connected
            if connected || answering.contains(player.id) {
                list.append(PlayerEntry(id: player.id, name: player.name, platform: player.platform, isPaired: isPaired(player.id)))
            }
        }
        return list
    }

    var missing: [RememberedPlayer] {
        let here = Set(running.map(\.id))
        return remembered.filter { !here.contains($0.id) }
    }

    private func isPaired(_ id: String) -> Bool {
        if link.player?.id == id {
            if link.phase == .needsPairing { return false }
            if case .lost(.anotherDevice) = link.phase { return false }
        }
        return remembered.contains { $0.id == id } && secrets.credential(for: id) != nil
    }

    /// Asks the remembered addresses of players that Bonjour does not show.
    func lookForRemembered() async {
        var found = Set<String>()
        for player in remembered where !discovery.players.contains(where: { $0.id == player.id }) {
            guard let credential = secrets.credential(for: player.id) else { continue }
            let client = try? await PlayerClient.paired(with: player, at: link.endpoints(for: player), credential: credential, phone: memory.clientID)
            if client != nil { found.insert(player.id) }
        }
        if !Task.isCancelled { answering = found }
    }

    func use(_ player: RememberedPlayer) {
        remembered = memory.players
        if link.player?.id != player.id { root.clear() }
        link.choose(player)
        sheet = nil
    }

    func forget(_ player: RememberedPlayer) {
        if let credential = secrets.credential(for: player.id) {
            let (endpoints, phone) = (link.endpoints(for: player), memory.clientID)
            // Best effort: a player that is off keeps the phone in its list until it is removed there.
            Task {
                try? await PlayerClient.paired(with: player, at: endpoints, credential: credential, phone: phone).unpair()
            }
        }
        secrets.remove(player.id)
        memory.forget(player.id)
        remembered = memory.players
        if link.player?.id == player.id {
            link.choose(nil)
            root.clear()
        }
    }

    func pairing(id: String) -> Pairing {
        let known = remembered.first { $0.id == id } ?? RememberedPlayer(id: id, name: "")
        return Pairing(expected: id, candidates: link.endpoints(for: known), memory: memory, secrets: secrets)
    }

    func pairing(address: PlayerAddress) -> Pairing {
        Pairing(expected: nil, candidates: [PlayerEndpoint(address)], typed: address, memory: memory, secrets: secrets)
    }

    // MARK: Playing

    func play(_ item: BrowseItem, from start: PlayRequest.Start = .resume) {
        link.play(item, from: start)
        sheet = .nowPlaying
    }

    /// What stands in the way of the library, if anything.
    var obstacle: RemoteProblem? {
        switch link.phase {
        case .lost(let problem): return problem
        case .needsPairing: return .pairAgain(link.player?.name ?? "the player")
        case .noPlayer:
            switch discovery.status {
            case .denied: return .localNetworkDenied
            default: return discovery.players.isEmpty ? .noPlayers : nil
            }
        case .connecting, .connected: return root.items.isEmpty ? root.problem : nil
        }
    }

    static var phoneName: String { UIDevice.current.name }

    static func openSettings() {
        if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
    }
}
