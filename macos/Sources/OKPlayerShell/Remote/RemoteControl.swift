import Foundation

/// What remote control needs from the player. `PlayerApp` implements it over the paths a
/// click takes; tests stand in for it.
protocol RemotePlayer: AnyObject {
    /// Counts opens, so that opening the same address again is still a new source.
    var remoteOpenCount: UInt64 { get }
    /// The song of an album, which plays beside the session.
    var remoteTrack: ObjectIdentifier? { get }
    var remoteArtwork: RemoteArtworkImage? { get }
    /// Without `source`, `artwork` and `failedPlay`, which the controller keeps.
    func remoteState() -> RemoteHostState
    /// Returns whether the player took it.
    @discardableResult
    func run(_ command: PhoneCommand) -> Bool
    /// Open what the phone chose as if it had been clicked. `wanted` turns false when
    /// another choice or a stop replaced it; `failed` gets one sentence.
    func play(_ request: PhonePlay, wanted: @escaping () -> Bool, failed: @escaping (String) -> Void)
    /// Let the server browse with the library's own client.
    func shareLibrary(with server: OpaquePointer)
    /// The player's own YouTube sign-in may be used.
    var remoteAccountConnected: Bool { get }
    /// `nil` without a sign-in.
    func remoteCookies(_ completion: @escaping ([WebCookie]?) -> Void)
}

/// Runs the shared server while the setting is on, carries what phones ask to the player
/// and shows the pairing code. Off during a Private Session and once the app quits.
/// Only one process per settings profile serves phones: a second one finds the profile
/// taken and says so in Settings. Used from the main thread.
final class RemoteControl {
    struct Options {
        var address = "0.0.0.0"
        var port: UInt16 = 44650
        var announces = true
        /// Trial runs and tests stay on this Mac: no other address, no announcement,
        /// nothing for the firewall to ask about.
        static let loopback = Options(address: "127.0.0.1", port: 0, announces: false)
    }

    /// What Settings shows.
    enum Status: Equatable {
        case off, privateSession
        case problem(String)
        case on(announcement: RemoteAnnouncement, addresses: [String])
    }

    /// How long a start that failed waits before the next attempt.
    static let retryInterval = 15.0
    /// YouTube renews cookies while the player uses them.
    private static let cookieInterval = 300.0

    weak var player: RemotePlayer?
    /// Something Settings shows may have changed.
    var onChange: (() -> Void)?
    var presentPairing: (PairingPrompt, @escaping () -> Void) -> RemotePairingPresenting? = { _, _ in nil }
    var addresses: () -> [String] = RemoteNetwork.addresses
    /// Reports each change of this Mac's addresses for as long as its result lives.
    var watchNetwork: (@escaping () -> Void) -> AnyObject? = { RemoteNetworkWatch(onChange: $0) }
    var clock: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }

    private(set) var settings = RemoteSettings()
    private(set) var running = false
    private var options = Options()
    private var settingsPath: String?
    private var link: RemoteLink?
    private var advertiser: RemoteAdvertiser?
    private var artwork: RemoteArtworkFile?
    private var problem: String?
    private var retryAt: TimeInterval?
    private var timer: Timer?
    private var networkWatch: AnyObject?
    /// Keeps App Nap from slowing the main queue while phones may ask. The Mac still sleeps.
    private(set) var activity: NSObjectProtocol?
    private var privateSession = false
    private var closed = false
    private var presence: (name: String, addresses: [String])?
    private var pairing: (id: String, panel: RemotePairingPresenting?)?
    /// The play a phone waits for. Another play or a stop replaces it.
    private var wantedPlay: String?
    private var failedPlay: RemoteHostState.FailedPlay?
    private var source: UInt64 = 0
    private var seenOpens: UInt64 = 0
    private var seenTrack: ObjectIdentifier?
    private var audibleLevel = 100.0
    /// Fullscreen takes a moment to animate; phones see where it is going.
    private var fullscreenIntent: (value: Bool, until: TimeInterval)?
    private var cookiesConnected = false
    private var cookiesAt: TimeInterval?
    private var cookieRequest = 0

    var name: String { settings.name ?? RemoteNetwork.computerName }

    /// `configDirectory` holds the shared settings.json; the phones are kept beside it.
    func connect(configDirectory: URL, cacheDirectory: URL, version: String, options: Options = Options()) {
        guard link == nil, !closed else { return }
        self.options = options
        let file = configDirectory.appendingPathComponent("settings.json").path
        settingsPath = file
        settings = RemoteLink.settings(at: file)
        artwork = RemoteArtworkFile(directory: cacheDirectory.appendingPathComponent("remote", isDirectory: true)) {
            [weak self] in self?.publish()
        }
        link = RemoteLink(config: RemoteLink.Config(
            directory: configDirectory.appendingPathComponent("remote", isDirectory: true).path,
            name: name, version: version, address: options.address, port: options.port))
        link?.onEvent = { [weak self] event in self?.handle(event) }
        reconcile()
    }

    // MARK: Settings

    /// Returns what went wrong, or `nil`.
    @discardableResult
    func setEnabled(_ enabled: Bool) -> String? { save(enabled: enabled) }

    /// A blank name goes back to the computer's own.
    @discardableResult
    func setName(_ name: String) -> String? { save(name: name) }

    private func save(enabled: Bool? = nil, name: String? = nil) -> String? {
        guard let settingsPath else { return "Remote control is unavailable." }
        let failure = RemoteLink.save(enabled: enabled, name: name, at: settingsPath)
        settings = RemoteLink.settings(at: settingsPath)
        retryAt = nil
        reconcile()
        return failure
    }

    /// The port phones reach, while the server runs.
    var port: UInt16? { running ? link?.status.port : nil }
    var pairingPanel: RemotePairingPresenting? { pairing?.panel }

    var phones: [PairedPhone] { link?.phones ?? [] }

    func removePhone(_ id: String) -> String? {
        defer { onChange?() }
        return link?.removePhone(id)
    }

    var status: Status {
        if !settings.enabled { return .off }
        if privateSession { return .privateSession }
        guard running, let document = link?.status, let port = document.port else {
            return .problem(problem ?? "Remote control is starting.")
        }
        return .on(announcement: advertiser?.status ?? .unavailable,
                   addresses: document.addresses.map { "\($0):\(port)" })
    }

    // MARK: Player

    /// Refuses phones from this moment, before anything of the private session shows.
    func setPrivateSession(_ enabled: Bool) {
        guard enabled != privateSession else { return }
        privateSession = enabled
        link?.setPrivate(enabled)
        reconcile()
    }

    /// The session reported a batch and the player shows it already.
    func sessionChanged(_ batch: EventBatch) {
        guard running, let player else { return }
        let replaced = batch.events.contains { event in
            guard case .snapshotChanged(let changes) = event else { return false }
            return changes.contains { if case .source = $0 { return true } else { return false } }
        }
        if replaced || player.remoteOpenCount != seenOpens {
            seenOpens = player.remoteOpenCount
            source &+= 1
        }
        publish()
    }

    /// Hand the server threads a fresh picture of the player.
    func publish() {
        guard let link, !closed, settings.enabled, !privateSession, let player else { return }
        if player.remoteTrack != seenTrack {
            seenTrack = player.remoteTrack
            source &+= 1
        }
        var state = player.remoteState()
        state.source = source
        state.failedPlay = failedPlay
        state.artwork = artwork?.path(for: state.status == .idle ? nil : player.remoteArtwork)
        // Muting is a level of zero that remembers the last level above it.
        if state.volume > 0 { audibleLevel = state.volume } else if state.muted { state.volume = audibleLevel }
        if let intent = fullscreenIntent {
            if state.fullscreen == intent.value || clock() > intent.until { fullscreenIntent = nil }
            else { state.fullscreen = intent.value }
        }
        link.publish(state)
    }

    /// The app is quitting. Nothing starts the server again.
    func shutDown() {
        closed = true
        stop()
        timer?.invalidate()
        timer = nil
        artwork?.clear()
        link?.close()
        link = nil
    }

    // MARK: Server

    /// Start, stop or announce again so that what runs is what is wanted.
    private func reconcile() {
        defer { onChange?() }
        guard let link, settings.enabled, !privateSession, !closed else {
            stop()
            problem = nil
            retryAt = nil
            timer?.invalidate()
            timer = nil
            return
        }
        startTimer()
        if running {
            refreshPresence()
            return
        }
        if let retryAt, clock() < retryAt { return }
        // The server refuses a connection on an address that is not listed, so the list
        // follows every change at once; the timer is only a second look.
        if networkWatch == nil {
            networkWatch = watchNetwork { [weak self] in
                self?.refreshPresence()
                self?.onChange?()
            }
        }
        // The first request must not be answered from an old picture.
        refreshPresence()
        publish()
        link.withHandle { player?.shareLibrary(with: $0) }
        refreshCookies()
        switch link.start() {
        case .success:
            running = true
            activity = ProcessInfo.processInfo.beginActivity(options: .userInitiatedAllowingIdleSystemSleep,
                                                             reason: "A phone can control the player")
            problem = nil
            retryAt = nil
            advertise()
        case .failure(let error):
            problem = error.description
            retryAt = clock() + Self.retryInterval
        }
    }

    private func stop() {
        closePairing()
        wantedPlay = nil
        failedPlay = nil
        fullscreenIntent = nil
        advertiser = nil
        networkWatch = nil
        if let activity { ProcessInfo.processInfo.endActivity(activity) }
        activity = nil
        presence = nil
        cookieRequest += 1
        cookiesAt = nil
        link?.setYouTubeCookies(nil)
        artwork?.clear()
        guard running else { return }
        running = false
        link?.stop()
    }

    private func advertise() {
        advertiser = nil
        guard options.announces, let document = link?.status, let port = document.port,
              let service = document.service else { return }
        advertiser = RemoteAdvertiser(name: name, service: service, port: port) { [weak self] in self?.onChange?() }
    }

    /// The addresses, an album's position and the sign-in change without a session event.
    private func startTimer() {
        guard timer == nil else { return }
        let timer = Timer(timeInterval: 1, repeats: true) { [weak self] _ in self?.tick() }
        timer.tolerance = 0.2
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }

    func tick() {
        guard running else { reconcile(); return }
        refreshPresence()
        publish()
        let connected = player?.remoteAccountConnected ?? false
        if connected != cookiesConnected || cookiesAt.map({ clock() - $0 > Self.cookieInterval }) ?? true {
            refreshCookies()
        }
        onChange?()
    }

    private func refreshPresence() {
        let next = (name: name, addresses: addresses())
        guard presence?.name != next.name || presence?.addresses != next.addresses else { return }
        let renamed = presence.map { $0.name != next.name } ?? false
        presence = next
        link?.setPresence(name: next.name, addresses: next.addresses)
        if renamed && running { advertise() }
    }

    private func refreshCookies() {
        cookieRequest += 1
        cookiesAt = clock()
        cookiesConnected = player?.remoteAccountConnected ?? false
        guard cookiesConnected, let player else { link?.setYouTubeCookies(nil); return }
        player.remoteCookies { [weak self, request = cookieRequest] cookies in
            // A sign-out or a private session can come before the answer.
            guard let self, request == cookieRequest else { return }
            link?.setYouTubeCookies(cookies)
        }
    }

    // MARK: Phones

    private func handle(_ event: RemoteEvent) {
        guard running, let player else { return }
        switch event {
        case .command(let command):
            if command == .stop { wantedPlay = nil }
            let taken = player.run(command)
            if case .fullscreen(let value) = command, taken { fullscreenIntent = (value, clock() + 3) }
            // The server waits a moment for the new state before it answers.
            publish()
        case .play(let request):
            wantedPlay = request.id
            player.play(request, wanted: { [weak self] in
                self?.running == true && self?.wantedPlay == request.id
            }, failed: { [weak self] message in
                self?.failed(request.id, message)
            })
            publish()
        case .showPairing(let prompt):
            closePairing()
            pairing = (prompt.pairingId, nil)
            let panel = presentPairing(prompt) { [weak self] in self?.cancelPairing(prompt.pairingId) }
            if pairing?.id == prompt.pairingId { pairing?.panel = panel } else { panel?.close() }
        case .hidePairing(let id):
            if pairing?.id == id { closePairing() }
            onChange?()
        }
    }

    private func failed(_ id: String, _ message: String) {
        guard running, wantedPlay == id else { return }
        wantedPlay = nil
        // The phone shows it as it is, and an address can hold a token.
        failedPlay = RemoteHostState.FailedPlay(id: id, message: message.contains("://")
            ? RemoteControl.openFailure : message)
        publish()
    }

    static let openFailure = "OK Player could not open this source."

    /// Cancel, the close button and an expired code all end the pairing.
    private func cancelPairing(_ id: String) {
        link?.cancelPairing(id)
        if pairing?.id == id { closePairing() }
    }

    private func closePairing() {
        let shown = pairing?.panel
        pairing = nil
        shown?.close()
    }
}
