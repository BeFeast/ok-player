import Foundation
import XCTest
@testable import OKPlayerShell

/// A web view stand-in: answers at once with what the test set.
private final class FakeWebAccess: YouTubeWebAccessing {
    var minted: MintedPoToken?
    var storeCookies: [WebCookie] = []
    var signInSucceeds = true
    private(set) var mintedFor: [String] = []
    private(set) var stored: [[WebCookie]] = []
    private(set) var signInShown = 0
    private(set) var signedOut = 0

    func mintPoToken(videoId: String, completion: @escaping (MintedPoToken?) -> Void) {
        mintedFor.append(videoId)
        completion(minted)
    }

    func exportCookies(completion: @escaping ([WebCookie]) -> Void) { completion(storeCookies) }

    func store(cookies: [WebCookie], completion: @escaping () -> Void) {
        stored.append(cookies)
        completion()
    }

    func presentSignIn(completion: @escaping (Bool) -> Void) {
        signInShown += 1
        if signInSucceeds { storeCookies = [YouTubeAccessTests.cookie("SAPISID")] }
        completion(signInSucceeds)
    }

    func signOut(completion: @escaping () -> Void) {
        signedOut += 1
        storeCookies = []
        completion()
    }
}

final class YouTubeAccessTests: XCTestCase {
    static let fixtures: Set<String> = [
        "youtube_access/command-configure.json",
        "youtube_access/command-po-token.json",
        "youtube_access/command-po-token-unavailable.json",
        "youtube_access/command-cookies.json",
        "youtube_access/events-youtube-access.json",
    ]

    static func cookie(_ name: String, domain: String = ".youtube.com", httpOnly: Bool = true) -> WebCookie {
        WebCookie(name: name, value: "example-value", domain: domain, path: "/", secure: true,
                  httpOnly: httpOnly, expires: 1_900_000_000)
    }

    func testYouTubeAccessDocumentsRoundTrip() throws {
        let commands: [String: Command] = [
            "youtube_access/command-configure.json": .youtubeAccess(action: .configure(webView: true, managedYtDlp: true)),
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
