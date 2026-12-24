import SwiftUI
import XCTest
@testable import OKPlayerShell

final class TrailerCardTests: XCTestCase {
    /// #1172: no external trailer host is contacted without a deliberate action.
    ///
    /// The requests of an `AsyncImage` cannot be watched here: macOS 27 sends them past a
    /// registered `URLProtocol`. The type of a SwiftUI body names every view it is made of,
    /// so a picture that loads by itself shows there.
    @MainActor
    func testTheCardOfATrailerHasNoPictureThatLoadsFromTheNetwork() throws {
        let page = try JSONDecoder().decode(MovieDetails.self, from: Data("""
        {"key":"page","cast":[],"crew":[],"links":[],"chapters":[],"trailers":[
          {"video":"abcdefghijk","url":"https://www.youtube.com/watch?v=abcdefghijk","name":"Teaser"}]}
        """.utf8))
        let trailer = try XCTUnwrap(page.trailers?.first)
        let views = String(reflecting: type(of: TrailerCard(trailer: trailer).body))
        XCTAssertTrue(views.contains("Image"), "The play button is not named, so nothing else would be: \(views)")
        XCTAssertFalse(views.contains("AsyncImage"), views)

        let loading = String(reflecting: type(of: AsyncImage(url: URL(string: "https://control.invalid/picture.jpg"))))
        XCTAssertTrue(loading.contains("AsyncImage"), "A picture that loads has another name now: \(loading)")
    }
}
