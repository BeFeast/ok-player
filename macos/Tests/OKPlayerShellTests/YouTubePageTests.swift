import Foundation
import XCTest
@testable import OKPlayerShell

private final class FakePage: YouTubePageServing {
    var requests: [[String: Any]] = []
    var fetchReply = #"{"signed":true,"signed_out":false,"rotated":[],"error":null}"#
    var fresh = false
    /// The channels turn out to be of another account channel: the videos go.
    var channelsDropVideos = false
    private var videosFresh: Bool?
    var held: [() -> Void] = []
    var holdsFetches = false

    static func view(fresh: Bool, videosFresh: Bool) -> String {
        """
        {"title":"For Me","items":[{"id":"vidLegacy01","url":"https://www.youtube.com/watch?v=vidLegacy01",
        "title":"Kernel scheduling","channel_id":"UC_x5XG1OV2P6uZZ5FSM9Ttw","channel":"Dev Channel","duration":3723,
        "live":false,"premiere":false,"short":false,"viewed":false,"later":false,"starred":false,"taste":0}],
        "live":[],"total":1,"navigation":[],"prefs":{},"private":false,"damaged":false,"writable":true,
        "can_undo":false,"has_more":false,"loaded":true,"subscriptions_fresh":\(videosFresh),"channels_fresh":\(fresh),
        "saved_topic":false}
        """.replacingOccurrences(of: "\"prefs\":{}", with: """
        "prefs":{"view_mode":"list","rail_visible":true,"hide_shorts":true,"live_mode":"separate",
        "duration_filter":"any","status_filter":"unwatched","sort_mode":"for_me","updated_at_unix":0}
        """)
    }

    func send(_ request: [String: Any], reply: @escaping (Data?) -> Void) {
        requests.append(request)
        switch request["op"] as? String {
        case "view": reply(Data(Self.view(fresh: fresh, videosFresh: videosFresh ?? (channelsDropVideos || fresh)).utf8))
        case "fetch":
            if channelsDropVideos { videosFresh = request["feed"] as? String != "channels" }
            let answer = { [self] in fresh = true; reply(Data(fetchReply.utf8)) }
            if holdsFetches { held.append(answer) } else { answer() }
        default: reply(Data(#"{"changed":true}"#.utf8))
        }
    }

    func fetches() -> [[String: Any]] { requests.filter { $0["op"] as? String == "fetch" } }
}

final class YouTubePageTests: XCTestCase {
    private let cookie = WebCookie(name: "SAPISID", value: "example-value", domain: ".youtube.com", path: "/",
                                   secure: true, httpOnly: true, expires: 4_102_444_800)

    private func model(_ page: FakePage, signedIn: Bool = true, isPrivate: Bool = false,
                       asked: @escaping () -> Void = {}) -> YouTubePageModel {
        YouTubePageModel(service: page, account: YouTubePageAccount(cookies: { [cookie] reply in
            asked()
            reply(signedIn ? [cookie] : []) { _ in }
        }, connect: { $0(true) }), isPrivate: isPrivate)
    }

    func testAConnectedAccountLoadsItsSubscriptions() throws {
        let page = FakePage()
        let model = model(page)
        model.shown()
        XCTAssertEqual(page.fetches().map { $0["feed"] as? String }, ["subscriptions"])
        let sent = try XCTUnwrap(page.fetches().first?["cookies"] as? [[String: Any]])
        XCTAssertEqual(sent.first?["http_only"] as? Bool, true)
        XCTAssertEqual(model.page?.items.first?.length, "1:02:03")
        XCTAssertFalse(model.showsConnect)
        XCTAssertFalse(model.busy)
    }

    func testWithoutAnAccountThePageOffersToConnectAndStillSearches() {
        let page = FakePage()
        let model = model(page, signedIn: false)
        model.shown()
        XCTAssertTrue(page.fetches().isEmpty)
        XCTAssertTrue(model.showsConnect)
        model.text = " jazz "
        model.search()
        XCTAssertEqual(page.fetches().map { $0["feed"] as? String }, ["search:jazz"])
        XCTAssertFalse(model.showsConnect)
    }

    func testASearchNeverAsksForTheAccount() {
        let page = FakePage()
        var asked = 0
        let model = model(page, asked: { asked += 1 })
        model.open("search:jazz")
        XCTAssertEqual(asked, 0)
        XCTAssertEqual((page.fetches().first?["cookies"] as? [Any])?.count, 0)
    }

    func testTheChannelOfTheAccountGoesWithItsListsOnlyAndIsKept() {
        let page = FakePage()
        page.fetchReply = #"{"signed":true,"channel":"1.0.100000000000000000001.lists"}"#
        var kept: String?
        let model = YouTubePageModel(service: page, account: YouTubePageAccount(cookies: { [cookie] reply in
            reply([cookie]) { _ in }
        }, connect: { $0(true) }, channel: { reply in reply(kept) { kept = $0 } }), isPrivate: false)
        model.shown()
        XCTAssertNil(page.fetches().last?["channel"])
        XCTAssertEqual(kept, "1.0.100000000000000000001.lists")
        model.reload()
        XCTAssertEqual(page.fetches().last?["feed"] as? String, "subscriptions")
        XCTAssertEqual(page.fetches().last?["channel"] as? String, kept)
        for feed in ["channel:UC_x5XG1OV2P6uZZ5FSM9Ttw", "search:jazz"] {
            model.open(feed)
            XCTAssertEqual(page.fetches().last?["feed"] as? String, feed)
            XCTAssertNil(page.fetches().last?["channel"])
            XCTAssertEqual((page.fetches().last?["cookies"] as? [Any])?.count, 0)
        }
    }

    func testVideosOfAnotherChannelAreReadAgainAfterTheChannels() {
        let page = FakePage()
        page.channelsDropVideos = true
        let model = model(page)
        model.shown()
        XCTAssertEqual(page.fetches().map { $0["feed"] as? String }, ["channels", "subscriptions"])
    }

    func testTheCoreHearsTheKeptChannelBeforeItsSavedListsAreDrawn() {
        let page = FakePage()
        let model = YouTubePageModel(service: page, account: YouTubePageAccount(cookies: { [cookie] reply in
            reply([cookie]) { _ in }
        }, connect: { $0(true) }, channel: { reply in reply("1.0..lists") { _ in } }), isPrivate: false)
        model.shown()
        XCTAssertEqual(page.requests.prefix(2).map { $0["op"] as? String }, ["account", "view"])
        XCTAssertEqual(page.requests.first?["channel"] as? String, "1.0..lists")
        model.shown()
        XCTAssertEqual(page.requests.filter { $0["op"] as? String == "account" }.count, 1)
        model.accountReplaced()
        model.shown()
        XCTAssertEqual(page.requests.filter { $0["op"] as? String == "account" }.count, 2)
    }

    func testAPrivateSessionNeverAsksForTheAccountAndDropsAnEarlierReply() {
        let page = FakePage()
        var asked = 0
        let model = model(page, asked: { asked += 1 })
        page.holdsFetches = true
        model.shown()
        XCTAssertEqual(page.held.count, 1)
        let before = asked
        model.setPrivate(true)
        page.held.forEach { $0() }
        model.reload()
        model.open("channel:UC_x5XG1OV2P6uZZ5FSM9Ttw")
        XCTAssertEqual(asked, before)
        XCTAssertFalse(model.signedIn)
        XCTAssertEqual((page.fetches().last?["cookies"] as? [Any])?.count, 0)
    }

    func testAnotherAccountStartsWithoutTheOldFeedOrItsLateCookies() {
        let page = FakePage()
        page.holdsFetches = true
        page.fetchReply = #"{"signed":true,"rotated":[{"name":"SAPISID","value":"new","domain":".youtube.com","path":"/","secure":true,"http_only":true}]}"#
        var kept = 0
        let model = YouTubePageModel(service: page, account: YouTubePageAccount(cookies: { [cookie] reply in
            reply([cookie]) { _ in kept += 1 }
        }, connect: { $0(true) }), isPrivate: false)
        model.shown()
        model.accountReplaced()
        page.held.forEach { $0() }
        XCTAssertEqual(kept, 0)
        XCTAssertEqual(page.requests.filter { $0["op"] as? String == "forget" }.count, 1)
        XCTAssertFalse(model.signedIn)
        XCTAssertFalse(model.busy)
        page.held = []
        page.fresh = false
        model.shown()
        XCTAssertEqual(page.fetches().last?["session"] as? UInt64, 1)
        page.held.forEach { $0() }
        XCTAssertEqual(kept, 1)
    }

    func testWatchingReportsEveryFiveSecondsAndTheEnd() {
        let page = FakePage()
        let model = model(page)
        var snapshot = SessionSnapshot()
        snapshot.source = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=vidLegacy01")
        snapshot.duration = 100
        for position in stride(from: 1.0, through: 12.0, by: 1) {
            snapshot.timePos = position
            model.observe(snapshot, guestQueue: false)
        }
        snapshot.status = .ended
        snapshot.endReason = .eof
        snapshot.duration = nil
        model.observe(snapshot, guestQueue: false)
        model.observe(snapshot, guestQueue: false)
        let progress = page.requests.filter { $0["op"] as? String == "progress" }
        XCTAssertEqual(progress.map { $0["position"] as? Double }, [1, 6, 11, 100])
        XCTAssertEqual(progress.last?["finished"] as? Bool, true)
    }

    func testAVideoOfAPrivateSessionIsNotNotedAfterItAndIsWhenOpenedAnew() {
        let page = FakePage()
        let model = model(page, isPrivate: true)
        var snapshot = SessionSnapshot()
        snapshot.status = .playing
        snapshot.source = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=vidLegacy01")
        snapshot.duration = 100
        snapshot.timePos = 50
        model.observe(snapshot, guestQueue: true)
        model.setPrivate(false)
        model.observe(snapshot, guestQueue: true)
        // The rows of a list play on.
        snapshot.source = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=vidLegacy02")
        snapshot.status = .ended
        snapshot.endReason = .eof
        model.observe(snapshot, guestQueue: true)
        var progress: [[String: Any]] { page.requests.filter { $0["op"] as? String == "progress" } }
        XCTAssertTrue(progress.isEmpty, "\(progress)")
        snapshot.status = .playing
        snapshot.endReason = nil
        model.observe(snapshot, guestQueue: false)
        XCTAssertEqual(progress.map { $0["position"] as? Double }, [50])
    }

    func testClearingTheHistoryAlsoForgetsWhatWasWatchedHere() {
        let page = FakePage()
        let model = model(page)
        var snapshot = SessionSnapshot()
        snapshot.source = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=vidLegacy01")
        snapshot.duration = 100
        snapshot.timePos = 10
        model.observe(snapshot, guestQueue: false)
        model.historyCleared()
        model.historyCleared()
        snapshot.timePos = 50
        model.observe(snapshot, guestQueue: false) // it plays on and stays out
        snapshot.source = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=vidLegacy02")
        model.observe(snapshot, guestQueue: false)
        XCTAssertEqual(page.requests.map { $0["op"] as? String },
                       ["progress", "clear_watched", "clear_watched", "progress"])
    }

    /// The real core page: every field this shell reads is in its reply.
    func testTheCorePageAnswersAndKeepsAChoice() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        func opened(_ service: YouTubePageService) -> YouTubePageModel {
            let model = YouTubePageModel(service: service, account: nil, isPrivate: false)
            let shown = expectation(description: "page")
            model.refresh { _ in shown.fulfill() }
            wait(for: [shown], timeout: 10)
            return model
        }
        let service = YouTubePageService(directory: directory.path, privateSession: false)
        let model = opened(service)
        let page = try XCTUnwrap(model.page)
        XCTAssertEqual(page.title, "For Me")
        XCTAssertTrue(page.writable)
        XCTAssertEqual(page.navigation.filter { $0.section == "feeds" }.map(\.feed),
                       ["for_me", "subscriptions", "watch_later", "favorites"])
        model.set(\.viewMode, "grid")
        model.set(\.durationFilter, "standard10_to30m")
        let saved = expectation(description: "saved")
        service.send(["op": "undo"]) { _ in saved.fulfill() }
        wait(for: [saved], timeout: 10)
        let prefs = try XCTUnwrap(
            opened(YouTubePageService(directory: directory.path, privateSession: false)).page?.prefs)
        XCTAssertEqual(prefs.viewMode, "grid")
        XCTAssertEqual(prefs.durationFilter, "standard10_to30m")
    }
}
