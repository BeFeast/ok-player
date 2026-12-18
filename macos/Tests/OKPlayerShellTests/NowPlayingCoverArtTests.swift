import AppKit
import ImageIO
import MediaPlayer
import UniformTypeIdentifiers
import XCTest
@testable import OKPlayerShell

/// A song's embedded or adjacent cover reaches Now Playing through the loader the app installs,
/// with the title and duration beside it; a song without one keeps the app icon.
final class NowPlayingCoverArtTests: XCTestCase {
    private var directory: URL!

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("okp-cover-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: directory)
    }

    /// A solid red 64 × 64 PNG.
    private func redPNG() throws -> Data {
        let context = try XCTUnwrap(CGContext(data: nil, width: 64, height: 64, bitsPerComponent: 8, bytesPerRow: 0,
                                              space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        context.setFillColor(CGColor(srgbRed: 1, green: 0, blue: 0, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: 64, height: 64))
        let image = try XCTUnwrap(context.makeImage())
        let data = NSMutableData()
        let destination = try XCTUnwrap(CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(destination, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(destination))
        return data as Data
    }

    /// About a second of silent MPEG-1 Layer III (128 kbit/s, 44.1 kHz, mono), with an
    /// ID3v2.3 tag that carries `cover` as its front-cover picture when given.
    private func mp3(_ name: String, cover: Data?) throws -> URL {
        var file = Data()
        if let cover {
            var frame = Data([0x00]) + Data("image/png".utf8) + Data([0x00, 0x03, 0x00]) + cover
            var header = Data("APIC".utf8)
            withUnsafeBytes(of: UInt32(frame.count).bigEndian) { header.append(contentsOf: $0) }
            header.append(contentsOf: [0x00, 0x00])
            frame = header + frame
            let size = frame.count
            let syncsafe = [UInt8((size >> 21) & 0x7F), UInt8((size >> 14) & 0x7F),
                            UInt8((size >> 7) & 0x7F), UInt8(size & 0x7F)]
            file.append(Data("ID3".utf8) + Data([0x03, 0x00, 0x00]) + Data(syncsafe) + frame)
        }
        let audioFrame = Data([0xFF, 0xFB, 0x90, 0xC0]) + Data(count: 417 - 4)
        for _ in 0..<40 { file.append(audioFrame) }
        let url = directory.appendingPathComponent(name)
        try file.write(to: url)
        return url
    }

    private func pixel(_ image: CGImage) -> [UInt8] {
        var bytes = [UInt8](repeating: 0, count: 4)
        let context = CGContext(data: &bytes, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
                                space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        context.draw(image, in: CGRect(x: -image.width / 2, y: -image.height / 2, width: image.width, height: image.height))
        return bytes
    }

    @MainActor
    private func play(_ url: URL, icon: MPMediaItemArtwork) async throws -> (RecordingNowPlayingCenter, Bool) {
        let center = RecordingNowPlayingCenter()
        let system = SystemIntegration(session: { _ in .noOp }, open: { _ in }, nowPlayingCenter: center,
                                       remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                       recentList: FakeRecentDocumentList(), artwork: icon, clock: { 0 })
        final class Result { var loaded: Bool? }
        let result = Result()
        // The loader Player.swift installs for audio.
        let loader = MusicArtworkLoader(posters: HistoryPosters(), audioExtensions: ["mp3"])
        system.artworkLoader = { request in
            let image = await loader.load(request.source, privateSession: request.privateSession)
            result.loaded = image != nil
            return image
        }
        system.update(Snapshots.media(.playing, path: url.path, time: 0.2, duration: 1.04, video: false))
        for _ in 0..<200 where result.loaded == nil { try await Task.sleep(nanoseconds: 25_000_000) }
        for _ in 0..<5 { await Task.yield() }
        withExtendedLifetime(system) {}
        return (center, try XCTUnwrap(result.loaded, "the cover lookup finished"))
    }

    private func icon() -> MPMediaItemArtwork {
        MPMediaItemArtwork(boundsSize: CGSize(width: 8, height: 8)) { _ in NSImage(size: NSSize(width: 8, height: 8)) }
    }

    @MainActor
    func testASongsEmbeddedCoverIsTheNowPlayingArtwork() async throws {
        let icon = icon()
        let (center, found) = try await play(try mp3("Cover Song.mp3", cover: try redPNG()), icon: icon)
        XCTAssertTrue(found, "AVFoundation read the ID3 front cover")
        let info = try XCTUnwrap(center.last?.info)
        XCTAssertEqual(info[MPMediaItemPropertyTitle] as? String, "Cover Song.mp3")
        XCTAssertEqual(info[MPMediaItemPropertyPlaybackDuration] as? Double, 1.04)
        XCTAssertEqual((info[MPNowPlayingInfoPropertyMediaType] as? UInt), MPNowPlayingInfoMediaType.audio.rawValue)
        let artwork = try XCTUnwrap(info[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork)
        XCTAssertFalse(artwork === icon, "the cover replaces the app icon")
        let served = try XCTUnwrap(artwork.image(at: CGSize(width: 300, height: 300))?
            .cgImage(forProposedRect: nil, context: nil, hints: nil))
        XCTAssertEqual(pixel(served), [255, 0, 0, 255], "the cover's own pixels")
    }

    /// Negative control: the same song without a picture keeps the app icon, and
    /// still names its title and duration.
    @MainActor
    func testASongWithoutACoverKeepsTheIconAndItsTitle() async throws {
        let icon = icon()
        let (center, found) = try await play(try mp3("Plain Song.mp3", cover: nil), icon: icon)
        XCTAssertFalse(found)
        let info = try XCTUnwrap(center.last?.info)
        XCTAssertTrue(info[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork === icon)
        XCTAssertEqual(info[MPMediaItemPropertyTitle] as? String, "Plain Song.mp3")
        XCTAssertEqual(info[MPMediaItemPropertyPlaybackDuration] as? Double, 1.04)
    }

    @MainActor
    func testSongWithoutEmbeddedPictureUsesItsSidecarForNowPlaying() async throws {
        let song = try mp3("Sidecar.mp3", cover: nil)
        try redPNG().write(to: directory.appendingPathComponent("cover.png"))
        let icon = icon()
        let (center, found) = try await play(song, icon: icon)
        XCTAssertTrue(found)
        let art = try XCTUnwrap(center.last?.info?[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork)
        XCTAssertFalse(art === icon)
        let image = try XCTUnwrap(art.image(at: CGSize(width: 300, height: 300))?
            .cgImage(forProposedRect: nil, context: nil, hints: nil))
        XCTAssertEqual(pixel(image), [255, 0, 0, 255])
    }

    func testMusicSharesHistoryCoverButRespectsLocalSourceAndPrivacy() async throws {
        let song = try mp3("Playlist.MP3", cover: nil)
        try redPNG().write(to: directory.appendingPathComponent("cover.png"))
        let source = MediaSource(kind: .local, location: song.path)
        let posters = HistoryPosters()
        let loader = MusicArtworkLoader(posters: posters, audioExtensions: ["mp3"])
        let cover = await posters.image(path: song.path, duration: 0, privateSession: false)
        let shared = await loader.load(source, privateSession: false)
        XCTAssertNotNil(cover)
        XCTAssertTrue(shared === cover)
        let link = MediaSource(kind: .url, location: song.absoluteString)
        let remote = await loader.load(link, privateSession: false)
        XCTAssertNil(remote)
        let hidden = await loader.load(source, privateSession: true)
        XCTAssertNil(hidden)
        posters.setPrivate(true)
        let stale = await loader.load(source, privateSession: false)
        XCTAssertNil(stale)
    }
}
