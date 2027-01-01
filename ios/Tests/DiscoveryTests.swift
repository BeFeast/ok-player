import XCTest
@testable import RemoteKit

/// A search that says what the test tells it to.
@MainActor private final class ScriptedBrowser: PlayerBrowser {
    private var report: ((BrowseEvent) -> Void)?
    private(set) var isCancelled = false
    private let first: [BrowseEvent]
    init(_ first: [BrowseEvent]) { self.first = first }
    func start(_ report: @escaping @MainActor (BrowseEvent) -> Void) {
        self.report = report
        first.forEach(report)
    }
    func cancel() { isCancelled = true }
    func say(_ event: BrowseEvent) { report?(event) }
}

/// Searches one after the other. The last script goes for all that follow.
@MainActor private final class FakeNetwork {
    private(set) var searches: [ScriptedBrowser] = []
    var scripts: [[BrowseEvent]]
    /// What the screen was told, and when it changed.
    private(set) var seen: [[String]] = []
    private(set) var discovery: PlayerDiscovery!

    init(_ scripts: [[BrowseEvent]]) {
        self.scripts = scripts
        // A second of the app is ten milliseconds here.
        discovery = PlayerDiscovery(sleep: { try await Task.sleep(for: .milliseconds(Int($0 * 10))) }) { [unowned self] in
            let browser = ScriptedBrowser(self.scripts.count > 1 ? self.scripts.removeFirst() : self.scripts[0])
            self.searches.append(browser)
            return browser
        }
        discovery.onChange = { [unowned self] in self.seen.append(self.discovery.players.map(\.name)) }
    }

    func wait(for what: String, line: UInt = #line, _ isSo: () -> Bool) async {
        for _ in 0..<500 where !isSo() { try? await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(isSo(), what, line: line)
    }
}

final class DiscoveryTests: XCTestCase {
    private static let tv = DiscoveredPlayer(id: "tv", name: "Living Room", platform: "tvos", endpoint: .address(host: "192.0.2.20", port: 1))

    @MainActor func testAPlayerThatOpensAfterAnEmptySearchIsThere() async {
        let network = FakeNetwork([[.ready]])
        network.discovery.start()
        XCTAssertEqual(network.discovery.status, .searching)
        network.searches[0].say(.found([]))
        network.searches[0].say(.found([Self.tv]))
        XCTAssertEqual(network.discovery.players, [Self.tv])
    }

    @MainActor func testASearchThatStaysSilentGivesWayToANewOneWithoutAFlicker() async {
        let network = FakeNetwork([[.ready], [.ready], [.ready, .found([Self.tv])]])
        network.discovery.start()
        await network.wait(for: "a new search finds the player") { network.discovery.players == [Self.tv] }
        XCTAssertEqual(network.discovery.status, .searching)
        XCTAssertTrue(network.searches.dropLast().allSatisfy(\.isCancelled))
        XCTAssertFalse(network.searches.last!.isCancelled)
        XCTAssertEqual(network.seen.filter { !$0.isEmpty }, [["Living Room"]])
        // With a player in sight the search stays as it is.
        let count = network.searches.count
        try? await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(network.searches.count, count)
    }

    @MainActor func testAPermissionThatIsGivenLaterNeedsNoRestartOfTheApp() async {
        let network = FakeNetwork([[.denied], [.denied], [.ready, .found([Self.tv])]])
        network.discovery.start()
        XCTAssertEqual(network.discovery.status, .denied, "the viewer can be told")
        await network.wait(for: "the player is there after the permission") { network.discovery.players == [Self.tv] }
        XCTAssertEqual(network.discovery.status, .searching)
    }

    @MainActor func testASearchThatFailsSaysSoAndIsTriedAgain() async {
        let network = FakeNetwork([[.ready, .found([Self.tv])], [.failed], [.ready, .found([Self.tv])]])
        network.discovery.start()
        network.searches[0].say(.failed)
        XCTAssertEqual(network.discovery.status, .failed)
        XCTAssertEqual(network.discovery.players, [])
        await network.wait(for: "the second new search works") { network.searches.count == 3 && network.discovery.players == [Self.tv] }
        XCTAssertEqual(network.discovery.status, .searching)
    }

    @MainActor func testASearchThatComesBackByItselfIsKept() async {
        let network = FakeNetwork([[.ready]])
        network.discovery.start()
        network.searches[0].say(.failed)
        network.searches[0].say(.ready)
        network.searches[0].say(.found([Self.tv]))
        try? await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(network.searches.count, 1)
        XCTAssertEqual(network.discovery.players, [Self.tv])
    }

    @MainActor func testAPlayerThatWasClosedWhileTheAppWasAwayLeavesTheList() async {
        let network = FakeNetwork([[.ready, .found([Self.tv])], [.ready]])
        network.discovery.start()
        network.discovery.stop()
        XCTAssertTrue(network.searches[0].isCancelled)
        network.searches[0].say(.found([]))
        network.discovery.start()
        XCTAssertEqual(network.discovery.players, [Self.tv], "no flicker for one that is still there")
        await network.wait(for: "the closed player is gone") { network.discovery.players.isEmpty }
    }

    @MainActor func testAStoppedSearchStaysStopped() async {
        for event in [BrowseEvent.failed, .ready] {
            let network = FakeNetwork([[event]])
            network.discovery.start()
            network.discovery.stop()
            try? await Task.sleep(for: .milliseconds(200))
            XCTAssertEqual(network.searches.count, 1)
            XCTAssertEqual(network.discovery.status, .stopped)
        }
    }

    @MainActor func testTheWordsNameTheAppleTVAndWhatToDoThere() {
        XCTAssertTrue(RemoteProblem.noPlayers.detail.hasPrefix("Open OK Player on your Apple TV or computer."))
        XCTAssertTrue(RemoteProblem.noPlayers.detail.contains("Phone Remote"))
        XCTAssertEqual(RemoteProblem(ConnectionFailure.refused, player: "Living Room").title, "Open OK Player on Living Room")
        XCTAssertTrue(RemoteProblem(ConnectionFailure.timedOut, player: "Living Room").detail.hasPrefix("Open OK Player on Living Room"))
    }
}
