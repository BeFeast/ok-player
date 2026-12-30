import AppKit
import XCTest
@testable import OKPlayerShell

/// Exercise the window, not just the album view. Continue and History
/// remove the library's hosting view while the decoder keeps running.
final class BrowserMusicTests: XCTestCase {
    @MainActor
    func testCornerActionsResumeTheMovieAfterTheAlbumHasEnded() {
        _ = NSApplication.shared
        let app = PlayerApp()
        app.connectBrowser()
        let session = app.jellyfinLibrary.musicSession
        var resumes = 0
        session.restorePlayer = { resumes += 1 }
        for action in [app.browser.onExpand, app.browser.onPause] {
            session.canReturn = true
            session.stop(keepingReturn: true)
            XCTAssertNil(session.track)
            action()
            XCTAssertFalse(session.canReturn)
        }
        XCTAssertEqual(resumes, 2)
    }

    @MainActor
    func testMusicKeepsASingleInteractiveBarAcrossBrowserPages() throws {
        _ = NSApplication.shared
        let app = PlayerApp()
        let size = NSSize(width: 980, height: 660)
        let window = NSWindow(contentRect: CGRect(origin: .zero, size: size), styleMask: .borderless,
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        app.window = window
        let root = NSView(frame: CGRect(origin: .zero, size: size))
        window.contentView = root
        app.history.install(in: root)
        let video = NSView()
        root.addSubview(video)
        app.browser.install(in: root, video: video, full: [])
        app.connectBrowser()
        let library = app.jellyfinLibrary
        let album = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"album","title":"New Day","folder":true,"kind":"MusicAlbum"}
        """.utf8))
        let song = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"song","title":"Morning","kind":"Audio","folder":false,"duration":230,"artists":["River"]}
        """.utf8))
        let page = JellyfinDirectory(album)
        page.append([song])
        let session = library.musicSession
        func settle() {
            let end = Date().addingTimeInterval(0.18)
            repeat {
                root.layoutSubtreeIfNeeded()
                root.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < end
        }
        func bars() -> [NSView] {
            root.subviews.filter { !$0.isHidden && $0.identifier?.rawValue == "music.transport" }
        }
        settle()
        let originalHeight = app.history.welcomeView.frame.height
        XCTAssertTrue(bars().isEmpty)
        session.playing = page
        session.track = song
        session.position = 37
        for section in [PlayerSection.library, .home, .history, .library] {
            app.navigation.browse(section)
            app.history.present(section)
            app.syncBrowserChrome()
            if section == .history { window.setContentSize(NSSize(width: 440, height: 540)) }
            session.paused = section == .history
            settle()
            XCTAssertFalse(window.isVisible)
            let bar = try XCTUnwrap(bars().first, "No playback controls on " + section.rawValue)
            XCTAssertEqual(bars().count, 1)
            XCTAssertGreaterThan(bar.frame.height, 55)
            XCTAssertEqual(bar.frame.minY, root.bounds.minY, accuracy: 1)
            XCTAssertEqual(bar.frame.width, root.bounds.width, accuracy: 1)
            XCTAssertEqual(app.history.welcomeView.frame.minY, bar.frame.maxY, accuracy: 1)
            let hit = root.hitTest(CGPoint(x: bar.frame.midX, y: bar.frame.midY))
            XCTAssertTrue(hit === bar || hit?.isDescendant(of: bar) == true)
            XCTAssertTrue(library.musicTrack === song)
            XCTAssertEqual(library.musicPosition, 37)
            let player = app.browser.nowPlaying
            XCTAssertEqual(try XCTUnwrap(player.controls["music.toggle"]).frame.midX, bar.frame.midX, accuracy: 1)
            try XCTUnwrap(player.controls["music.current"]?.activate)()
            settle()
            XCTAssertTrue(player.showingDetail)
            XCTAssertTrue(app.browser.chrome.nowPlaying)
            XCTAssertGreaterThan(bar.frame.height, BrowserMusic.height)
            try XCTUnwrap(player.controls["music.queue"]?.activate)()
            settle()
            XCTAssertTrue(player.showingQueue)
            XCTAssertNotNil(player.controls["music.queued:song"])
            XCTAssertEqual(try XCTUnwrap(player.controls["music.toggle"]).frame.midX, bar.frame.midX, accuracy: 1)
            app.browser.chrome.back()
            settle()
            XCTAssertFalse(player.showingDetail)
            XCTAssertFalse(player.showingQueue)
            XCTAssertTrue(library.musicTrack === song)
            XCTAssertEqual(library.musicPosition, 37)
            XCTAssertEqual(bar.frame.height, BrowserMusic.height, accuracy: 1)
        }
        window.setContentSize(size)
        session.stop()
        settle()
        XCTAssertTrue(bars().isEmpty)
        XCTAssertEqual(app.history.welcomeView.frame.height, originalHeight, accuracy: 1)
    }

    /// #1762: the reason and Retry stand above the bar, and the page gives them room.
    @MainActor
    func testASongThatBrokeOffShowsRetryAboveItsBar() throws {
        _ = NSApplication.shared
        final class Decoder: MusicDecoding {
            var reply: ((MusicSnapshot?) -> Void)?
            func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) {}
            func stop(_ completion: @escaping () -> Void) { completion() }
            func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) { self.reply = reply }
        }
        let decoder = Decoder()
        let library = JellyfinLibrary { _, _ in }
        let session = library.musicSession
        session.decoder = decoder
        let root = NSView(frame: CGRect(x: 0, y: 0, width: 440, height: 540))
        let window = NSWindow(contentRect: root.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = root
        let bar = BrowserMusic()
        var reserved: CGFloat = -1
        bar.install(in: root, library: library, chrome: BrowserChrome(), reserve: { reserved = $0 })
        func settle() {
            let end = Date().addingTimeInterval(0.18)
            repeat {
                root.layoutSubtreeIfNeeded()
                root.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < end
        }
        let album = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"album","title":"New Day","folder":true,"kind":"MusicAlbum"}
        """.utf8))
        let song = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"song","title":"Morning","kind":"Audio","folder":false,"duration":230}
        """.utf8))
        let page = JellyfinDirectory(album)
        page.append([song])
        session.root = page
        session.playing = page
        session.track = song
        settle()
        XCTAssertEqual(reserved, BrowserMusic.height)
        XCTAssertNil(bar.controls["music.retry"])
        for reason in ["The connection was lost before the end of the song.", nil] {
            session.command(["op": "state"], library: library)
            decoder.reply?(MusicSnapshot(index: 0, next: nil, position: 40, paused: reason != nil, failed: false,
                                         finished: false, codec: nil, prepared: nil, order: nil, broken: reason))
            settle()
            let height = BrowserMusic.height + (reason == nil ? 0 : BrowserMusic.breakHeight)
            XCTAssertEqual(reserved, height)
            XCTAssertEqual(try XCTUnwrap(bar.host).frame.height, height, accuracy: 1)
            XCTAssertEqual(bar.controls["music.retry"] != nil, reason != nil)
            if let retry = bar.controls["music.retry"], let play = bar.controls["music.toggle"] {
                XCTAssertFalse(retry.frame.intersects(play.frame))
                XCTAssertGreaterThan(retry.frame.width, 40)
                XCTAssertLessThanOrEqual(retry.frame.maxX, root.bounds.maxX)
            }
        }
        session.stop()
        XCTAssertEqual(reserved, 0)
    }

    /// Signing out, or the server switching accounts, stops the album. The
    /// bar on Continue and History must go with it, give its space back and
    /// keep nothing of the old account's queue or Now Playing page.
    @MainActor
    func testSignOutRemovesTheTransportFromContinueAndHistory() throws {
        _ = NSApplication.shared
        let size = NSSize(width: 980, height: 660)
        for section in [PlayerSection.home, .history] {
            let app = PlayerApp()
            let window = NSWindow(contentRect: CGRect(origin: .zero, size: size), styleMask: .borderless,
                                  backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            defer { window.close() }
            app.window = window
            let root = NSView(frame: CGRect(origin: .zero, size: size))
            window.contentView = root
            app.history.install(in: root)
            let video = NSView()
            root.addSubview(video)
            app.browser.install(in: root, video: video, full: [])
            app.connectBrowser()
            let library = app.jellyfinLibrary
            let album = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
            {"id":"album","title":"New Day","folder":true,"kind":"MusicAlbum"}
            """.utf8))
            let song = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
            {"id":"song","title":"Morning","kind":"Audio","folder":false,"duration":230}
            """.utf8))
            let page = JellyfinDirectory(album)
            page.append([song])
            func settle() {
                let end = Date().addingTimeInterval(0.18)
                repeat {
                    root.layoutSubtreeIfNeeded()
                    root.displayIfNeeded()
                    RunLoop.main.run(until: Date().addingTimeInterval(0.01))
                } while Date() < end
            }
            func bars() -> [NSView] {
                root.subviews.filter { !$0.isHidden && $0.identifier?.rawValue == "music.transport" }
            }
            app.navigation.browse(section)
            app.history.present(section)
            app.syncBrowserChrome()
            settle()
            let originalHeight = app.history.welcomeView.frame.height
            let session = library.musicSession
            session.root = page
            session.playing = page
            session.track = song
            session.position = 37
            settle()
            let bar = try XCTUnwrap(bars().first, "No playback controls on " + section.rawValue)
            XCTAssertEqual(app.history.welcomeView.frame.minY, bar.frame.maxY, accuracy: 1)
            let player = app.browser.nowPlaying
            try XCTUnwrap(player.controls["music.current"]?.activate)()
            try XCTUnwrap(player.controls["music.queue"]?.activate)()
            settle()
            XCTAssertTrue(player.showingQueue)
            XCTAssertTrue(app.browser.chrome.nowPlaying)
            XCTAssertEqual(session.queue.map(\.id), ["song"], "Queue must be populated before sign-out")

            library.signOut()
            settle()
            XCTAssertTrue(bars().isEmpty, "Controls left on " + section.rawValue)
            XCTAssertEqual(app.history.welcomeView.frame.height, originalHeight, accuracy: 1)
            XCTAssertFalse(player.showingQueue)
            XCTAssertFalse(player.showingDetail)
            XCTAssertFalse(app.browser.chrome.nowPlaying)
            XCTAssertTrue(player.controls.isEmpty)
            XCTAssertNil(library.musicTrack)
            XCTAssertNil(library.musicAlbum)
            XCTAssertTrue(session.queue.isEmpty)
            XCTAssertNil(session.playing)
            XCTAssertNil(session.root)
            XCTAssertNil(session.parkedTrack)
            XCTAssertEqual(library.musicPosition, 0)
        }
    }
}
