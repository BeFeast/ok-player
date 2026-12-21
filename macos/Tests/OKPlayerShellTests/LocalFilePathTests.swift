import AppKit
import XCTest
@testable import OKPlayerShell

final class LocalFilePathTests: XCTestCase {
    private func item(_ path: String) -> LocalCatalogItem {
        let name = URL(fileURLWithPath: path).lastPathComponent
        return LocalCatalogItem(path: path, filename: name, title: "Tetris",
                                kind: .movie, year: 2023, lookupTitle: "Tetris")
    }

    func testLocalDetailsShowTheFullFilePathNotOnlyTheName() {
        let video = item("/Volumes/Films/Tetris (2023)/Tetris (2023).mkv")
        XCTAssertEqual(LocalFilePath.display(video.source),
                       "/Volumes/Films/Tetris (2023)/Tetris (2023).mkv")
    }

    func testRemoteAndRelativeSourcesHaveNoFilePath() {
        XCTAssertNil(LocalFilePath.display(MediaSource(kind: .url, location: "https://example.com/v.mp4")))
        XCTAssertNil(LocalFilePath.display(MediaSource(kind: .url, location: "/looks/like/a/path.mkv")))
        XCTAssertNil(LocalFilePath.display(MediaSource(kind: .local, location: "")))
        XCTAssertNil(LocalFilePath.display(MediaSource(kind: .local, location: "Tetris.mkv")))
    }

    func testCopyPathPutsTextAndFileURLOnThePasteboard() {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("okp-copy-path-\(UUID().uuidString)"))
        defer { pasteboard.releaseGlobally() }
        let video = item("/Volumes/Media/Movies/Tetris (2023).mkv")
        XCTAssertTrue(LocalFilePath.copy(video.source, to: pasteboard))
        XCTAssertEqual(pasteboard.string(forType: .string), "/Volumes/Media/Movies/Tetris (2023).mkv")
        XCTAssertEqual(pasteboard.string(forType: .fileURL).flatMap(URL.init(string:))?.path,
                       "/Volumes/Media/Movies/Tetris (2023).mkv")
    }

    func testCopyPathLeavesThePasteboardAloneForAStream() {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("okp-copy-path-\(UUID().uuidString)"))
        defer { pasteboard.releaseGlobally() }
        pasteboard.clearContents()
        pasteboard.setString("kept", forType: .string)
        XCTAssertFalse(LocalFilePath.copy(MediaSource(kind: .url, location: "https://example.com/v.mp4"),
                                          to: pasteboard))
        XCTAssertEqual(pasteboard.string(forType: .string), "kept")
    }
}
