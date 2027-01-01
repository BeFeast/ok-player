import XCTest
@testable import RemoteKit

@MainActor private final class Phone {
    var facts = AutoOpening.Facts(phase: .lost(.notListening("TV")), isChosenTV: true, isPrivate: false, isAllowed: true, isOpening: false, isHome: true)
    private(set) var opened = 0
    private(set) var attempts = 0
    /// What was on the screen, step by step.
    private(set) var announced = false
    private(set) var opening: AutoOpening!
    /// Called before each step with the time since the app came to the front.
    var atStep: (TimeInterval) -> Void = { _ in }
    private var time: TimeInterval = 0

    init() {
        opening = AutoOpening { [unowned self] seconds in try await self.pass(seconds) }
        opening.onAttempt = { [unowned self] in self.attempts += 1 }
    }

    private func pass(_ seconds: TimeInterval) async throws {
        await Task.yield()
        try Task.checkCancellation()
        if opening.isAnnounced { announced = true }
        time += seconds
        atStep(time)
        try Task.checkCancellation()
    }

    func open() async {
        (time, announced) = (0, false)
        opening.appCameToFront(look: { [unowned self] in self.facts.sight }, open: { [unowned self] in self.opened += 1 })
        for _ in 0..<2000 { await Task.yield() }
    }
}

final class AutoOpeningTests: XCTestCase {
    @MainActor func testAClosedTVIsAnnouncedAndOpenedOnceForEachTimeTheAppIsOpened() async {
        let phone = Phone()
        var start: TimeInterval?
        phone.atStep = { if phone.opening.isAnnounced, start == nil { start = $0 } }
        await phone.open()
        XCTAssertTrue(phone.announced)
        XCTAssertEqual(phone.opened, 1)
        XCTAssertEqual(phone.attempts, 1)
        XCTAssertFalse(phone.opening.isAnnounced)
        XCTAssertGreaterThanOrEqual(start ?? 0, AutoOpening.first, "the TV gets time to answer first")
        // Nothing more happens by itself, however long it stays away.
        for _ in 0..<2000 { await Task.yield() }
        XCTAssertEqual(phone.opened, 1)
        await phone.open()
        XCTAssertEqual(phone.opened, 2)
    }

    @MainActor func testTheReturnFromShortcutsDoesNotOpenItAgain() async {
        let phone = Phone()
        phone.opening.leavesForShortcuts()
        await phone.open()
        XCTAssertEqual(phone.opened, 0)
        XCTAssertFalse(phone.announced)
        await phone.open()
        XCTAssertEqual(phone.opened, 1, "the next time it is a person again")
        phone.opening.leavesForShortcuts()
        phone.opening.staysHere()
        await phone.open()
        XCTAssertEqual(phone.opened, 2)
    }

    @MainActor func testCancelAndAnAnswerStopIt() async {
        let phone = Phone()
        phone.atStep = { _ in if phone.opening.isAnnounced { phone.opening.cancel() } }
        await phone.open()
        XCTAssertTrue(phone.announced)
        XCTAssertEqual(phone.opened, 0)
        XCTAssertFalse(phone.opening.isAnnounced)
        XCTAssertEqual(phone.attempts, 1, "Cancel counts as one")

        phone.atStep = { _ in if phone.opening.isAnnounced { phone.facts.phase = .connected } }
        await phone.open()
        XCTAssertTrue(phone.announced)
        XCTAssertEqual(phone.opened, 0)
        XCTAssertFalse(phone.opening.isAnnounced)
        XCTAssertEqual(phone.attempts, 1, "an answer is none")
    }

    @MainActor func testItRestsForTenMinutesAfterAnAttempt() {
        let name = "AutoOpeningTests." + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        let then = Date(timeIntervalSince1970: 1_800_000_000)
        let earlier = OpeningMemory(defaults: defaults, build: "12")
        for id in ["tv", "other"] { earlier.note(.playerAnswered, for: id, at: then) }
        earlier.attempted("tv", at: then)
        let memory = OpeningMemory(defaults: defaults, build: "12")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false, at: then + 599), "also after the app was started anew")
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: false, at: then + 600))
        XCTAssertTrue(memory.opensItself("other", hasHomeOpener: false, at: then))
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: false, at: then - 3600), "the clock was set back")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: true, at: then + 599), "for every way")
        memory.startAnew("tv")
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: false, at: then), "a new way was set up")
    }

    @MainActor func testASuccessOfShortcutsWithoutAnAnswerOfThePlayerProvesNothing() {
        let name = "AutoOpeningTests." + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        let memory = OpeningMemory(defaults: defaults, build: "12"), then = Date(timeIntervalSince1970: 1_800_000_000)
        memory.note(.playerAnswered, for: "tv", at: then)
        memory.attempted("tv", at: then)
        memory.note(.playerSilent, for: "tv", at: then)
        XCTAssertFalse(memory.isBroken("tv", at: then))
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false, at: then + 60))
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: false, at: then + 600))
        memory.note(.shortcutFailed, for: "tv", at: then)
        memory.note(.playerSilent, for: "tv", at: then)
        XCTAssertTrue(memory.isBroken("tv", at: then), "it does not mend a broken one either")
        memory.note(.playerAnswered, for: "tv", at: then)
        XCTAssertFalse(memory.isBroken("tv", at: then))
    }

    @MainActor func testATVThatIsLostLaterIsNotOpened() async {
        let phone = Phone()
        phone.facts.phase = .connected
        await phone.open()
        phone.facts.phase = .lost(.unreachable("TV"))
        for _ in 0..<2000 { await Task.yield() }
        XCTAssertEqual(phone.opened, 0)

        phone.facts.phase = .connecting
        phone.atStep = { if $0 > AutoOpening.patience + 1 { phone.facts.phase = .lost(.unreachable("TV")) } }
        await phone.open()
        XCTAssertEqual(phone.opened, 0)
    }

    @MainActor func testItWaitsForTheFirstAttemptAndForTheWiFi() async {
        let phone = Phone()
        phone.facts.phase = .connecting
        phone.facts.isHome = false
        phone.atStep = { if $0 > 5 { phone.facts.phase = .lost(.unreachable("TV")) }; if $0 > 8 { phone.facts.isHome = true } }
        await phone.open()
        XCTAssertEqual(phone.opened, 1)
    }

    @MainActor func testNothingOpensWhereItMustNot() async {
        typealias Change = (inout AutoOpening.Facts) -> Void
        let changes: [(String, Change)] = [
            ("away from home", { $0.isHome = false }), ("a private session", { $0.isPrivate = true }),
            ("this iPhone or another player", { $0.isChosenTV = false }), ("turned off or a broken shortcut", { $0.isAllowed = false }),
            ("the button was faster", { $0.isOpening = true }), ("pairing", { $0.phase = .needsPairing }),
            ("another certificate", { $0.phase = .lost(.anotherDevice("TV")) }), ("no permission", { $0.phase = .lost(.localNetworkDenied) }),
        ]
        for (name, change) in changes {
            let phone = Phone()
            change(&phone.facts)
            await phone.open()
            XCTAssertEqual(phone.opened, 0, name)
            XCTAssertFalse(phone.announced, name)
        }
    }

    @MainActor func testABrokenShortcutKeepsQuietUntilTheButtonHasWorked() {
        let name = "AutoOpeningTests." + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        let memory = OpeningMemory(defaults: defaults, build: "12")
        for id in ["tv", "other"] { memory.note(.playerAnswered, for: id) }
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: false))
        memory.shortcut(worked: false, for: "tv")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false))
        XCTAssertTrue(memory.opensItself("other", hasHomeOpener: false))
        XCTAssertFalse(OpeningMemory(defaults: defaults, build: "12").opensItself("tv", hasHomeOpener: false), "it is known after a restart")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false, at: Date() + 86_000))
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: false, at: Date() + 86_500), "nobody has to press anything the next day")
        XCTAssertTrue(OpeningMemory(defaults: defaults, build: "13").opensItself("tv", hasHomeOpener: false), "another build tries again")
        memory.shortcut(worked: false, for: "tv")
        memory.shortcut(worked: true, for: "tv")
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: false))
        memory.want(false, for: "tv")
        memory.shortcut(worked: true, for: "tv")
        XCTAssertFalse(OpeningMemory(defaults: defaults, build: "12").opensItself("tv", hasHomeOpener: false))
    }

    func testHomeIsTheNetworkInWhichThePlayerWas() {
        let tv = [PlayerAddress(host: "192.168.7.20", port: 1, kind: "lan"), PlayerAddress(host: "100.64.0.9", port: 1, kind: "overlay")]
        XCTAssertTrue(HomeNetwork.holds(tv, own: "192.168.7.31", mask: "255.255.255.0"))
        XCTAssertTrue(HomeNetwork.holds(tv, own: "192.168.6.31", mask: "255.255.252.0"))
        XCTAssertFalse(HomeNetwork.holds(tv, own: "192.168.8.31", mask: "255.255.255.0"), "another Wi-Fi")
        XCTAssertFalse(HomeNetwork.holds(tv, own: nil, mask: nil), "no Wi-Fi")
        XCTAssertFalse(HomeNetwork.holds(tv, own: "100.64.0.8", mask: "255.192.0.0"), "the overlay network reaches everywhere")
        XCTAssertFalse(HomeNetwork.holds(tv, own: "192.168.7.31", mask: "0.0.0.0"))
        XCTAssertFalse(HomeNetwork.holds([], own: "192.168.7.31", mask: "255.255.255.0"))
    }
}
