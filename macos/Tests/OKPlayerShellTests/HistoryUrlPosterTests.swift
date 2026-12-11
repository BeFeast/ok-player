import AppKit
import ImageIO
import UniformTypeIdentifiers
import XCTest
@testable import OKPlayerShell

/// The poster of an online History entry is looked up where the session caches it.
final class HistoryUrlPosterTests: XCTestCase {
    private func entry(_ url: String) -> HistoryEntry {
        HistoryEntry(source: MediaSource(kind: .url, location: url), title: "Talk", location: url,
                     position: 0, duration: 0, progress: 0, state: .progress, stateLabel: "",
                     whenLabel: "", updatedAtUnix: 1, resumeFrom: nil)
    }

    private func writeJPEG(to file: URL, width: Int, height: Int) throws {
        let context = try XCTUnwrap(CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                              bytesPerRow: 0, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        context.setFillColor(red: 0.8, green: 0.2, blue: 0.2, alpha: 1)
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        let image = try XCTUnwrap(context.makeImage())
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        let writer = try XCTUnwrap(CGImageDestinationCreateWithURL(file as CFURL, UTType.jpeg.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(writer, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(writer))
    }

    func testAUrlEntryShowsThePosterTheSessionCachedAndNothingOtherwise() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("okp-url-poster-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let url = "https://youtu.be/abc123"
        let posters = HistoryPosters(directory: nil, urlPosterRoot: root)
        let path = try XCTUnwrap(posters.urlPosterPath(url))
        XCTAssertTrue(path.hasPrefix("continue-watching-posters/url-"), path)
        XCTAssertTrue(path.hasSuffix(".jpg"), path)

        let missing = await posters.image(for: entry(url), privateSession: false)
        XCTAssertNil(missing)

        try writeJPEG(to: root.appendingPathComponent(path), width: 64, height: 36)
        let found = await posters.image(for: entry(url), privateSession: true)
        XCTAssertEqual(found?.width, 64)
        XCTAssertEqual(found?.height, 36)

        let other = await posters.image(for: entry("https://youtu.be/other"), privateSession: false)
        XCTAssertNil(other)
    }
}
