import AppKit
import dnssd
import XCTest
@testable import OKPlayerShell

/// A player that records what a phone asked for.
private final class FakeRemotePlayer: RemotePlayer {
    var remoteOpenCount: UInt64 = 0
    var remoteTrack: ObjectIdentifier?
    var remoteArtwork: RemoteArtworkImage?
    var state = RemoteHostState()
    var commands: [PhoneCommand] = []
    var plays: [PhonePlay] = []
    var failPlay: ((String) -> Void)?
    var stillWanted: (() -> Bool)?
    var remoteAccountConnected = false
    var cookieRequests = 0

    func remoteState() -> RemoteHostState { state }

    func run(_ command: PhoneCommand) -> Bool {
        commands.append(command)
        switch command {
        case .volume(let level): state.volume = level
        case .mute(let muted): state.muted = muted; state.volume = muted ? 0 : 60
        case .pause: state.status = .paused
        default: break
        }
        return true
    }

    func play(_ request: PhonePlay, wanted: @escaping () -> Bool, failed: @escaping (String) -> Void) {
        plays.append(request)
        stillWanted = wanted
        failPlay = failed
    }

    func shareLibrary(with server: OpaquePointer) {}
    func remoteCookies(_ completion: @escaping (String?) -> Void) { cookieRequests += 1; completion(nil) }
}

private final class FakePairing: RemotePairingPresenting {
    let prompt: PairingPrompt
    let cancel: () -> Void
    var closed = false
    init(_ prompt: PairingPrompt, _ cancel: @escaping () -> Void) { self.prompt = prompt; self.cancel = cancel }
    func close() { closed = true }
}

/// The shared server on loopback behind the Mac controller: nothing here reaches the
/// network, announces itself or puts a window on screen.
@MainActor
final class RemoteControlTests: XCTestCase {
    private var root: URL!
    private var player: FakeRemotePlayer!
    private var remote: RemoteControl!
    private var codes: [FakePairing] = []

    override func setUp() async throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-remote-\(UUID().uuidString)")
        player = FakeRemotePlayer()
        remote = makeRemote()
    }

    override func tearDown() async throws {
        remote.shutDown()
        try? FileManager.default.removeItem(at: root)
    }

    private func makeRemote() -> RemoteControl {
        let made = RemoteControl()
        made.player = player
        made.addresses = { ["192.168.7.9", "203.0.113.5"] }
        made.presentPairing = { [weak self] prompt, cancel in
            let shown = FakePairing(prompt, cancel)
            self?.codes.append(shown)
            return shown
        }
        made.connect(configDirectory: root.appendingPathComponent("config"),
                     cacheDirectory: root.appendingPathComponent("cache"), version: "1.2.3", options: .loopback)
        return made
    }

    private func wait(_ what: String, _ done: () -> Bool) async throws {
        let end = Date().addingTimeInterval(10)
        while !done() {
            guard Date() < end else { XCTFail(what); throw CancellationError() }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
    }

    private func phone() throws -> LoopbackPhone { LoopbackPhone(port: try XCTUnwrap(remote.port)) }

    private func pair() async throws -> LoopbackPhone {
        let phone = try phone()
        let asked = await phone.startPairing(name: "Phone")
        XCTAssertEqual(asked?.status, 202)
        try await wait("the code shows") { codes.last?.closed == false }
        let shown = try XCTUnwrap(codes.last)
        XCTAssertEqual(shown.prompt.clientName, "Phone")
        XCTAssertTrue(shown.prompt.code.allSatisfy(\.isLetter), "a phone of version 1 cannot type it")
        let reply = await phone.enter(shown.prompt.code)
        XCTAssertEqual(reply?.status, 200)
        try await wait("the code goes away") { shown.closed }
        return phone
    }

    func testAPhoneThatBreaksTheRulesGetsNothing() async throws {
        player.state = RemoteHostState(status: .playing, title: "Film")
        remote.setEnabled(true)
        let phone = try await pair()
        for fault in [LoopbackPhone.Fault.foreignCertificate, .bareKey, .inTheClear] {
            let refused = await phone.get("/v1/state", breaking: fault)
            XCTAssertEqual(refused?.status, 401, "\(fault)")
            XCTAssertNil(refused?.json["item"], "\(fault)")
        }
        let right = await phone.get("/v1/state")
        XCTAssertEqual(right?.status, 200, "the same phone, without the fault")
        // The other way round: a player with another certificate gets no request.
        phone.expectAnotherCertificate()
        let left = await phone.get("/v1/state")
        XCTAssertNil(left)
    }

    func testAWrongCodeAndANewPairingByVersionOneAreRefused() async throws {
        remote.setEnabled(true)
        let phone = try phone()
        _ = await phone.startPairing(name: "Phone")
        try await wait("the code shows") { codes.count == 1 }
        let code = codes[0].prompt.code
        let wrong = await phone.enter(code == "BBBBBB" ? "CCCCCC" : "BBBBBB")
        XCTAssertNil(wrong, "the player cannot prove that it knows this code")
        XCTAssertTrue(remote.phones.isEmpty)
        let right = await phone.enter(code)
        XCTAssertEqual(right?.status, 200)
        let old = await phone.post("/v1/pair", ["client_id": phone.client, "client_name": "Phone", "method": "code"])
        XCTAssertEqual(old?.status, 403)
    }

    func testAPhonePairsReadsTheStateAndItsCommandsReachThePlayer() async throws {
        XCTAssertEqual(remote.status, .off, "off until chosen")
        XCTAssertNil(remote.port)
        XCTAssertFalse(FileManager.default.fileExists(atPath: root.appendingPathComponent("config/remote").path))
        player.state = RemoteHostState(status: .playing, title: "Film", media: "/films/a.mkv", position: 12, duration: 90,
                                       volume: 70, canSeek: true)
        XCTAssertNil(remote.setName("Desk"))
        XCTAssertNil(remote.setEnabled(true))
        XCTAssertEqual(remote.status, .on(announcement: .unavailable, addresses: ["192.168.7.9:\(try XCTUnwrap(remote.port))"]))

        let phone = try await pair()
        let info = await phone.get("/v1/info")
        XCTAssertEqual(info?["name"], "Desk")
        XCTAssertEqual(info?["platform"], "macos")
        XCTAssertEqual(remote.phones.map(\.name), ["Phone"])
        let state = await phone.get("/v1/state")
        XCTAssertEqual(state?["status"], "playing")
        XCTAssertEqual((state?.json["item"] as? [String: Any])?["title"] as? String, "Film")

        let paused = await phone.post("/v1/command", ["id": "a", "action": "pause"])
        XCTAssertEqual(paused?["status"], "paused", "the reply already shows the change")
        _ = await phone.post("/v1/command", ["id": "b", "action": "mute", "value": true])
        let muted = await phone.get("/v1/state")
        XCTAssertEqual(muted?.json["muted"] as? Bool, true)
        XCTAssertEqual(muted?.json["volume"] as? Int, 70, "the level that comes back")
        XCTAssertEqual(player.commands, [.pause, .mute(true)])

        let id = try XCTUnwrap(remote.phones.first?.id)
        XCTAssertNil(remote.removePhone(id))
        let refused = await phone.get("/v1/state")
        XCTAssertEqual(refused?.status, 401)
    }

    func testAPlayIsReplacedByStopAndAFailureReachesThePhoneWithoutAnAddress() async throws {
        remote.setEnabled(true)
        let phone = try await pair()
        let started = await phone.post("/v1/play", ["id": "a", "item": "youtube.video.dQw4w9WgXcQ", "start": "beginning"])
        XCTAssertEqual(started?.status, 202)
        XCTAssertEqual(started?["status"], "opening")
        try await wait("the play arrives") { player.plays.count == 1 }
        let play = player.plays[0]
        XCTAssertEqual(play.media, PhonePlay.Media(source: .youtube, item: nil, position: nil,
                                                   url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ"))
        XCTAssertFalse(play.resume)
        XCTAssertEqual(player.stillWanted?(), true)
        player.failPlay?("Could not open https://example.com/?token=1")
        let failed = await phone.get("/v1/state")
        XCTAssertEqual(failed?["status"], "error")
        XCTAssertEqual(failed?["message"], "OK Player could not open this source.")

        _ = await phone.post("/v1/play", ["id": "b", "item": "youtube.video.dQw4w9WgXcQ", "start": "resume"])
        try await wait("the second play arrives") { player.plays.count == 2 }
        _ = await phone.post("/v1/command", ["id": "c", "action": "stop"])
        XCTAssertEqual(player.stillWanted?(), false)
    }

    func testOpeningTheSameSourceAgainEndsTheOpeningState() async throws {
        remote.setEnabled(true)
        let phone = try await pair()
        player.state = RemoteHostState(status: .playing, title: "Clip", media: "https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        remote.publish()
        _ = await phone.post("/v1/play", ["id": "a", "item": "youtube.video.dQw4w9WgXcQ", "start": "resume"])
        let waiting = await phone.get("/v1/state")
        XCTAssertEqual(waiting?["status"], "opening")
        player.remoteOpenCount += 1
        remote.sessionChanged(EventBatch(schemaVersion: 1, events: [.snapshotChanged(changes: [.timePos(value: 1)])]))
        let playing = await phone.get("/v1/state")
        XCTAssertEqual(playing?["status"], "playing")
    }

    func testAPrivateSessionAndQuittingStopTheServerAndTheSettingSurvives() async throws {
        remote.setEnabled(true)
        let phone = try await pair()
        remote.setPrivateSession(true)
        XCTAssertEqual(remote.status, .privateSession)
        let silent = await phone.get("/v1/info")
        XCTAssertNil(silent)
        remote.setPrivateSession(false)
        phone.port = try XCTUnwrap(remote.port)
        let back = await phone.get("/v1/state")
        XCTAssertEqual(back?.status, 200, "the phone stays paired")

        remote.shutDown()
        XCTAssertNil(remote.setEnabled(true))
        XCTAssertFalse(remote.running, "nothing starts it again while the app quits")
        let gone = await phone.get("/v1/info")
        XCTAssertNil(gone)
        remote = makeRemote()
        XCTAssertTrue(remote.running, "on again at the next launch")
        XCTAssertEqual(remote.phones.count, 1)
    }

    func testAnAppThatLeavesTheScreenStopsTheServerAndKeepsTheSetting() throws {
        remote.setEnabled(true)
        remote.setAsleep(true)
        XCTAssertFalse(remote.running)
        remote.tick()
        XCTAssertFalse(remote.running)
        XCTAssertTrue(remote.settings.enabled)
        remote.setAsleep(false)
        XCTAssertTrue(remote.running)
    }

    func testADeviceThatHidesItsNameGetsTheOneOnTheNetwork() {
        XCTAssertEqual(RemoteNetwork.deviceName("Den", host: "Other.local"), "Den")
        XCTAssertEqual(RemoteNetwork.deviceName("Apple TV", host: "Upper-Den.local"), "Upper Den")
        XCTAssertEqual(RemoteNetwork.deviceName("Apple TV", host: "localhost"), "Apple TV")
    }

    func testCancelOnThePlayerEndsThePairingAndStoppingClosesTheCode() async throws {
        remote.setEnabled(true)
        let phone = try phone()
        _ = await phone.startPairing(name: "Phone")
        try await wait("the code shows") { codes.count == 1 }
        codes[0].cancel()
        XCTAssertTrue(codes[0].closed)
        let late = await phone.enter("BBBBBB")
        XCTAssertEqual(late?.status, 410)

        _ = await (try self.phone()).startPairing(name: "Phone")
        try await wait("the next code shows") { codes.count == 2 }
        remote.setEnabled(false)
        XCTAssertTrue(codes[1].closed)
    }

    func testASecondPlayerWithTheSameSettingsSaysWhyAndTakesOverLater() async throws {
        remote.setEnabled(true)
        var now = 0.0
        let second = makeRemote()
        defer { second.shutDown() }
        XCTAssertEqual(second.status, .problem("Another OK Player with the same settings is running."))
        remote.shutDown()
        second.clock = { now += RemoteControl.retryInterval * 1000; return now }
        try await wait("the second player takes over") { second.tick(); return second.running }
    }

    /// The server hangs up on a connection whose own address is not listed, so a list from
    /// before a Wi-Fi change or a sleep would lock every phone out.
    func testAChangedAddressIsOfferedAtOnceAndNotOnlyAtTheNextLook() throws {
        var current = ["192.168.7.9"]
        var changed: (() -> Void)?
        var watches = 0
        remote.addresses = { current }
        remote.watchNetwork = { report in
            watches += 1
            changed = report
            return NSObject()
        }
        XCTAssertNil(remote.activity)
        remote.setEnabled(true)
        XCTAssertNotNil(remote.activity, "a covered window must not nap while phones may ask")
        let port = try XCTUnwrap(remote.port)
        func offered() -> [String] {
            guard case .on(_, let addresses) = remote.status else { return [] }
            return addresses
        }
        XCTAssertEqual(offered(), ["192.168.7.9:\(port)"])
        current = []
        changed?()
        XCTAssertEqual(offered(), [], "asleep or between two networks")
        current = ["10.0.0.4", "100.64.0.7"]
        changed?()
        XCTAssertEqual(offered(), ["10.0.0.4:\(port)", "100.64.0.7:\(port)"])

        remote.setEnabled(false)
        XCTAssertNil(remote.activity)
        remote.setEnabled(true)
        XCTAssertEqual(watches, 2, "one watch for each run")
    }

    func testTheSystemAcceptsTheAddressWatch() {
        XCTAssertNotNil(RemoteNetworkWatch {})
    }

    func testCookiesAreReadOnlyForAConnectedAccount() {
        remote.setEnabled(true)
        remote.tick()
        XCTAssertEqual(player.cookieRequests, 0)
        player.remoteAccountConnected = true
        remote.tick()
        remote.tick()
        XCTAssertEqual(player.cookieRequests, 1)
        remote.setPrivateSession(true)
        remote.tick()
        XCTAssertEqual(player.cookieRequests, 1)
    }

    func testAReplacedAccountIsAskedForAtOnce() async throws {
        remote.clock = { 0 }
        XCTAssertNil(remote.setEnabled(true))
        player.remoteAccountConnected = true
        remote.tick()
        XCTAssertEqual(player.cookieRequests, 1)
        // Somebody signs in again in place of a sign-in that ran out: it was connected all the time.
        remote.accountReplaced()
        XCTAssertEqual(player.cookieRequests, 2)
        // A sign-out and a new sign-in between two looks.
        player.remoteAccountConnected = false
        remote.accountReplaced()
        XCTAssertEqual(player.cookieRequests, 2, "nothing is read without an account")
        player.remoteAccountConnected = true
        remote.tick()
        XCTAssertEqual(player.cookieRequests, 3)

        remote.setPrivateSession(true)
        remote.accountReplaced()
        XCTAssertEqual(player.cookieRequests, 3, "no cookies are read while the remote is off")
    }

    func testTheSettingsCardTurnsItOnNamesItAndTakesAPhoneAway() async throws {
        let pane = RemoteSettingsPane(remote: remote)
        XCTAssertEqual(pane.enabledSwitch.state, .off)
        XCTAssertTrue(pane.statusLabel.stringValue.contains("only in a network you trust"))
        pane.enabledSwitch.state = .on
        _ = NSApplication.shared.sendAction(try XCTUnwrap(pane.enabledSwitch.action), to: pane.enabledSwitch.target,
                                            from: pane.enabledSwitch)
        XCTAssertTrue(remote.running)
        XCTAssertTrue(pane.statusLabel.stringValue.contains("Address: 192.168.7.9:"))
        XCTAssertTrue(pane.statusLabel.stringValue.contains("enter the address on the phone"))
        pane.nameField.stringValue = "  Study "
        pane.controlTextDidEndEditing(Notification(name: NSControl.textDidEndEditingNotification))
        XCTAssertEqual(remote.name, "Study")
        XCTAssertEqual(pane.nameField.stringValue, "Study")

        let phone = try await pair()
        try await wait("the phone is listed") { pane.removeButtons.count == 1 }
        pane.removeButtons.values.first?.performClick(nil)
        XCTAssertTrue(pane.removeButtons.isEmpty)
        XCTAssertEqual(pane.feedbackLabel.stringValue, "Removed Phone")
        let refused = await phone.get("/v1/state")
        XCTAssertEqual(refused?.status, 401)
    }

    func testTheStatusSaysWhenPhonesCannotFindThePlayer() {
        let text = { RemoteSettingsPane.text(.on(announcement: $0, addresses: ["192.168.7.9:44650"])) }
        XCTAssertEqual(text(.published("Desk")),
                       "On. Phones on this network find it as “Desk”. Address: 192.168.7.9:44650.")
        for silent in [text(.denied), text(.unavailable)] {
            XCTAssertTrue(silent.contains("phones cannot find this player by themselves"), silent)
            XCTAssertTrue(silent.contains("192.168.7.9:44650"))
        }
        XCTAssertTrue(text(.denied).contains("Local Network"))
    }

    func testThePairingPanelShowsNameAndCodeAndEndsOnCancelOrExpiry() {
        let prompt = PairingPrompt(pairingId: "p", clientName: "<b>Phone</b>", code: "KTWZBX", expiresIn: 2)
        var cancelled = 0
        let panel = RemotePairingPanel(prompt) { cancelled += 1 }
        XCTAssertTrue(panel.introLabel.stringValue.contains("“<b>Phone</b>” wants to control OK Player"))
        XCTAssertEqual(panel.codeLabel.stringValue, "KTW ZBX")
        XCTAssertTrue(panel.window.styleMask.contains(.nonactivatingPanel))
        panel.countDown()
        XCTAssertEqual(panel.expiryLabel.stringValue, "The code expires in 1 s.")
        XCTAssertEqual(cancelled, 0)
        panel.countDown()
        XCTAssertEqual(cancelled, 1)
        panel.cancelButton.performClick(nil)
        XCTAssertEqual(cancelled, 1, "it ends once")

        let paired = RemotePairingPanel(prompt) { cancelled += 1 }
        paired.close()
        paired.countDown()
        XCTAssertEqual(cancelled, 1, "success is not a cancel")
        XCTAssertFalse(paired.window.isVisible)
    }

    func testOnlyAddressesAPhoneMayUseAreOffered() {
        let offered = RemoteNetwork.offered
        XCTAssertTrue(offered("en0", false, "192.168.1.4"))
        XCTAssertTrue(offered("bridge0", false, "192.168.1.4"))
        XCTAssertTrue(offered("utun4", true, "100.64.0.7"))
        XCTAssertFalse(offered("utun5", true, "10.20.30.40"), "a company VPN has no phone behind it")
        XCTAssertFalse(offered("bridge100", false, "192.168.64.1"))
        XCTAssertFalse(offered("vmenet0", false, "192.168.64.2"))
        XCTAssertFalse(RemoteNetwork.addresses().contains("127.0.0.1"))
    }

    func testAServiceNameFitsOneLabelAndTheRecordIsLengthPrefixed() {
        XCTAssertEqual(RemoteAdvertiser.label("Desk"), "Desk")
        let long = RemoteAdvertiser.label(String(repeating: "ж", count: 60))
        XCTAssertEqual(long.utf8.count, 62)
        XCTAssertEqual(RemoteAdvertiser.record(["v=1", "id=x"]), [3] + Array("v=1".utf8) + [4] + Array("id=x".utf8))
    }

    /// The system's responder takes the port of a listener it does not own. Local only:
    /// nothing goes out to the network.
    func testTheSystemResponderPublishesTheServersPort() async throws {
        var advertiser: RemoteAdvertiser?
        let service = RemoteStatusDocument.Service(type: "_okplayer._tcp", txt: ["v=1", "id=test", "platform=macos"])
        let name = "OKP Test \(UUID().uuidString.prefix(8))"
        advertiser = RemoteAdvertiser(name: name, service: service, port: 44650,
                                      interface: kDNSServiceInterfaceIndexLocalOnly) {}
        try await wait("Bonjour publishes the service") { advertiser?.status != .starting }
        if advertiser?.status == .denied { throw XCTSkip("Local network access is not granted to the test runner") }
        XCTAssertEqual(advertiser?.status, .published(name))
        advertiser?.stop()
    }
}
