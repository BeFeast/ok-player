import AppKit
import MediaPlayer
import XCTest
@testable import OKPlayerShell

final class NowPlayingArtworkTests: XCTestCase {
    private func pixel(_ image: CGImage, x: Int, y: Int) -> [UInt8] {
        var bytes = [UInt8](repeating: 0, count: 4)
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        let context = CGContext(data: &bytes, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4, space: space,
                                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        context.draw(image, in: CGRect(x: -x, y: -(image.height - 1 - y), width: image.width, height: image.height))
        return bytes
    }

    private func solid(_ width: Int, _ height: Int, _ color: CGColor, alpha: Bool = false) -> CGImage {
        let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                bitmapInfo: (alpha ? CGImageAlphaInfo.premultipliedLast : .noneSkipLast).rawValue)!
        context.setFillColor(color)
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        return context.makeImage()!
    }

    func testEachRequestGetsOpaquePixelsOfTheAskedSize() throws {
        let red = solid(384, 216, CGColor(srgbRed: 1, green: 0, blue: 0, alpha: 1))
        // MediaPlayer decides which size it hands the handler; the handler draws that size.
        let image = NowPlayingArtwork.image(red, for: CGSize(width: 300, height: 300))
        XCTAssertEqual(image.size, CGSize(width: 300, height: 300))
        let cg = try XCTUnwrap(image.cgImage(forProposedRect: nil, context: nil, hints: nil))
        XCTAssertEqual(cg.width, 300)
        XCTAssertEqual(pixel(cg, x: 150, y: 150), [255, 0, 0, 255], "a wide frame covers a square request")
        XCTAssertFalse(NowPlayingArtwork.image(red, for: CGSize(width: 300, height: 300)) === image,
                       "a fresh image per request")
        XCTAssertEqual(NowPlayingArtwork.image(red, for: .zero).size, CGSize(width: 384, height: 216),
                       "no size asked for: the image's own")

        let artwork = NowPlayingArtwork.make(red)
        XCTAssertEqual(artwork.bounds.size, CGSize(width: 384, height: 216))
        let served = try XCTUnwrap(artwork.image(at: CGSize(width: 300, height: 300))
            .flatMap { $0.cgImage(forProposedRect: nil, context: nil, hints: nil) })
        XCTAssertEqual(pixel(served, x: served.width / 2, y: served.height / 2), [255, 0, 0, 255], "opaque pixels")
    }

    func testTheIconSitsOnItsTileColourNotOnTransparency() throws {
        let clear = NSImage(size: NSSize(width: 64, height: 64))
        let flat = try XCTUnwrap(NowPlayingArtwork.flatten(clear, side: 32))
        let corner = pixel(flat, x: 0, y: 0)
        XCTAssertEqual(corner[3], 255)
        XCTAssertGreaterThan(Int(corner[0]), 230, "pale tile, not black")
        XCTAssertNotNil(NowPlayingArtwork.appIcon(clear))
        XCTAssertNil(NowPlayingArtwork.appIcon(nil))
    }

    // MARK: Own artwork per item

    private final class Loader {
        var requests: [NowPlayingArtworkRequest] = []
        var image: CGImage?
    }

    private func artwork(_ center: RecordingNowPlayingCenter) -> MPMediaItemArtwork? {
        center.last?.info?[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork
    }

    private func settle() async {
        for _ in 0..<5 { await Task.yield() }
    }

    @MainActor
    func testAVideoShowsItsPosterOnceTheDurationIsKnown() async throws {
        let center = RecordingNowPlayingCenter()
        let icon = MPMediaItemArtwork(boundsSize: CGSize(width: 8, height: 8)) { _ in NSImage(size: NSSize(width: 8, height: 8)) }
        let system = SystemIntegration(session: { _ in .noOp }, open: { _ in }, nowPlayingCenter: center,
                                       remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                       recentList: FakeRecentDocumentList(), artwork: icon, clock: { 0 })
        let loader = Loader()
        loader.image = solid(16, 9, CGColor(srgbRed: 0, green: 0, blue: 1, alpha: 1))
        system.artworkLoader = { request in
            loader.requests.append(request)
            return loader.image
        }

        system.update(Snapshots.media(.opening, duration: nil))
        await settle()
        XCTAssertTrue(loader.requests.isEmpty, "a video's poster waits for its duration")
        XCTAssertTrue(artwork(center) === icon)

        system.update(Snapshots.media(.playing))
        await settle()
        XCTAssertEqual(loader.requests.map(\.mediaKind), [.video])
        XCTAssertEqual(loader.requests.first?.duration, 120)
        XCTAssertFalse(artwork(center) === icon, "the poster replaces the icon")
        XCTAssertEqual(artwork(center)?.bounds.size, CGSize(width: 16, height: 9))
        XCTAssertEqual(center.last?.info?[MPMediaItemPropertyTitle] as? String, "Film.mkv")

        system.update(Snapshots.media(.playing, time: 31))
        await settle()
        XCTAssertEqual(loader.requests.count, 1, "asked once per item")

        loader.image = nil
        system.update(Snapshots.media(.playing, path: "/Users/me/Movies/Other.mov"))
        await settle()
        XCTAssertEqual(loader.requests.count, 2)
        XCTAssertTrue(artwork(center) === icon, "the next item without a poster falls back to the icon")
    }

    @MainActor
    func testASongAsksForItsCoverAtOnceAndPrivacyIsPassedOn() async {
        let center = RecordingNowPlayingCenter()
        let system = SystemIntegration(session: { _ in .noOp }, open: { _ in }, nowPlayingCenter: center,
                                       remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                       recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
        let loader = Loader()
        loader.image = solid(16, 16, CGColor(srgbRed: 1, green: 0, blue: 0, alpha: 1))
        system.artworkLoader = { request in
            loader.requests.append(request)
            return loader.image
        }
        system.privateSession = true
        system.update(Snapshots.media(.opening, path: "/Users/me/Music/Song.flac", duration: nil, video: false))
        await settle()
        XCTAssertEqual(loader.requests.map(\.mediaKind), [.audio])
        XCTAssertEqual(loader.requests.first?.privateSession, true)
        XCTAssertNil(artwork(center), "Private must block publication even if a loader returns an image")

        system.update(Snapshots.media(.playing, path: "https://example.com/live", kind: .url))
        await settle()
        XCTAssertEqual(loader.requests.count, 1, "links have no local artwork")
    }
}
