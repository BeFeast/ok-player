import Foundation
import XCTest
@testable import OKPlayerShell

/// A web view stand-in: answers at once with what the test set.
private final class FakeWebAccess: YouTubeWebAccessing {
    var playbackAuthorized = false
    var postponeExport = false
    var reply: (([WebCookie]) -> Void)?
    var minted: MintedPoToken?
    var storeCookies: [WebCookie] = []
    var signInSucceeds = true
    var beforeSignInReply: (() -> Void)?
    private(set) var mintedFor: [String] = []
    private(set) var stored: [[WebCookie]] = []
    private(set) var signInShown = 0
    private(set) var signedOut = 0
    var channel: String?

    func accountChannel(completion: @escaping (String?) -> Void) { completion(channel) }

    func store(accountChannel: String?, completion: @escaping () -> Void) {
        channel = accountChannel
        completion()
    }

    func mintPoToken(videoId: String, completion: @escaping (MintedPoToken?) -> Void) {
        mintedFor.append(videoId)
        completion(minted)
    }

    func exportCookies(completion: @escaping ([WebCookie]) -> Void) {
        if postponeExport { reply = completion } else { completion(storeCookies) }
    }

    func store(cookies: [WebCookie], completion: @escaping () -> Void) {
        stored.append(cookies)
        completion()
    }

    func presentSignIn(completion: @escaping (Bool) -> Void) {
        signInShown += 1
        if signInSucceeds { storeCookies = [YouTubeAccessTests.cookie("SAPISID")] }
        beforeSignInReply?()
        completion(signInSucceeds)
    }

    func signOut(completion: @escaping () -> Void) {
        signedOut += 1
        storeCookies = []
        channel = nil
        completion()
    }
}

final class YouTubeAccessTests: XCTestCase {
    static let fixtures: Set<String> = [
        "youtube_access/command-configure.json",
        "youtube_access/command-account.json",
        "youtube_access/command-account-cookies.json",
        "youtube_access/command-po-token.json",
        "youtube_access/command-po-token-unavailable.json",
        "youtube_access/command-cookies.json",
        "youtube_access/events-youtube-access.json",
    ]

    static func cookie(_ name: String, domain: String = ".youtube.com", httpOnly: Bool = true) -> WebCookie {
        WebCookie(name: name, value: "example-value", domain: domain, path: "/", secure: true,
                  httpOnly: httpOnly, expires: 1_900_000_000)
    }

    @MainActor
    func testAccountReplacementDropsPickedVideosEvenWhenTheFeedStaysTheSame() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let app = PlayerApp()
        let web = FakeWebAccess()
        let access = YouTubeAccessController(web: web)
        app.youTubeAccess = access
        app.connectYouTubePage(SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos),
                                             dataDir: root.path, configDir: root.path, cacheDir: root.path, hwdec: nil))
        let page = try XCTUnwrap(app.browser.chrome.youTube)
        let selection = app.browser.chrome.saved.youTubeSelection
        let old = PlaylistVideoPick(id: "old", title: "Old account clip",
                                   source: .saved(.youtube(url: "https://youtu.be/fixture0001")))
        let new = PlaylistVideoPick(id: "new", title: "New account clip",
                                   source: .saved(.youtube(url: "https://youtu.be/fixture0002")))
        let feed = page.feed
        selection.pick(old, through: false, in: [old])
        access.signOut {}
        XCTAssertEqual(page.feed, feed)
        XCTAssertFalse(selection.picking)
        XCTAssertTrue(selection.picked.isEmpty)

        selection.pick(old, through: false, in: [old])
        web.beforeSignInReply = {
            XCTAssertTrue(selection.picked.isEmpty)
        }
        access.signIn { XCTAssertTrue($0) }
        XCTAssertEqual(page.feed, feed)
        selection.pick(new, through: false, in: [new])
        XCTAssertEqual(selection.ordered(in: [new]).map(\.id), [new.id])
    }

    func testTheChannelOfTheAccountEndsWithItsSignIn() throws {
        let web = FakeWebAccess()
        web.storeCookies = [Self.cookie("SAPISID")]
        web.playbackAuthorized = true
        let controller = YouTubeAccessController(web: web)
        var late: ((String) -> Void)?
        controller.browseChannel { channel, keep in
            XCTAssertNil(channel)
            keep("first")
            late = keep
        }
        XCTAssertEqual(web.channel, "first")
        controller.isPrivate = { true }
        controller.browseChannel { channel, _ in XCTAssertNil(channel) }
        late?("second")
        XCTAssertEqual(web.channel, "first", "a private session neither writes nor removes it")
        controller.isPrivate = { false }

        // The sign-in ran out and somebody else signs in.
        web.storeCookies = []
        var replaced = 0
        controller.onAccountReplaced = { replaced += 1 }
        web.beforeSignInReply = {
            XCTAssertNil(web.channel, "gone before the new cookies are there")
            XCTAssertEqual(replaced, 1)
        }
        controller.signIn { XCTAssertTrue($0) }
        XCTAssertNil(web.channel)
        XCTAssertEqual(replaced, 2)
        late?("first")
        XCTAssertNil(web.channel, "an answer about the account before is not kept")

        // No request and no export carries it.
        let kept = try XCTUnwrap(YouTubeCookies.channelCookie("1.0.100000000000000000001.lists"))
        XCTAssertTrue(YouTubeCookies.isChannel(kept))
        XCTAssertEqual(kept.value, "1.0.100000000000000000001.lists")
        XCTAssertTrue(YouTubeCookies.export([kept]).isEmpty)
    }

    func testYouTubeAccessDocumentsRoundTrip() throws {
        let commands: [String: Command] = [
            "youtube_access/command-configure.json": .youtubeAccess(action: .configure(webView: true, managedYtDlp: true)),
            "youtube_access/command-account.json": .youtubeAccess(action: .account(connected: true)),
            "youtube_access/command-account-cookies.json": .youtubeAccess(action: .accountCookies(
                generation: 31, cookies: [Self.cookie("SAPISID")]
            )),
            "youtube_access/command-po-token.json": .youtubeAccess(action: .poToken(
                videoId: "yAOEZbQL2H0",
                visitorData: "CgtWaXNpdG9y",
                contentToken: "MnContentToken",
                sessionToken: "MnSessionToken",
                lifetimeSeconds: 21_600
            )),
            "youtube_access/command-po-token-unavailable.json": .youtubeAccess(action: .poTokenUnavailable(
                videoId: "yAOEZbQL2H0"
            )),
            "youtube_access/command-cookies.json": .youtubeAccess(action: .cookies(cookies: [Self.cookie("SAPISID")])),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }
        let batch = try GoldenFixtures.decode(EventBatch.self, "youtube_access/events-youtube-access.json")
        XCTAssertEqual(batch.events, [
            .youtubeAccess(event: .mintPoToken(videoId: "yAOEZbQL2H0")),
            .youtubeAccess(event: .exportCookies),
            .youtubeAccess(event: .cookiesRotated(cookies: [Self.cookie("__Secure-1PSIDTS", httpOnly: false)])),
            .youtubeAccess(event: .accountCookies(generation: 31)),
        ])
    }

    func testOnlyAccountCookiesLeaveTheStore() throws {
        func make(_ name: String, _ domain: String, expires: Date?) throws -> HTTPCookie {
            var properties: [HTTPCookiePropertyKey: Any] = [.name: name, .value: "v", .domain: domain, .path: "/",
                                                            .secure: "TRUE"]
            if let expires { properties[.expires] = expires } else { properties[.discard] = "TRUE" }
            return try XCTUnwrap(HTTPCookie(properties: properties))
        }
        // HTTPCookie caps an expiry at 400 days from now, so the sample stays inside it.
        let soon = Int64(Date().timeIntervalSince1970) + 30 * 24 * 60 * 60
        let exported = YouTubeCookies.export([
            try make("SAPISID", ".youtube.com", expires: Date(timeIntervalSince1970: TimeInterval(soon))),
            try make("NID", ".google.com", expires: nil),
            try make("tracker", ".example.com", expires: nil),
            try make("SID", ".notyoutube.com", expires: nil),
        ])
        XCTAssertEqual(exported.map(\.name), ["SAPISID", "NID"])
        XCTAssertEqual(exported[0].expires, soon)
        XCTAssertNil(exported[1].expires, "a session cookie has no expiry")
        XCTAssertTrue(exported[0].secure)
        XCTAssertTrue(YouTubeCookies.isSignedIn(exported))
        XCTAssertFalse(YouTubeCookies.isSignedIn([Self.cookie("NID", domain: ".google.com")]))

        // A rotated cookie goes back as a store cookie; one outside the account domains does not.
        var rotated = Self.cookie("__Secure-1PSIDTS", httpOnly: false)
        rotated.expires = soon
        let back = try XCTUnwrap(YouTubeCookies.httpCookie(rotated))
        XCTAssertEqual(back.name, "__Secure-1PSIDTS")
        XCTAssertEqual(back.domain, ".youtube.com")
        XCTAssertEqual(back.expiresDate, Date(timeIntervalSince1970: TimeInterval(soon)))
        XCTAssertNil(YouTubeCookies.httpCookie(Self.cookie("x", domain: ".example.com")))
    }

    func testTheControllerAnswersTheSessionsRequests() {
        let web = FakeWebAccess()
        let controller = YouTubeAccessController(web: web)
        var sent: [Command] = []
        controller.dispatch = { command in sent.append(command); return .applied }

        controller.start()
        XCTAssertEqual(sent.last, .youtubeAccess(action: .configure(webView: true, managedYtDlp: true)))

        web.minted = MintedPoToken(visitorData: "Cgt", contentToken: "content", sessionToken: "session")
        controller.handle(.mintPoToken(videoId: "yAOEZbQL2H0"))
        XCTAssertEqual(sent.last, .youtubeAccess(action: .poToken(
            videoId: "yAOEZbQL2H0", visitorData: "Cgt", contentToken: "content", sessionToken: "session",
            lifetimeSeconds: YouTubeAccessController.poTokenLifetimeSeconds
        )))

        web.minted = nil
        controller.handle(.mintPoToken(videoId: "yAOEZbQL2H0"))
        XCTAssertEqual(sent.last, .youtubeAccess(action: .poTokenUnavailable(videoId: "yAOEZbQL2H0")))

        web.storeCookies = [Self.cookie("SAPISID")]
        controller.handle(.exportCookies)
        XCTAssertEqual(sent.last, .youtubeAccess(action: .cookies(cookies: [Self.cookie("SAPISID")])))

        let rotated = [Self.cookie("__Secure-1PSIDTS", httpOnly: false)]
        let sentBefore = sent.count
        controller.handle(.cookiesRotated(cookies: rotated))
        XCTAssertEqual(web.stored, [rotated], "rotated cookies go back to the store")
        XCTAssertEqual(sent.count, sentBefore, "and nothing goes to the session")
    }

    func testRecoveryOnlyAccountCanConnectWithoutSigningInAgain() {
        let web = FakeWebAccess()
        web.storeCookies = [Self.cookie("SAPISID")]
        let controller = YouTubeAccessController(web: web)
        var sent: [Command] = []
        controller.dispatch = { command in sent.append(command); return .applied }
        controller.start()
        let model = YouTubeAccountModel(access: controller)
        model.refresh()
        XCTAssertTrue(model.canConnect)
        XCTAssertEqual(sent.count, 1)
        model.connect()
        XCTAssertFalse(model.canConnect)
        XCTAssertEqual(web.signInShown, 0)
        XCTAssertEqual(sent.last, .youtubeAccess(action: .account(connected: true)))
        let reopened = YouTubeAccessController(web: web)
        reopened.dispatch = controller.dispatch
        sent = []
        reopened.start()
        XCTAssertEqual(sent.last, .youtubeAccess(action: .account(connected: true)))
        reopened.handle(.accountCookies(generation: 31))
        XCTAssertEqual(sent.last, .youtubeAccess(action: .accountCookies(
            generation: 31, cookies: web.storeCookies
        )))
        web.postponeExport = true
        reopened.handle(.accountCookies(generation: 32))
        reopened.signOut {}
        web.reply?([Self.cookie("SAPISID")])
        reopened.handle(.cookiesRotated(cookies: [Self.cookie("SAPISID")]))
        XCTAssertFalse(web.playbackAuthorized)
        XCTAssertEqual(sent.last, .youtubeAccess(action: .account(connected: false)))
        XCTAssertTrue(web.stored.isEmpty)
    }

    func testFreshSignInConnectsBeforeRetryAndExpiredStoreRequestsNoLogin() {
        let web = FakeWebAccess()
        let controller = YouTubeAccessController(web: web)
        var sent: [Command] = []
        controller.dispatch = { command in sent.append(command); return .applied }
        controller.signIn(forPlayback: true) { signedIn in
            XCTAssertTrue(signedIn)
            XCTAssertEqual(sent.last, .youtubeAccess(action: .account(connected: true)))
        }
        var expired = Self.cookie("SAPISID")
        expired.expires = 1
        web.storeCookies = [expired, Self.cookie("LOGIN_INFO", domain: ".notyoutube.com")]
        controller.handle(.accountCookies(generation: 2))
        XCTAssertEqual(sent.last, .youtubeAccess(action: .accountCookies(generation: 2, cookies: [])))
        XCTAssertEqual(web.signInShown, 1)
        XCTAssertTrue(web.playbackAuthorized)
        web.storeCookies = [Self.cookie("SAPISID")]
        controller.handle(.accountCookies(generation: 3))
        XCTAssertEqual(sent.last, .youtubeAccess(action: .accountCookies(generation: 3, cookies: web.storeCookies)))
    }

    func testFailureCardAndExistingStoreDoNotExtendRecoveryConsent() {
        let web = FakeWebAccess()
        let controller = YouTubeAccessController(web: web)
        var sent: [Command] = []
        controller.dispatch = { command in sent.append(command); return .applied }
        controller.signIn { XCTAssertTrue($0) }
        XCTAssertEqual(web.signInShown, 1)
        XCTAssertFalse(web.playbackAuthorized)
        XCTAssertTrue(YouTubeCookies.isSignedIn(web.storeCookies))
        // A subsequent card or a stale Settings button cannot grant consent
        // because WebKit could complete immediately with the existing login.
        controller.signIn { XCTAssertTrue($0) }
        controller.signIn(forPlayback: true) { XCTAssertTrue($0) }
        XCTAssertEqual(web.signInShown, 1)
        XCTAssertFalse(web.playbackAuthorized)
        XCTAssertTrue(sent.isEmpty)
    }

    func testChangingIdentityDuringSignInAlwaysCompletesWithoutConnecting() {
        for duringRead in [false, true] {
            let web = FakeWebAccess()
            let controller = YouTubeAccessController(web: web)
            web.postponeExport = duringRead
            web.beforeSignInReply = { [weak controller] in controller?.signOut {} }
            var replies: [Bool] = []
            controller.signIn(forPlayback: true) { replies.append($0) }
            if duringRead {
                controller.signOut {}
                web.reply?([])
            }
            XCTAssertEqual(replies, [false])
            XCTAssertEqual(web.signInShown, duringRead ? 0 : 1)
            XCTAssertFalse(web.playbackAuthorized)
        }
    }

    func testTransientEmptyCookieSnapshotKeepsConnectedPlayback() {
        let web = FakeWebAccess()
        web.playbackAuthorized = true
        web.postponeExport = true
        let controller = YouTubeAccessController(web: web)
        var sent: [Command] = []
        controller.dispatch = { command in sent.append(command); return .applied }
        controller.handle(.accountCookies(generation: 7))
        web.reply?([])
        XCTAssertTrue(sent.isEmpty)
        let cookies = [Self.cookie("SAPISID")]
        web.reply?(cookies)
        XCTAssertEqual(sent, [.youtubeAccess(action: .accountCookies(generation: 7, cookies: cookies))])
        XCTAssertTrue(web.playbackAuthorized)
    }

    func testConsentIsBoundToTheSignInStore() throws {
        let suite = "okplayer-test-" + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = YouTubeWebAccess(defaults: defaults)
        XCTAssertFalse(store.playbackAuthorized)
        store.playbackAuthorized = true
        XCTAssertTrue(YouTubeWebAccess(defaults: defaults).playbackAuthorized)
        defaults.set(UUID().uuidString, forKey: YouTubeWebAccess.storeIdentifierKey)
        XCTAssertFalse(YouTubeWebAccess(defaults: defaults).playbackAuthorized)
    }

    func testTheSettingsModelShowsAndChangesTheSignIn() {
        let web = FakeWebAccess()
        let model = YouTubeAccountModel(access: YouTubeAccessController(web: web))
        var states: [YouTubeAccountModel.State] = []
        model.onChange = { states.append($0) }

        model.refresh()
        XCTAssertEqual(model.state, .signedOut)
        XCTAssertEqual(model.statusText, "Not signed in")
        XCTAssertTrue(model.canSignIn)
        XCTAssertFalse(model.canSignOut)

        model.signIn()
        XCTAssertEqual(web.signInShown, 1)
        XCTAssertEqual(model.state, .signedIn)
        XCTAssertTrue(web.playbackAuthorized)
        XCTAssertEqual(states, [.checking, .signedOut, .signingIn, .signedIn])

        model.signOut()
        XCTAssertEqual(web.signedOut, 1)
        XCTAssertEqual(model.state, .signedOut)

        web.signInSucceeds = false
        model.signIn()
        XCTAssertEqual(model.state, .signedOut, "a closed sign-in window leaves it signed out")
    }

    func testWebURLsFromTheSystemAreRecognisedForAFreshOpen() {
        XCTAssertTrue(HandoffRouter.isWebURL("https://www.youtube.com/watch?v=LZNGC4dc8jM"))
        XCTAssertTrue(HandoffRouter.isWebURL("  HTTP://example.com/a.mp4\n"))
        XCTAssertFalse(HandoffRouter.isWebURL("file:///Users/example/Movies/a.mkv"))
        XCTAssertFalse(HandoffRouter.isWebURL("ok-player://open?url=https%3A%2F%2Fexample.com"))
        XCTAssertFalse(HandoffRouter.isWebURL("/Users/example/https.mkv"))
    }

    func testTheSignInCardActionDecodes() throws {
        let data = Data(#"{"action":"sign_in_to_youtube","label":"Sign in to YouTube"}"#.utf8)
        let view = try SessionJSON.makeDecoder().decode(FailureActionView.self, from: data)
        XCTAssertEqual(view.action, .signInToYoutube)
        XCTAssertEqual(FailureKind(rawValue: "sign_in_required"), .signInRequired)
    }
}
