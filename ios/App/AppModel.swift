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
    let discovery = PlayerDiscovery { BonjourBrowser() }
    let tvLaunch = TVLaunch()
    let autoOpening = AutoOpening()
    var televisions: [RememberedPlayer] { remembered.filter { $0.platform == "tvos" } }
    var playbackTV: RememberedPlayer? {
        guard link.isOwn, !own.session.privateSession else { return nil }
        return televisions.first { $0.id == tvLaunch.destination }
    }
    /// The chosen Apple TV while it does not answer. Every tab offers to open OK Player there.
    var closedTV: RememberedPlayer? {
        guard let tv = link.player, tv.platform == "tvos", case .lost(let problem) = link.phase, problem.mayBeClosed else { return nil }
        return tv
    }
    let artwork = ArtworkStore()
    let root: PagedList
    /// The rows of Home.
    let home: HomeShelves
    private(set) var remembered: [RememberedPlayer]
    /// Remembered players that answered although Bonjour does not show them, for example over an overlay network.
    private(set) var answering: Set<String> = []
    var sheet: Sheet?
    /// The app starts at Home.
    var tab = Tab.home
    var homePath = NavigationPath()
    /// Pages of Settings on the screen. One gives way to the next, so for a moment there are two or none.
    var settingsPages = 0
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
        home = HomeShelves { try await link.browse(node: $0) }
        discovery.onChange = { [weak self] in
            guard let self else { return }
            self.link.setDiscovered(self.discovery.players)
        }
        // Under the full-screen video SwiftUI does not tell the views that the scene has changed.
        let center = NotificationCenter.default
        for (name, isFront) in [(UIApplication.didEnterBackgroundNotification, false), (UIApplication.didBecomeActiveNotification, true)] {
            center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { isFront ? self?.enterForeground() : self?.enterBackground() }
            }
        }
        if memory.chosenID == own.player.id {
            link.choose(own.player.player)
        } else if let id = memory.chosenID, let player = memory.players.first(where: { $0.id == id }) {
            link.choose(player)
        }
        // Settings says how the library of this phone is doing, whatever is chosen.
        Task { await own.session.start() }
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
    /// Folders without a tab of their own. Home lists them under its rows.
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
        openTV()
    }

    /// An answer from Shortcuts. It may have started this app anew, and that is no reason to go there again.
    func receive(_ url: URL) {
        if OpenerOffer.isOne(url) {
            tvLaunch.receive(opener: url, players: remembered)
            return
        }
        if active {
            // Shortcuts answered without taking the screen, so no return is due.
            autoOpening.staysHere()
            autoOpening.cancel()
        } else {
            autoOpening.leavesForShortcuts()
        }
        tvLaunch.receive(url)
    }

    /// The viewer lets this service open the TV. It may do so at once.
    func accept(_ offer: OpenerOffer) {
        if tvLaunch.accept(offer), active { openTV() }
    }

    /// The chosen Apple TV opens without a tap, whatever tab is in front.
    private func openTV() {
        guard let tv = link.player else { return }
        autoOpening.onAttempt = { [weak self] in self?.tvLaunch.memory.attempted(tv.id) }
        autoOpening.appCameToFront(look: { [weak self] in
            guard let self else { return .settled }
            let (own, mask) = WiFi.address
            return AutoOpening.Facts(phase: self.link.phase, isChosenTV: tv.platform == "tvos" && self.link.player?.id == tv.id, isPrivate: self.own.session.privateSession,
                                     isAllowed: self.tvLaunch.memory.opensItself(tv.id, hasHomeOpener: self.tvLaunch.openers.opener(for: tv.id) != nil), isOpening: self.tvLaunch.status != nil,
                                     isHome: HomeNetwork.holds(self.link.player?.addresses ?? [], own: own, mask: mask)).sight
        }, open: { [weak self] in
            guard let self else { return }
            self.tvLaunch.send(nil, from: .resume, to: tv, byItself: true, model: self)
        })
    }

    func enterBackground() {
        guard active else { return }
        active = false
        own.video.enterBackground()
        discovery.stop()
        link.suspend()
        autoOpening.cancel()
    }

    /// What the player offers can change while the phone stays connected. The list stays until the answer.
    func reloadRoot() async {
        guard link.phase == .connected, !link.isOwn || own.session.isOpen else { return }
        await root.reload()
    }

    func reloadHome() async {
        guard link.phase == .connected, !link.isOwn || own.session.isOpen else { return }
        await home.reload()
    }

    /// Nothing of another player, another account or other libraries stays on the screen.
    private func clearLists() {
        root.clear()
        home.clear()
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

    /// The TV answers now. Somebody who had chosen it stays on the same tab, and its lists are loaded again.
    func arrive(at tv: RememberedPlayer) {
        if link.player?.id == tv.id { link.resume() } else { use(tv) }
    }

    func use(_ player: RememberedPlayer) {
        tvLaunch.cancel()
        remembered = memory.players
        if link.player?.id != player.id { clearLists() }
        link.choose(player)
        goHome()
    }

    func goHome() {
        sheet = nil
        homePath = NavigationPath()
        tab = .home
    }

    /// The page for what is set up once, or one under it. Back leads to Home.
    func openSettings(_ page: HomeView.Route? = nil) {
        goHome()
        homePath.append(HomeView.Route.settings)
        if let page { homePath.append(page) }
    }

    func pairAgain() { openSettings(link.player.map { .pair(id: $0.id) }) }

    func openFeedback() {
        // Before the form covers it. The viewer decides whether it goes along; a private session offers it not at all.
        feedbackScreen = link.isOwn && own.session.privateSession ? nil : FeedbackPicture.ofScreen()
        sheet = .feedback
    }

    /// What plays on another player goes on there, and nothing about its pairing changes.
    func useThisPhone() {
        tvLaunch.cancel()
        if !link.isOwn {
            tvLaunch.destination = ""
            clearLists()
            link.choose(own.player.player)
        }
        goHome()
        Task { await own.session.start() }
    }

    /// Who watches on this phone, while it plays for itself.
    var ownUser: String? { link.isOwn ? own.users.current?.name ?? own.session.user : nil }

    /// Somebody else watches on this phone. Their films, their places and their libraries come at once.
    func use(_ user: TVUser) {
        tvLaunch.cancel()
        if !link.isOwn { useThisPhone() } else { goHome() }
        Task { await own.session.use(user.id) }
    }

    /// The form for one more sign-in stands on Home.
    func addUser() {
        tvLaunch.cancel()
        if !link.isOwn { useThisPhone() } else { goHome() }
        Task { await own.session.addUser() }
    }

    /// Other libraries may be shown now, or none. What is on the screen is from before that.
    func ownLibraryChanged() {
        guard link.isOwn else { return }
        tvLaunch.cancel()
        clearLists()
        if own.session.isOpen { link.resume() }
    }

    func forget(_ player: RememberedPlayer) {
        if tvLaunch.destination == player.id { tvLaunch.destination = "" }
        tvLaunch.memory.forget(player.id)
        tvLaunch.openers.remove(player.id)
        tvLaunch.cancel()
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
            clearLists()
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
        tvLaunch.cancel()
        if let tv = playbackTV {
            tvLaunch.send(item, from: start, to: tv, model: self)
            return
        }
        if !link.isOwn, let tv = link.player, tv.platform == "tvos", link.phase != .connected {
            tvLaunch.send(item, from: start, to: tv, model: self)
            return
        }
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
            case .failed: return .searchFailed
            default: return discovery.players.isEmpty ? .noPlayers : nil
            }
        case .connecting, .connected: return root.items.isEmpty ? root.problem : nil
        }
    }

    static var phoneName: String { UIDevice.current.name }

    static func openSystemSettings() {
        if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
    }
}
