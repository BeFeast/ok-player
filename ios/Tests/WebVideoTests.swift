import XCTest
@testable import RemoteKit

@MainActor
final class WebVideoTests: XCTestCase {
    private func video(_ id: String, _ title: String, _ channel: String = "Channel · 1 day ago") -> BrowseItem {
        BrowseItem(id: "youtube.video.\(id)", kind: .video, title: title, subtitle: channel, source: "youtube")
    }

    func testAPastedAddressIsAVideo() {
        for text in ["https://www.youtube.com/watch?v=abcDEF-_123&t=5s", "https://youtu.be/abcDEF-_123?si=x", " m.youtube.com/shorts/abcDEF-_123 ",
                     "https://youtube.com/live/abcDEF-_123"] {
            XCTAssertEqual(WebVideoAddress.video(in: text), "abcDEF-_123", text)
        }
        for text in ["bridges", "https://example.com/watch?v=abcDEF-_123", "https://youtu.be/short", "https://notyoutube.com/watch?v=abcDEF-_123",
                     "https://youtu.be/abc\"EF-_123"] {
            XCTAssertNil(WebVideoAddress.video(in: text), text)
        }
    }

    func testAHiddenWordHidesATitleAndAChannelInAnySpelling() {
        var hidden = HiddenWords()
        hidden.add(" Берёза ")
        hidden.add("береза")
        XCTAssertEqual(hidden.words, ["Берёза"])
        XCTAssertTrue(hidden.hide(video("1", "Про берёзА и клён")))
        XCTAssertTrue(hidden.hide(video("2", "Other", "Береза ТВ · 2 days ago")))
        XCTAssertFalse(hidden.hide(video("3", "Клён")))
        hidden.remove("Берёза")
        XCTAssertFalse(hidden.hide(video("2", "Береза")))
    }

    func testAVideoGoesOnWhereItStoppedAndAnotherStartOfTheAppKnowsIt() {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let memory = WebVideoMemory(folder: folder)
        let (a, b) = (video("a", "A"), video("b", "B"))
        memory.watched(a, at: 120, of: 600)
        memory.watched(b, at: 595, of: 600)
        memory.watched(a, at: 180, of: 600)
        memory.hide("nothing")
        let next = WebVideoMemory(folder: folder)
        XCTAssertEqual(next.recent.map(\.id), [a.id, b.id])
        XCTAssertEqual(next.place(of: a.id), 180)
        XCTAssertEqual(next.recent[0].progress, 0.3)
        XCTAssertNil(next.place(of: b.id), "it was seen to its end")
        XCTAssertEqual(next.hidden.words, ["nothing"])
        next.hide("b")
        XCTAssertEqual(next.recent.map(\.id), [a.id])
    }

    func testAJumpIsOfferedOnlyInItsStretch() {
        let jumps = [WebJump(start: 10, until: 50, target: 60)]
        XCTAssertNil(WebJump.offered(jumps, at: 9.9))
        XCTAssertEqual(WebJump.offered(jumps, at: 10)?.target, 60)
        XCTAssertNil(WebJump.offered(jumps, at: 50))
    }
}
