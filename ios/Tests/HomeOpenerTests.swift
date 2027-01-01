import XCTest
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
@testable import RemoteKit

private final class Items: SecretItems {
    var values: [String: Data] = [:]
    var isLocked = false
    func read(_ kind: SecretKind, _ player: String) -> Data? { values[player + kind.rawValue] }
    func write(_ data: Data, _ kind: SecretKind, _ player: String) throws { if !isLocked { values[player + kind.rawValue] = data } }
    func delete(_ kind: SecretKind, _ player: String) { values[player + kind.rawValue] = nil }
}

/// Answers in place of a server and keeps what was asked.
private final class Service: URLProtocol {
    nonisolated(unsafe) static var status = 204
    nonisolated(unsafe) static var asked: [URLRequest] = []
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Self.asked.append(request)
        guard Self.status > 0 else { client?.urlProtocol(self, didFailWithError: URLError(.cannotConnectToHost)); return }
        let response = HTTPURLResponse(url: request.url!, statusCode: Self.status, httpVersion: "HTTP/1.1", headerFields: [:])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

final class HomeOpenerTests: XCTestCase {
    /// Made up, with every kind of sign that is allowed.
    private let token = "aaaaAAAAaaaaAAAA0-._~+/="
    private let tv = RememberedPlayer(id: "tv-1", name: "Living Room", platform: "tvos")
    private let mac = RememberedPlayer(id: "mac-1", name: "Desk", platform: "macos")

    private func read(_ text: String) -> Result<OpenerOffer, OpenerOffer.Refusal> { OpenerOffer.read(URL(string: text)!, players: [mac, tv]) }
    private func link(player: String = "tv-1", url: String = "https%3A%2F%2Fopen.example%3A8443%2Ftv%3Froom%3D1%26x%3D2", token: String? = nil, more: String = "") -> String {
        "okplayerremote://opener?player=\(player)&url=\(url)&token=\(token ?? self.token)\(more)"
    }

    // MARK: The link

    func testALinkNamesThePairedTVTheAddressAndTheToken() throws {
        let offer = try read(link()).get()
        XCTAssertEqual(offer.player, tv)
        XCTAssertEqual(offer.opener.url.absoluteString, "https://open.example:8443/tv?room=1&x=2")
        XCTAssertEqual(offer.opener.place, "open.example:8443")
        XCTAssertEqual(offer.opener.token, token)
        XCTAssertTrue(OpenerOffer.isOne(URL(string: link())!))
        XCTAssertFalse(OpenerOffer.isOne(URL(string: "okplayerremote://wake/x/success")!))
        XCTAssertNil({ var shortcut = TVShortcut(); return shortcut.receive(URL(string: link())!) }(), "it is no answer of Shortcuts")
    }

    func testEveryOtherLinkIsRefused() {
        for player in ["tv-2", "mac-1", ""] { XCTAssertEqual(read(link(player: player)), .failure(.unknownPlayer), player) }
        let wrong = [
            link(url: "http%3A%2F%2Fopen.example%2F"), link(url: "https%3A%2F%2F"), link(url: ""), link(url: "open.example"),
            link(url: "https%3A%2F%2Fuser%3Apass%40open.example%2F"), link(url: "https%3A%2F%2Fopen.example%2F%23part"),
            link(url: "https%3A%2F%2Fopen.example%2F" + String(repeating: "a", count: 2048)),
            link(token: ""), link(token: "short"), link(token: "aaaaAAAAaaaaAAAA%0D%0AX"), link(token: "aaaaAAAAaaaaAAAA%20x"),
            link(token: String(repeating: "a", count: 513)),
            link(more: "&extra=1"), link(more: "&token=" + token), link(more: "#part"),
            "okplayerremote://opener?player=tv-1&url=https%3A%2F%2Fopen.example", "okplayerremote://opener",
            link().replacingOccurrences(of: "opener?", with: "opener/path?"), link().replacingOccurrences(of: "opener?", with: "wake?"),
            link().replacingOccurrences(of: "okplayerremote:", with: "other:"), link().replacingOccurrences(of: "//opener", with: "//me@opener"),
        ]
        for text in wrong { XCTAssertEqual(read(text), .failure(.malformed), text) }
    }

    func testNoTextShowsTheToken() throws {
        let offer = try read(link()).get()
        var dumped = ""
        dump(offer, to: &dumped)
        for text in ["\(offer)", String(reflecting: offer), dumped, OpenerOffer.Refusal.malformed.message] { XCTAssertFalse(text.contains("aaAA"), text) }
    }

    // MARK: The store

    @MainActor func testItIsKeptForItsTVUntilItIsRemovedOrTheTVIsForgotten() throws {
        let items = Items(), offer = try read(link()).get()
        let openers = HomeOpeners(items)
        XCTAssertNil(openers.opener(for: "tv-1"))
        XCTAssertTrue(openers.save(offer))
        XCTAssertEqual(HomeOpeners(items).opener(for: "tv-1"), offer.opener, "after a restart too")
        XCTAssertNil(openers.opener(for: "tv-2"))
        openers.remove("tv-1")
        XCTAssertNil(openers.opener(for: "tv-1"))
        XCTAssertTrue(items.values.isEmpty)
        XCTAssertTrue(openers.save(offer))
        // What forgetting a player deletes.
        SecretKind.allCases.forEach { items.delete($0, "tv-1") }
        XCTAssertNil(openers.opener(for: "tv-1"))
        items.isLocked = true
        XCTAssertFalse(openers.save(offer), "a store that kept nothing is no success")
        items.isLocked = false
        items.values["tv-1.opener"] = Data(#"{"url":"http://open.example","token":"aaaaAAAAaaaaAAAA"}"#.utf8)
        XCTAssertNil(openers.opener(for: "tv-1"), "what was stored has to keep the rules as well")
    }

    // MARK: The request

    func testItPostsTheTokenAndNothingElseAndTakesOnly2xx() async throws {
        let opener = try read(link()).get().opener
        for (status, isTaken) in [(200, true), (202, true), (204, true), (199, false), (302, false), (401, false), (500, false), (0, false)] {
            (Service.status, Service.asked) = (status, [])
            let configuration = URLSessionConfiguration.ephemeral
            configuration.protocolClasses = [Service.self]
            let answer = await opener.open(configuration)
            XCTAssertEqual(answer, isTaken, "\(status)")
            XCTAssertEqual(Service.asked.count, 1)
            let request = try XCTUnwrap(Service.asked.first)
            XCTAssertEqual(request.httpMethod, "POST")
            XCTAssertEqual(request.url, opener.url)
            XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer " + token)
            XCTAssertNil(request.httpBody)
            XCTAssertEqual(configuration.timeoutIntervalForResource, 10)
        }
    }

    // MARK: The order

    /// What was done, in order, and what came of it.
    @MainActor private func open(home: Bool?, shortcut: Bool?, answersAfter: String?, cancelAfter: String? = nil) async -> ([String], String?, TVOpener.Way?) {
        var steps: [String] = []
        func step(_ name: String, _ result: Bool) -> () async -> Bool { { steps.append(name); return result } }
        let result = await TVOpener.open(home: home.map { step("home", $0) }, shortcut: shortcut.map { step("shortcut", $0) },
                                          valid: { cancelAfter.map { !steps.contains($0) } ?? true }) { patience -> String? in
            steps.append("look \(Int(patience))")
            return answersAfter.map { steps.contains($0) } == true ? "player" : nil
        }
        return (steps, result.player, result.way)
    }

    @MainActor func testTheServiceComesFirstAndTheShortcutOnlyWhenThePlayerStaysAway() async {
        let cases: [(Bool?, Bool?, String?, [String], TVOpener.Way?)] = [
            (true, true, "home", ["home", "look 25"], .home),
            // Refused or too late, but it has opened.
            (false, true, "home", ["home", "look 0"], .home),
            (false, true, "shortcut", ["home", "look 0", "shortcut", "look 25"], .shortcut),
            // It says yes, and nothing opens.
            (true, true, "shortcut", ["home", "look 25", "shortcut", "look 25"], .shortcut),
            (nil, true, "shortcut", ["shortcut", "look 25"], .shortcut),
            (true, nil, "home", ["home", "look 25"], .home),
        ]
        for (home, shortcut, answers, steps, way) in cases {
            let result = await open(home: home, shortcut: shortcut, answersAfter: answers)
            XCTAssertEqual(result.0, steps)
            XCTAssertEqual(result.1, "player")
            XCTAssertEqual(result.2, way)
        }
    }

    @MainActor func testWithoutAnAnswerOfThePlayerNothingHasWorked() async {
        let cases: [(Bool?, Bool?, [String], TVOpener.Way?)] = [
            (true, true, ["home", "look 25", "shortcut", "look 25"], .shortcut), (true, false, ["home", "look 25", "shortcut"], .home),
            (true, nil, ["home", "look 25"], .home), (false, nil, ["home", "look 0"], nil), (nil, false, ["shortcut"], nil), (nil, nil, [], nil),
        ]
        for (home, shortcut, steps, way) in cases {
            let result = await open(home: home, shortcut: shortcut, answersAfter: nil)
            XCTAssertEqual(result.0, steps)
            XCTAssertNil(result.1)
            XCTAssertEqual(result.2, way)
        }
    }

    @MainActor func testCancelEndsItBeforeTheNextWay() async {
        for (stop, steps) in [("home", ["home"]), ("look 25", ["home", "look 25"]), ("shortcut", ["home", "look 25", "shortcut"])] {
            let result = await open(home: true, shortcut: true, answersAfter: nil, cancelAfter: stop)
            XCTAssertEqual(result.0, steps)
            XCTAssertNil(result.1)
        }
    }

    // MARK: By itself

    @MainActor func testAShortcutThatFailedInTheBuildBeforeIsNotTakenForOneThatWorks() {
        let name = "HomeOpenerTests." + UUID().uuidString, then = Date(timeIntervalSince1970: 1_800_000_000)
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        defaults.set(["tv": "OK TV"], forKey: "tvShortcutNames")
        defaults.set(true, forKey: "tvWakeHint.tv")
        defaults.set(["tv": then - 60], forKey: "tvShortcutFailed")
        defaults.set("11", forKey: "tvShortcutFailedIn")
        let memory = OpeningMemory(defaults: defaults, build: "12")
        XCTAssertFalse(memory.isBroken("tv", at: then), "the new build forgets the failure")
        XCTAssertFalse(memory.usesShortcutByItself("tv", at: then), "but nothing has worked yet")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false, at: then))
        func ways(_ byItself: Bool, _ hasHomeOpener: Bool) -> [TVOpener.Way] {
            TVOpener.ways(to: "tv", byItself: byItself, hasHomeOpener: hasHomeOpener, memory: memory, at: then)
        }
        XCTAssertEqual(ways(true, false), [])
        XCTAssertEqual(ways(true, true), [.home], "a silent service does not lead to Shortcuts")
        XCTAssertEqual(ways(false, false), [.shortcut])
        XCTAssertEqual(ways(false, true), [.home], "nor does the button, before the shortcut has worked")
        memory.note(.playerSilent, for: "tv", at: then)
        XCTAssertEqual(ways(true, true), [.home], "a success of Shortcuts alone proves nothing")
        memory.note(.playerAnswered, for: "tv", at: then)
        XCTAssertEqual(ways(true, true), [.home, .shortcut])
        XCTAssertEqual(ways(false, true), [.home, .shortcut])
        memory.note(.shortcutFailed, for: "tv", at: then)
        XCTAssertEqual(ways(true, true), [.home])
        XCTAssertEqual(ways(false, true), [.home, .shortcut], "it has worked once, and the viewer asks for it")
    }

    func testTheProblemNamesTheServiceOnlyWhenItWasTheLastWay() {
        func problem(_ hasHomeOpener: Bool, _ way: TVOpener.Way?) -> String { TVOpener.problem(on: "Living Room", hasHomeOpener: hasHomeOpener, way: way) }
        XCTAssertTrue(problem(true, nil).hasPrefix("The service in your home network did not answer."))
        XCTAssertTrue(problem(true, .home).hasPrefix("The service in your home network answered, but OK Player on Living Room did not."))
        for (hasHomeOpener, way) in [(true, TVOpener.Way.shortcut), (false, .shortcut), (false, nil)] as [(Bool, TVOpener.Way?)] {
            XCTAssertTrue(problem(hasHomeOpener, way).hasPrefix("Living Room did not answer."))
        }
    }

    @MainActor func testByItselfItNeedsAServiceOrAShortcutThatHasWorked() {
        let name = "HomeOpenerTests." + UUID().uuidString, then = Date(timeIntervalSince1970: 1_800_000_000)
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        // What build 11 has left.
        defaults.set(["tv": "My TV"], forKey: "tvShortcutNames")
        let memory = OpeningMemory(defaults: defaults, build: "12")
        XCTAssertEqual(memory.shortcutName(for: "tv"), "My TV")
        XCTAssertEqual(memory.shortcutName(for: "other"), "OK TV")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false, at: then), "nothing was set up")
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: true, at: then))

        memory.note(.shortcutFailed, for: "tv", at: then)
        XCTAssertTrue(memory.opensItself("tv", hasHomeOpener: true, at: then), "the service has nothing to do with the shortcut")
        XCTAssertFalse(memory.usesShortcutByItself("tv", at: then))

        memory.note(.playerAnswered, for: "tv", at: then)
        XCTAssertTrue(OpeningMemory(defaults: defaults, build: "13").opensItself("tv", hasHomeOpener: false, at: then), "it has worked once")
        memory.note(.shortcutFailed, for: "tv", at: then)
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false, at: then))
        memory.want(false, for: "tv")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: true, at: then), "turned off is off")

        memory.forget("tv")
        XCTAssertFalse(memory.opensItself("tv", hasHomeOpener: false, at: then))
        XCTAssertFalse(memory.usesShortcutByItself("tv", at: then), "another pairing proves it anew")
        XCTAssertEqual(OpeningMemory(defaults: defaults, build: "12").shortcutName(for: "tv"), "OK TV")
    }
}
