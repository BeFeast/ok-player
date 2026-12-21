import AppKit
import MediaPlayer
import XCTest
@testable import OKPlayerShell

/// Keep these cases runnable on the previous shell with only the tests overlaid.
final class YouTubeNowPlayingTests: XCTestCase {
    private let page = "https://youtu.be/fixture0001?si=private"

    private func system(_ center: RecordingNowPlayingCenter) -> SystemIntegration {
        SystemIntegration(session: { _ in .noOp }, open: { _ in }, nowPlayingCenter: center,
                          remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                          recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
    }

    private func poster() throws -> CGImage {
        let context = try XCTUnwrap(CGContext(data: nil, width: 160, height: 90, bitsPerComponent: 8,
                                               bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                               bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        return try XCTUnwrap(context.makeImage())
    }

    func testOnlyConfirmedPublicYouTubeVideoIsReadyWithoutDuration() throws {
        var video = Snapshots.media(.playing, path: page, kind: .url, duration: nil)
        let request = try XCTUnwrap(NowPlayingArtworkRequest(snapshot: video, privateSession: false))
        XCTAssertTrue(request.lookup.ready)
        XCTAssertEqual(request.mediaKind, .video)
        XCTAssertEqual(request.source, video.source)
        XCTAssertNil(NowPlayingArtworkRequest(snapshot: video, privateSession: true))
        video.status = .paused
        XCTAssertNotNil(NowPlayingArtworkRequest(snapshot: video, privateSession: false))
        video.source = MediaSource(kind: .url, location: "https://youtu.be/fixture0001?label=clip.mp3")
        XCTAssertEqual(NowPlayingState(snapshot: video)?.mediaKind, .video)
        for status in [Status.opening, .ended, .idle] {
            video.status = status
            XCTAssertNil(NowPlayingArtworkRequest(snapshot: video, privateSession: false))
        }
        video.status = .playing
        for link in [
            "https://example.org/clip.mp4", "okpjellyfin://private/item",
            "https://www.youtube.com/playlist?list=fixture0001",
            "https://youtube.com/watch?v=fixture0001&v=fixture0002",
            "https://studio.youtube.com/watch?v=fixture0001",
            "https://youtube.com.example.org/watch?v=fixture0001",
            "https://user@youtu.be/fixture0001", "https://youtu.be/short",
            "https://youtu.be/fixture0001\0.invalid"
        ] {
            video.source = MediaSource(kind: .url, location: link)
            XCTAssertNil(NowPlayingArtworkRequest(snapshot: video, privateSession: false))
        }
        video.source = request.source
        video.video = nil
        XCTAssertNil(NowPlayingArtworkRequest(snapshot: video, privateSession: false))
    }

    @MainActor
    func testPosterReachesSystemOverlayAndOnlyCurrentQueueRowThenClearsForGuest() async throws {
        _ = NSApplication.shared
        let center = RecordingNowPlayingCenter()
        let integration = system(center)
        let picture = try poster()
        let video = Snapshots.media(.playing, path: page, kind: .url, duration: nil, title: "Winter tide")
        let source = try XCTUnwrap(video.source)
        let entry = PlaylistEntry(source: source, title: "Winter tide")
        let panel = UpNextPanel()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 320, height: 440),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = panel
        panel.show(upNextView(PlaylistState(items: [entry, entry], currentIndex: 0)))
        panel.select(.upNext)
        window.layoutIfNeeded()
        func cell(_ row: Int) throws -> UpNextCellView {
            try XCTUnwrap(panel.tableView.view(atColumn: 0, row: row, makeIfNecessary: true) as? UpNextCellView)
        }
        func shows(_ cell: UpNextCellView, _ poster: NSImage) -> Bool {
            cell.subviews.compactMap { $0 as? NSImageView }.contains { $0.image?.size == poster.size && !$0.isHidden }
        }
        let current = try cell(0)
        let overlay = TransportOverlay()
        overlay.sessionChanged(video)
        let chrome = BrowserChrome()
        chrome.updatePlayback(video, title: video.title)
        let published = expectation(description: "one decoded poster")
        var loads = 0
        integration.artworkLoader = { request in
            loads += 1
            XCTAssertEqual(request.source, source)
            return picture
        }
        integration.onArtwork = { item, image in
            panel.showArtwork(image, for: item)
            overlay.showArtwork(image, for: item)
            chrome.updateArtwork(image, for: item)
            if image != nil { published.fulfill() }
        }
        integration.update(video)
        await fulfillment(of: [published], timeout: 2)
        let info = try XCTUnwrap(center.last?.info)
        XCTAssertEqual(info[MPMediaItemPropertyTitle] as? String, "Winter tide")
        let art = try XCTUnwrap(info[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork)
        XCTAssertEqual(art.bounds.size, CGSize(width: 160, height: 90))
        XCTAssertEqual(overlay.artwork.image?.size, art.bounds.size)
        XCTAssertNotNil(chrome.videoArt)
        let displayed = try XCTUnwrap(panel.nowPlayingIcon.image)
        XCTAssertEqual(displayed.size, art.bounds.size)
        XCTAssertTrue(shows(current, displayed))
        XCTAssertFalse(shows(try cell(1), displayed), "same URL, different queue position")
        panel.tableView.reloadData()
        window.layoutIfNeeded()
        XCTAssertTrue(shows(try cell(0), displayed), "a newly bound cell reuses the poster")

        var paused = video
        paused.status = .paused
        paused.duration = 120
        integration.update(paused)
        await Task.yield()
        XCTAssertEqual(loads, 1)
        integration.update(paused, guestQueue: true)
        XCTAssertNil(center.last?.info?[MPMediaItemPropertyArtwork])
        XCTAssertEqual(center.last?.info?[MPMediaItemPropertyTitle] as? String, "OK Player")
        XCTAssertFalse(shows(try cell(0), displayed))
        XCTAssertFalse(panel.nowPlayingIcon.image === displayed)
        XCTAssertNotEqual(overlay.artwork.image?.size, art.bounds.size)
        XCTAssertNil(chrome.videoArt)
        integration.privateSession = true
        integration.update(video)
        await Task.yield()
        XCTAssertEqual(loads, 1, "neither guest nor private playback requests a picture")
    }

    @MainActor
    func testLateResultCannotFollowPlaybackOrAPrivacyChange() async throws {
        let picture = try poster()
        for transition in ["different video", "private", "guest", "closed"] {
            let center = RecordingNowPlayingCenter()
            let integration = system(center)
            let video = Snapshots.media(.playing, path: page, kind: .url)
            let started = expectation(description: "lookup started")
            let finished = expectation(description: "late result returned")
            var pending: CheckedContinuation<CGImage?, Never>?
            integration.artworkLoader = { request in
                guard request.source == video.source else { return nil }
                let result: CGImage? = await withCheckedContinuation { reply in
                    pending = reply
                    started.fulfill()
                }
                finished.fulfill()
                return result
            }
            integration.onArtwork = { _, image in XCTAssertNil(image, transition) }
            integration.update(video)
            await fulfillment(of: [started], timeout: 2)
            let reply = try XCTUnwrap(pending)
            switch transition {
            case "private":
                integration.privateSession = true
                integration.update(video)
            case "guest": integration.update(video, guestQueue: true)
            case "closed": integration.update(.init())
            default: integration.update(Snapshots.media(.playing, path: "https://youtu.be/fixture0002", kind: .url))
            }
            reply.resume(returning: picture)
            await fulfillment(of: [finished], timeout: 2)
            await Task.yield()
            XCTAssertNil(center.last?.info?[MPMediaItemPropertyArtwork], transition)
        }
    }

    @MainActor
    func testLocatorsNeverBecomeSystemOverlayOrQueueText() throws {
        _ = NSApplication.shared
        let controller = PlayerWindowController(contentRect: NSRect(x: 0, y: 0, width: 960, height: 580))
        controller.window.isReleasedWhenClosed = false
        defer { controller.window.close() }
        let overlay = TransportOverlay()
        overlay.mediaTitle = { controller.titleChrome.title }
        let cell = UpNextCellView()
        for label in [page, "fixture0001?si=private", "fixture0001#private", "videoplayback?token=private",
                      "Cut https://example.org/?sig=private", "Test TOKEN=private", "Clip\0token=private"] {
            let video = Snapshots.media(.playing, path: page, kind: .url, title: label)
            controller.sessionChanged(video)
            overlay.sessionChanged(video)
            XCTAssertEqual(NowPlayingState(snapshot: video)?.title, "OK Player")
            XCTAssertEqual(overlay.titleLabel.stringValue, "OK Player")
            XCTAssertEqual(overlay.titleLabel.toolTip, "OK Player")
            let row = UpNextRow(index: 0, source: try XCTUnwrap(video.source), title: label,
                                state: .current, canPlayNext: false)
            cell.show(row)
            XCTAssertEqual(cell.textField?.stringValue, "OK Player")
            XCTAssertEqual(cell.toolTip, "OK Player")
            XCTAssertEqual(cell.accessibilityLabel(), "Now playing, OK Player")
        }
        XCTAssertEqual(NowPlayingState(snapshot: Snapshots.media(.playing, path: page, kind: .url))?.title, "OK Player")
    }
}
