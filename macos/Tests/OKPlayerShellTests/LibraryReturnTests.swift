import XCTest
@testable import OKPlayerShell

final class LibraryReturnTests: XCTestCase {
    func testReturningToLastOfTwentyLibrariesReusesTheLoadedPage() throws {
        let roots = try (1...20).map { id in
            let row = """
            {"id":"r\(id)","title":"Library \(id)","kind":"CollectionFolder","folder":true}
            """
            return try JSONDecoder().decode(JellyfinNode.self, from: Data(row.utf8))
        }
        var requests = [String]()
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: roots))
            case "children":
                requests.append(request["root"] as? String ?? "")
                reply(JellyfinReply(entries: []))
            case "resume", "recent", "history", "discover", "search": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected request")
            }
        }
        library.connect(password: "fixture")
        library.openLibrary(roots[19])
        let last = try XCTUnwrap(library.directory)
        library.openLibrary(roots[0])
        library.openLibrary(roots[19])
        XCTAssertTrue(library.directory === last)
        XCTAssertEqual(requests, ["r20", "r1"])
    }
}
