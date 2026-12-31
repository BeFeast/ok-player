import XCTest
@testable import RemoteKit

final class MessageTests: XCTestCase {
    private func text(_ request: HTTPRequest) throws -> String { String(decoding: try request.encoded(), as: UTF8.self) }

    func testRequestCarriesTheFixedHostSignatureAndLength() throws {
        let get = try text(HTTPRequest(target: "/v1/state", authorization: "OKPlayer a.b.1.c.d"))
        XCTAssertTrue(get.hasPrefix("GET /v1/state HTTP/1.1\r\nHost: okplayer.local\r\n"))
        XCTAssertTrue(get.contains("\r\nAuthorization: OKPlayer a.b.1.c.d\r\n"))
        XCTAssertFalse(get.lowercased().contains("origin"))
        let post = try text(HTTPRequest(method: "POST", target: "/v1/pair", body: Data("{}".utf8)))
        XCTAssertTrue(post.contains("\r\nContent-Type: application/json\r\nContent-Length: 2\r\n"))
        XCTAssertTrue(post.hasSuffix("\r\n\r\n{}"))
    }

    func testQueryValuesAreEscapedAndMissingOnesLeftOut() {
        XCTAssertEqual(HTTPRequest.target("/v1/search", [("q", "a&b=c d+é"), ("cursor", nil)]), "/v1/search?q=a%26b%3Dc%20d%2B%C3%A9")
    }

    func testATargetCannotAddHeaderLines() {
        for target in ["/v1/artwork?id=1\r\nX: y", "/a b", "//other/x", "http://other/"] {
            XCTAssertThrowsError(try HTTPRequest(target: target).encoded(), target)
        }
        XCTAssertThrowsError(try HTTPRequest(target: "/", authorization: "OKPlayer a\r\nX: y").encoded())
    }

    func testRequestAboveTheProtocolLimitIsRefused() {
        XCTAssertThrowsError(try HTTPRequest(method: "POST", target: "/v1/play", body: Data(count: 64 * 1024)).encoded())
    }

    func testResponseIsReadFromAnySplit() throws {
        let bytes = Data("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-A: b\r\n\r\nhello".utf8)
        var parser = ResponseParser(bodyLimit: 10)
        for byte in bytes.dropLast() { XCTAssertNil(try parser.append(Data([byte]))) }
        let response = try parser.append(Data(bytes.suffix(1)))
        XCTAssertEqual(response?.status, 200)
        XCTAssertEqual(response?.body, Data("hello".utf8))
        XCTAssertEqual(response?.headers["x-a"], "b")
    }

    func testUnsafeResponsesAreRefused() {
        let refused = ["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", "HTTP/1.1 200 OK\r\n\r\n",
                       "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
                       "HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n",
                       "SSH-2.0-x\r\n\r\n"]
        for text in refused {
            var parser = ResponseParser(bodyLimit: 10)
            XCTAssertThrowsError(try parser.append(Data(text.utf8)), text)
        }
        var endless = ResponseParser(bodyLimit: 10)
        XCTAssertThrowsError(try endless.append(Data(repeating: 65, count: 20_000)))
    }

    func testStateAndPagesSurviveNewWords() throws {
        let state = try JSONDecoder().decode(PlayerState.self, from: Data(#"{"status":"rewinding","extra":1}"#.utf8))
        XCTAssertEqual(state.status, .idle)
        XCTAssertFalse(state.can.seek)
        let page = try JSONDecoder().decode(BrowsePage.self, from: Data(#"""
        {"title":"T","layout":"carousel","next":null,"items":[{"id":"1","type":"game","title":"G"},
        {"id":"2","type":"video","title":"V","progress":1.7}]}
        """#.utf8))
        XCTAssertEqual(page.layout, .list)
        XCTAssertEqual(page.items.map(\.id), ["2"])
        XCTAssertEqual(page.items[0].progress, 1)
        XCTAssertNil(page.missing, "a player from before does not send it")
        let short = try JSONDecoder().decode(BrowsePage.self, from: Data(#"{"title":"T","items":[],"missing":"Could not check 1 collection."}"#.utf8))
        XCTAssertEqual(short.missing, "Could not check 1 collection.")
    }

    func testCommandsUseTheContractsWordsAndValues() throws {
        func body(_ action: PlayerAction) throws -> NSDictionary {
            try JSONSerialization.jsonObject(with: JSONEncoder().encode(PlayerCommand(action, id: "x"))) as! NSDictionary
        }
        XCTAssertEqual(try body(.pause), ["id": "x", "action": "pause"])
        XCTAssertEqual(try body(.skip(-10)), ["id": "x", "action": "skip", "value": -10])
        XCTAssertEqual(try body(.seek(-3)), ["id": "x", "action": "seek", "value": 0])
        XCTAssertEqual(try body(.volume(140)), ["id": "x", "action": "volume", "value": 100])
        XCTAssertEqual(try body(.fullscreen(true)), ["id": "x", "action": "fullscreen", "value": true])
    }

    func testAttemptsLeftIsReadInsideOrBesideTheError() {
        let inside = PlayerFault(status: 403, body: Data(#"{"error":{"code":"wrong_code","message":"No.","attempts_left":3}}"#.utf8))
        let beside = PlayerFault(status: 403, body: Data(#"{"error":{"code":"wrong_code","message":"No."},"attempts_left":2}"#.utf8))
        XCTAssertEqual(inside.attemptsLeft, 3)
        XCTAssertEqual(beside.attemptsLeft, 2)
        let locked = PlayerFault(status: 429, body: Data(#"{"error":{"code":"pairing_locked","message":"No.","retry_after":1920}}"#.utf8))
        XCTAssertEqual(locked.retryAfter, 1920)
        XCTAssertEqual(PlayerFault(status: 500, body: Data("oops".utf8)).code, "http_500")
    }
}
