import Observation
import RemoteKit
import SwiftUI
import UIKit

/// Ties the player link, discovery and the library's top level together for the screens.
@MainActor @Observable
final class AppModel {
    enum Sheet: String, Identifiable {
        case nowPlaying, feedback
        var id: String { rawValue }
    }
    enum Tab: Hashable { case home, movies, shows, youtube, search }

    let link: PlayerLink
    /// The player inside this app.
    let own: OwnLibrary
    @ObservationIgnored private let updates = TVUpdateController()
    let discovery = PlayerDiscovery()
    let artwork = ArtworkStore()
    let root: PagedList
    private(set) var remembered: [RememberedPlayer]
    /// Remembered players that answered although Bonjour does not show them, for example over an overlay network.
    private(set) var answering: Set<String> = []
    var sheet: Sheet? { willSet { if newValue != nil { own.session.cancelUpdateRestore() } } }
    /// The app starts at Home.
    var tab = Tab.home { willSet { if newValue != tab { own.session.cancelUpdateRestore() } } }
    var homePath = NavigationPath() {
        willSet { if newValue.count != homePath.count { own.session.cancelUpdateRestore() } }
    }
    /// Folders of Home on the screen. One gives way to the next, so for a moment there are two or none.
    var homeFolders = 0
    /// The screen from which the viewer opened the feedback form.
    @ObservationIgnored private(set) var feedbackScreen: Data?

    @ObservationIgnored let memory: PlayerMemory
    @ObservationIgnored let secrets: PlayerSecrets
    @ObservationIgnored private(set) var active = false

    init() {
        let memory = PlayerMemory()
        let secrets = PlayerSecrets()
        let own = OwnLibrary()
        let link = PlayerLink(memory: memory, secrets: secrets, own: own.player)
        self.memory = memory
        self.secrets = secrets
        self.link = link
        self.own = own
        remembered = memory.players
        root = PagedList { try await link.browse(node: nil, cursor: $0) }
        discovery.onChange = { [weak self] in
            guard let self else { return }
            self.link.setDiscovered(self.discovery.players)
        }
        // Under the full-screen video SwiftUI does not tell the views that the scene has changed.
        let center = NotificationCenter.default
        center.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.updates.resignActive() }
        }
        for (name, isFront) in [(UIApplication.didEnterBackgroundNotification, false), (UIApplication.didBecomeActiveNotification, true)] {
            center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { isFront ? self?.enterForeground() : self?.enterBackground() }
            }
        }
        #if OKP_UPDATE_TEST && targetEnvironment(simulator)
        let fixture = ProcessInfo.processInfo.environment
        if fixture["OKP_TEST_REMEMBER_HOST"] == "1", let host = memory.players.first {
            memory.chosenID = host.id
            updateTrace("remembered host")
        }
        #endif
        if memory.chosenID == own.player.id {
            link.choose(own.player.player)
        } else if let id = memory.chosenID, let player = memory.players.first(where: { $0.id == id }) {
            link.choose(player)
        }
        // Home says how the library of this phone is doing, whatever is chosen.
        Task {
            await own.session.start()
            #if OKP_UPDATE_TEST && targetEnvironment(simulator)
            // HTTP fixture credentials intentionally do not persist between launches.
            if let server = fixture["OKP_TEST_RECONNECT"], server.hasPrefix("http://127.0.0.1:"),
               let root = fixture["OKP_TEST_MOVIES"] {
                own.session.address = server
                own.session.allowHTTP = true
                await own.session.pair()
                await own.session.show([root])
            }
            #endif
            // A remote selection stays on its host. Only local playback can be restored here.
            updates.start(own.session)
        }
    }

    /// What is chosen, inside a sentence.
    var chosenName: String { link.isOwn ? "this iPhone" : link.player?.name ?? "the player" }

    /// How the chosen player is doing, when that is not simply connected.
    var linkStatus: String? {
        switch link.phase {
        case .noPlayer, .connected: return nil
        case .connecting: return "Connecting…"
        case .needsPairing: return "Not paired"
        case .lost: return "Not connected"
        }
    }

    /// Another player, other libraries or a private session: no list from before may stay under it.
    /// The main library has the same id everywhere.
    var listsID: String { "\(link.player?.id ?? "") \(link.isOwn ? own.session.policies : 0)" }

    var tabs: [CatalogTab] { Catalog.tabs(root.items) }
    /// Folders without a tab of their own. Home lists them.
    var otherFolders: [BrowseItem] {
        guard let more = tabs.first(where: { $0.kind == .more }) else { return [] }
        return [more.shelf].compactMap { $0 } + more.folders
    }
    var searchSources: [Catalog.Source] { Catalog.searchSources(root.items) }

    // MARK: Life cycle

    func enterForeground() {
        guard !active else { return }
        active = true
        own.video.enterForeground()
        discovery.start()
        link.resume()
    }

    func enterBackground() {
        guard active else { return }
        active = false
        own.video.enterBackground()
        discovery.stop()
        link.suspend()
    }

    /// What the player offers can change while the phone stays connected. The list stays until the answer.
    func reloadRoot() async {
        guard link.phase == .connected, !link.isOwn || own.session.isOpen else { return }
        await root.reload()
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
        own.session.cancelUpdateRestore()
        remembered = memory.players
        if link.player?.id != player.id { root.clear() }
        link.choose(player)
        openLibrary()
    }

    private func openLibrary() {
        sheet = nil
        homePath = NavigationPath()
        tab = .movies
    }

    func goHome(_ route: HomeView.Route? = nil) {
        sheet = nil
        homePath = NavigationPath()
        if let route { homePath.append(route) }
        tab = .home
    }

    func pairAgain() { goHome(link.player.map { .pair(id: $0.id) }) }

    func openFeedback() {
        // Before the form covers it. The viewer decides whether it goes along; a private session offers it not at all.
        feedbackScreen = link.isOwn && own.session.privateSession ? nil : FeedbackPicture.ofScreen()
        sheet = .feedback
    }

    /// What plays on another player goes on there, and nothing about its pairing changes.
    func useThisPhone() {
        own.session.cancelUpdateRestore()
        if !link.isOwn {
            root.clear()
            link.choose(own.player.player)
        }
        openLibrary()
        Task { await own.session.start() }
    }

    /// Other libraries may be shown now, or none. What is on the screen is from before that.
    func ownLibraryChanged() {
        guard link.isOwn else { return }
        root.clear()
        if own.session.isOpen { link.resume() }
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
        own.session.cancelUpdateRestore()
        link.play(item, from: start)
        // The film itself comes to the front here.
        sheet = link.isOwn ? nil : .nowPlaying
    }

    /// What stands in the way of the library, if anything.
    var obstacle: RemoteProblem? {
        switch link.phase {
        case .lost(let problem): return problem
        case .needsPairing: return .pairAgain(link.player?.name ?? "The player")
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
