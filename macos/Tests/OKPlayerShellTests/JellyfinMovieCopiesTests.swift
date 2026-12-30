import XCTest
@testable import OKPlayerShell

final class JellyfinMovieCopiesTests: XCTestCase {
    func testChoosingAnotherCopyUsesItsOwnPlaybackAndQueueIdentity() throws {
        let copy = #"{"id":"stereo","title":"Tide","kind":"Movie","container":"mp4","duration":599,"position":17,"progress":0.028,"artwork":false}"#
        let replyJSON = """
        {"items":[{"id":"original","title":"Tide","kind":"Movie","container":"mkv","duration":600,
                   "position":105,"progress":0.175,"artwork":false,"copies":[\(copy)]}]}
        """
        let grouped = try JSONDecoder().decode(JellyfinReply.self, from: Data(replyJSON.utf8))
        let alternate = try JSONDecoder().decode(JellyfinTitle.self, from: Data(copy.utf8))
        var playbackID: String?
        var queueID: String?
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility", "resume", "recent", "logout": reply(JellyfinReply())
            case "movies":
                reply(JellyfinReply(items: [], page: JellyfinPage(offset: 0, first: 1, last: 2,
                                                                  total: 2, previous: nil, next: nil)))
            case "discover": reply(grouped)
            case "play":
                playbackID = request["id"] as? String
                reply(JellyfinReply(stream: "okpjellyfin://fixture/Jellyfin.mp4", canResume: true))
            case "queuerow":
                queueID = request["id"] as? String
                reply(JellyfinReply(queueStream: "okpjellyfin://row/A.mp4"))
            default: XCTFail("Unexpected action")
            }
        }
        library.connect(password: "fixture")
        library.show(.movies)
        XCTAssertEqual(library.items.map(\.id), ["original"])
        library.selection = library.items.first
        XCTAssertEqual(library.selection?.localStart, 105)
        library.selection = alternate
        XCTAssertEqual(library.selection?.localStart, 17)
        library.queueNext(alternate)
        XCTAssertEqual(queueID, "stereo")
        var position: Double?
        library.play(alternate) { _, start in position = start }
        XCTAssertEqual(playbackID, "stereo")
        XCTAssertEqual(position, 17)
        library.signOut()
        library.selection = alternate
        XCTAssertNil(library.selection)
    }

    func testLookupCopiesAllowSelectingAndQueueingAlternateFile() throws {
        let copy = #"{"id":"stereo","title":"Arrival","kind":"Movie","container":"mp4","duration":6900,"position":17,"progress":0.002,"artwork":false}"#
        let replyJSON = """
        {"items":[{"id":"original","title":"Arrival","kind":"Movie","container":"mkv","duration":6900,
                   "position":105,"progress":0.015,"artwork":false,"copies":[\(copy)]}]}
        """
        let grouped = try JSONDecoder().decode(JellyfinReply.self, from: Data(replyJSON.utf8))
        let alternate = try JSONDecoder().decode(JellyfinTitle.self, from: Data(copy.utf8))
        var queuedID: String?
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility", "resume", "recent", "search", "logout": reply(JellyfinReply(items: []))
            case "lookup": reply(grouped)
            case "queuerow":
                queuedID = request["id"] as? String
                reply(JellyfinReply(queueStream: "okpjellyfin://row/A.mp4"))
            default: XCTFail("Unexpected action")
            }
        }
        library.connect(password: "fixture")
        var found: [JellyfinTitle] = []
        library.searchCatalogue("Arrival") { found = $0 }
        XCTAssertEqual(found.map(\.id), ["original"])
        let lead = try XCTUnwrap(found.first)
        XCTAssertEqual(library.copies(for: lead).map(\.id), ["original", "stereo"])
        library.selection = alternate
        XCTAssertEqual(library.selection?.id, "stereo")
        library.queueNext(alternate)
        XCTAssertEqual(queuedID, "stereo")
    }
}
