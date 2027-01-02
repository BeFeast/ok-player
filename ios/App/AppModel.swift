import Observation
import RemoteKit
import SwiftUI
import UIKit

/// Ties the player link, discovery and the library's top level together for the screens.
@MainActor @Observable
final class AppModel {
    enum Sheet: Identifiable, Equatable {
        case nowPlaying, feedback
        /// A film or an episode, before it plays.
        case title(BrowseItem)

        var id: String {
            switch self {
            case .nowPlaying: "nowPlaying"
            case .feedback: "feedback"
            case .title(let item): "title " + item.id
            }
        }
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
    /// YouTube on this phone itself.
    let webVideos = WebVideos()
    let root: PagedList
    /// The rows of Home.
    let home: HomeShelves
    /// Home as the last start left it.
    @ObservationIgnored private let homeMemory = HomeMemory(file: .cachesDirectory.appending(path: "Home/home.json"))
    /// Where the large pictures are, until the player has said it again.
    private var savedServer: String?
    /// The accounts of the chosen player that this phone may use. Nil for one without a choice.
    private(set) var playerUsers: PlayerUsers?
    /// An account is being opened or added.
    private(set) var userJob: Task<Void, Never>?
    var userProblem: String?
    private struct Lists: Equatable { var player: String?; var user: String? }
    @ObservationIgnored private var listsOf: Lists?
    /// The account of this phone whose rows are on the screen.
    @ObservationIgnored private var savedUser: String?
    @ObservationIgnored private var waitingPlay: Task<Void, Never>?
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
        artwork.keeps = { [weak self] in self.map { !($0.link.isOwn && $0.own.session.privateSession) } ?? false }
        artwork.tidy()
        // Who watches here is in the keychain. When that cannot be read, nobody is known to have signed out.
        if (try? own.users.load()) != nil { homeMemory.keep(only: own.users.list.map(\.id), of: own.player.id) }
        showSavedHome()
        savedUser = own.users.currentID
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
        let (player, user, server) = (link.player?.id, homeUser, pictureServer)
        await home.reload()
        // A failure, or somebody else: then the last good one stays. A player shows a phone only what it may see.
        guard !Task.isCancelled, let player, player == link.player?.id, user == homeUser, home.gaps.isEmpty, !home.isSaved,
              home.standing == .shown || home.standing == .empty, !(link.isOwn && own.session.privateSession) else { return }
        homeMemory.save(home.saved(server: server), player, user: user)
    }

    /// Whose lists Home shows.
    private var homeUser: String? { link.isOwn ? own.users.currentID : link.state?.user }

    /// The server with the large pictures, as the chosen player uses it.
    var pictureServer: String? {
        let known = link.isOwn ? own.session.address : playerUsers?.server ?? ""
        return known.isEmpty ? savedServer : known
    }

    /// What the last start left, until the player answers. `user`: whose, when that is known.
    private func showSavedHome(of user: String?? = nil) {
        savedServer = nil
        guard let player = link.player?.id, !(link.isOwn && own.session.privateSession) else { return }
        if link.isOwn {
            guard let current = own.users.currentID, let saved = homeMemory.load(player, user: current) else { return }
            home.show(saved)
            savedServer = saved.server
        } else if let user {
            guard let saved = homeMemory.load(player, user: user) else { return }
            home.show(saved)
            savedServer = saved.server
        } else if let (user, saved) = homeMemory.last(player) {
            // Somebody else may be open there by now. Then these go at once.
            if let user { listsOf = Lists(player: player, user: user) }
            home.show(saved)
            savedServer = saved.server
        }
    }

    /// Nothing of another player, another account or other libraries stays on the screen.
    private func clearLists() {
        if case .title = sheet { sheet = nil }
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
        let isOther = link.player?.id != player.id
        link.choose(player)
        if isOther {
            listsOf = nil
            showSavedHome()
        }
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
            showSavedHome()
        }
        goHome()
        Task { await own.session.start() }
    }

    /// Who watches on this phone.
    var ownUser: String? { own.users.current?.name ?? own.session.user }
    /// Whose lists are on the screen, on this phone or on a player that has several accounts.
    var listUser: String? {
        link.isOwn ? ownUser : playerUsers?.users.first { $0.id == link.state?.user }?.name
    }
    /// The account of the household, for a phone that does not have it yet.
    var offeredUser: PlayerUser? { playerUsers?.offered(known: own.users.list.map(\.id)) }

    /// Another account is open on the player, or another player is chosen. The lists of the one before go.
    func readPlayerUsers() async {
        guard link.phase == .connected, link.sharesAccounts else {
            if link.isOwn || link.phase == .noPlayer { (playerUsers, listsOf) = (nil, nil) }
            return
        }
        let (player, user) = (link.player?.id, link.state?.user)
        if let listsOf, listsOf != Lists(player: player, user: user) {
            clearLists()
            if let user { showSavedHome(of: user) }
        }
        listsOf = Lists(player: player, user: user)
        let users = try? await link.accounts { try await $0.users() }
        guard link.player?.id == player else { return }
        playerUsers = users
        await reloadRoot()
        await reloadHome()
    }

    /// Changes the account on the player. One of this phone that it does not have comes along.
    func usePlayerUser(_ id: String) {
        guard userJob == nil, let player = link.player?.id else { return }
        userJob = Task {
            defer { userJob = nil }
            do {
                // Only the one who is open on this phone can let the player in.
                if playerUsers?.users.contains(where: { $0.id == id }) != true, own.users.currentID != id { await own.session.use(id) }
                try await link.accounts { calls in
                    try await UserVisit.open(id, on: calls, valid: { link.player?.id == player }) { await own.session.approve($0) }
                }
                goHome()
            } catch {
                guard !(error is CancellationError), link.player?.id == player else { return }
                switch error {
                case RemoteProblem.unavailable(let why), RemoteProblem.other(let why): userProblem = why
                case UserVisit.Failure.refused: userProblem = "Jellyfin did not let \(chosenName) in. Check Quick Connect on the server."
                default: userProblem = "\(chosenName) did not change the user. Try again."
                }
            }
        }
    }

    /// This phone signs in as the household of the player, which approves the code. Nobody types one.
    func takeOffer(_ user: PlayerUser) {
        guard userJob == nil, let server = playerUsers?.server else { return }
        let session = own.session
        userJob = Task {
            defer { userJob = nil }
            await session.addUser()
            session.address = server
            let pairing = Task { await session.pair() }
            let end = ContinuousClock.now + .seconds(25)
            while session.code == nil, session.error == nil, .now < end { try? await Task.sleep(for: .milliseconds(100)) }
            if let code = session.code {
                do { try await link.accounts { try await $0.approve(code: code) } } catch {
                    userProblem = (error as? RemoteProblem)?.detail ?? "\(chosenName) could not approve the sign-in."
                    await session.signOut()
                }
            }
            await pairing.value
            guard session.user != nil else {
                if userProblem == nil { userProblem = session.error ?? "Could not sign in as \(user.name)." }
                await session.cancelAdding()
                return
            }
            // Its libraries are chosen next, on Home.
            if !session.isOpen { useThisPhone() }
        }
    }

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
        if own.session.error == nil { homeMemory.keep(only: own.users.list.map(\.id), of: own.player.id) }
        // Right after a start the saved rows are of the same account and the same libraries.
        if home.isSaved, savedUser == own.users.currentID, !own.session.privateSession {
            root.clear()
        } else {
            clearLists()
            if savedUser != own.users.currentID {
                showSavedHome()
            } else if let user = savedUser {
                // Other libraries of the same account. The old rows show what may not be chosen any more.
                homeMemory.save(nil, own.player.id, user: user)
            }
        }
        savedUser = own.users.currentID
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
        homeMemory.forget(player.id)
        artwork.forgetAll()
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

    /// Where a film plays. Nil: on this phone.
    var playPlace: String? { link.isOwn ? playbackTV?.name : link.player?.name }
    func playLabel(isBegun: Bool) -> String {
        let verb = isBegun ? "Resume" : "Play"
        return playPlace.map { "\(verb) on \($0)" } ?? verb
    }

    /// What plays, if it is this title.
    func playing(_ item: BrowseItem) -> PlayerState? {
        guard link.hasItem, let state = link.state, state.item?.title == item.title, state.status == .playing || state.status == .paused else { return nil }
        return state
    }

    /// The button of a title. While that plays, it stops it and goes on, and begins nothing anew.
    func press(_ item: BrowseItem) {
        if let now = playing(item) { link.send(now.status == .playing ? .pause : .play) } else { play(item) }
    }

    /// A YouTube video on this phone. What plays here makes room; what another player does goes on.
    func watch(_ item: BrowseItem) {
        if own.session.presentation != nil { _ = own.session.pause(true) }
        webVideos.playing = item
    }

    /// A tap on a title in a list.
    func open(_ item: BrowseItem) {
        if item.hasPage { sheet = .title(item) } else { play(item) }
    }

    func play(_ item: BrowseItem, from start: PlayRequest.Start = .resume) {
        if link.phase == .connecting, playbackTV == nil {
            // The rows are there before the connection is. The tap counts.
            waitingPlay?.cancel()
            let chosen = link.player?.id
            waitingPlay = Task {
                for _ in 0..<40 where link.phase == .connecting && !Task.isCancelled { try? await Task.sleep(for: .milliseconds(100)) }
                guard !Task.isCancelled, chosen == link.player?.id else { return }
                begin(item, from: start)
            }
            return
        }
        waitingPlay?.cancel()
        begin(item, from: start)
    }

    private func begin(_ item: BrowseItem, from start: PlayRequest.Start) {
        tvLaunch.cancel()
        // The banner about the TV, and a film on this phone, are under its page.
        if case .title = sheet { sheet = nil }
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
