import SwiftUI
import XCTest
@testable import OKPlayerShell

/// The YouTube video of the last launch, which waits for Play. No window comes onto the screen.
final class WaitingVideoTests: XCTestCase {
    private let session = RecordingHistorySession()

    private func queue(waitingAt: Int? = 77, title: String = "Fixture YouTube", after: Int = 1) -> PlaylistState {
        let page = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=fixture0001")
        let next = (0..<after).map { PlaylistEntry(source: MediaSource(kind: .local, location: "/tmp/\($0).mkv"), title: "\($0).mkv") }
        return PlaylistState(items: [PlaylistEntry(source: page, title: title)] + next, currentIndex: 0, waitingAt: waitingAt)
    }

    func testTheWaitingVideoHasATitleAndAPlaceButNeverAnAddress() {
        XCTAssertEqual(queue().waiting, WaitingVideo(title: "Fixture YouTube", place: 77, heading: "You stopped in a YouTube video"))
        XCTAssertEqual(queue().waiting?.clock, "1:17")
        XCTAssertEqual(queue(waitingAt: 0).waiting?.heading, "Up next")
        XCTAssertEqual(queue(waitingAt: 0).waiting?.clock, "0:00")
        XCTAssertEqual(queue(title: "https://www.youtube.com/watch?v=fixture0001").waiting?.title, "YouTube video")
        XCTAssertNil(queue(waitingAt: nil).waiting)
        XCTAssertNil(PlaylistState().waiting)
    }

    /// #1827: a film of Play Next waits in the same way. It has no place to show, and can be taken out.
    func testAFilmThatWaitsIsNoYouTubeVideo() {
        let film = MediaSource(kind: .url, location: "okpjellyfin://row/A.mkv")
        func waits(_ title: String) -> PlaylistState {
            PlaylistState(items: [PlaylistEntry(source: film, title: title)], currentIndex: 0, waitingAt: 0)
        }
        XCTAssertEqual(waits("The Sea").waiting?.heading, "Up next")
        var resumed = waits("The Sea")
        resumed.waitingAt = 33
        XCTAssertEqual(resumed.waiting?.heading, "Resume a Jellyfin title")
        XCTAssertEqual(waits("The Sea").waiting?.title, "The Sea")
        XCTAssertEqual(waits("").waiting?.title, "Jellyfin title")
        XCTAssertTrue(waits("The Sea").canRemoveWaiting)
        XCTAssertEqual(waits("The Sea").next, film)
        XCTAssertTrue(queue().canRemoveWaiting, "a page of YouTube as well")
        let file = PlaylistEntry(source: MediaSource(kind: .local, location: "/Films/Harbour.mkv"), title: "Harbour.mkv")
        XCTAssertEqual(PlaylistState(items: [file], currentIndex: 0, waitingAt: 40).waiting?.heading, "Resume playback")
        XCTAssertTrue(PlaylistState(items: [file], currentIndex: 0, waitingAt: 40).canRemoveWaiting, "it was behind a film")
        XCTAssertEqual(queue(waitingAt: nil).next?.location, "/tmp/0.mkv")
        XCTAssertNil(queue(waitingAt: nil, after: 0).next)
        XCTAssertFalse(queue(waitingAt: nil).canRemoveWaiting)
    }

    /// Nothing is open while films wait, and a phone is told of what is open only.
    func testAPhoneIsNotToldWhatWaits() {
        let state = RemoteHostState(snapshot: SessionSnapshot(), display: .clear, title: "The Sea")
        XCTAssertEqual(state.status, .idle)
        XCTAssertNil(state.title)
        XCTAssertNil(state.media)
    }

    func testTheNextLaunchSaysOnceThatTheMusicIsGone() throws {
        let suite = "music-at-quit-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        MusicAtQuit.note(playing: true, privateSession: false, in: defaults)
        XCTAssertTrue(MusicAtQuit.take(from: defaults))
        XCTAssertFalse(MusicAtQuit.take(from: defaults))

        MusicAtQuit.note(playing: true, privateSession: true, in: defaults)
        XCTAssertFalse(MusicAtQuit.take(from: defaults))

        MusicAtQuit.note(playing: true, privateSession: false, in: defaults)
        MusicAtQuit.note(playing: false, privateSession: false, in: defaults)
        XCTAssertFalse(MusicAtQuit.take(from: defaults))
    }

    func testPlayNextStartsAtOnceOnlyWithNothingToFollow() {
        let store = SessionStore()
        XCTAssertTrue(PlayerApp.playNextStarts(store))
        store.replace(playlist: queue())
        XCTAssertFalse(PlayerApp.playNextStarts(store))
        store.replace(playlist: queue(waitingAt: nil))
        XCTAssertTrue(PlayerApp.playNextStarts(store))
        store.replace(with: Snapshots.media(.paused))
        XCTAssertFalse(PlayerApp.playNextStarts(store))
    }

    /// #1913: Play was pressed before the server answered. The row says so, and the film that opens then
    /// takes the place of Home as it would have at once.
    func testAPressOfPlayIsShownUntilTheFilmOpens() {
        func film(_ address: String, at place: Int?, asked: Bool?) -> PlaylistState {
            let source = MediaSource(kind: .url, location: address)
            return PlaylistState(items: [PlaylistEntry(source: source, title: "The Sea")], currentIndex: 0,
                                 waitingAt: place, playAsked: asked)
        }
        let waits = film("okpjellyfin://row/A.mkv", at: 897, asked: true)
        XCTAssertEqual(waits.waiting?.asked, true)
        XCTAssertEqual(film("okpjellyfin://row/A.mkv", at: 897, asked: nil).waiting?.asked, false)

        let opened = film("okpjellyfin://film/B.mkv", at: nil, asked: nil)
        let source = opened.items[0].source
        XCTAssertEqual(opened.opensAsAsked(before: waits, playing: source), "The Sea")
        XCTAssertNil(opened.opensAsAsked(before: waits, playing: nil), "nothing has opened")
        var unasked = waits
        unasked.playAsked = nil
        XCTAssertNil(opened.opensAsAsked(before: unasked, playing: source), "it comes back paused, and Home may stay")
        let tooLate = film("okpjellyfin://row/A.mkv", at: 897, asked: nil)
        XCTAssertNil(tooLate.opensAsAsked(before: waits, playing: nil))
    }

    @MainActor
    func testHomeShowsTheWaitingVideoAndPlaysItAtEverySize() throws {
        for size in [CGSize(width: 1280, height: 720), CGSize(width: 540, height: 360)] {
            let model = try home()
            var plays = 0
            model.onPlayWaiting = { plays += 1 }
            XCTAssertNil(controls(of: WelcomeView(model: model, posters: HistoryPosters(canDecode: false)), size,
                                  until: "open-file-button")["waiting-play"])
            model.waiting = queue().waiting
            let shown = controls(of: WelcomeView(model: model, posters: HistoryPosters(canDecode: false)), size,
                                 until: "waiting-play")
            let bar = try XCTUnwrap(shown["waiting"]?.frame)
            let button = try XCTUnwrap(shown["waiting-play"])
            XCTAssertTrue(bar.contains(button.frame), "\(size)")
            XCTAssertTrue(CGRect(origin: .zero, size: size).contains(bar), "\(size)")
            let open = try XCTUnwrap(shown["open-file-button"]?.frame)
            XCTAssertFalse(bar.intersects(open), "\(size)")
            button.activate?()
            XCTAssertEqual(plays, 1)

            model.waiting?.asked = true
            let asked = controls(of: WelcomeView(model: model, posters: HistoryPosters(canDecode: false)), size,
                                 until: "waiting-play")
            let cancel = try XCTUnwrap(asked["waiting-play"])
            XCTAssertTrue(try XCTUnwrap(asked["waiting"]?.frame).contains(cancel.frame), "\(size)")
            cancel.activate?()
            XCTAssertEqual(plays, 2)
        }
    }

    @MainActor
    func testTheFirstRunCardShowsTheWaitingVideoAsWell() throws {
        _ = NSApplication.shared
        for size in [CGSize(width: 1280, height: 720), CGSize(width: 540, height: 310),
                     CGSize(width: 440, height: 252)] {
            let card = WelcomeFirstRun()
            card.frame = CGRect(origin: .zero, size: size)
            let window = NSWindow(contentRect: card.frame, styleMask: .borderless, backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            defer { window.close() }
            window.contentView = card
            card.layoutSubtreeIfNeeded()
            XCTAssertTrue(card.waitingBar.isHidden)
            let before = card.convert(card.openButton.bounds, from: card.openButton)

            var plays = 0
            card.showWaiting(queue().waiting) { plays += 1 }
            card.layoutSubtreeIfNeeded()
            XCTAssertFalse(card.waitingBar.isHidden)
            XCTAssertEqual(window.contentLayoutRect.size, size, "the bar does not make the window wider")
            let bar = card.convert(card.waitingBar.bounds, from: card.waitingBar)
            XCTAssertEqual(bar.width, min(640, size.width - 48), accuracy: 1)
            XCTAssertTrue(card.bounds.contains(bar), "\(size)")
            XCTAssertEqual(card.mark.isHidden, size.height < 300)
            XCTAssertTrue(card.mark.isHidden || card.bounds.contains(card.convert(card.mark.bounds, from: card.mark)), "\(size)")
            XCTAssertFalse(bar.intersects(card.convert(card.openButton.bounds, from: card.openButton)))
            card.waitingBar.rootView?.play()
            XCTAssertEqual(plays, 1)

            card.showWaiting(nil) {}
            card.layoutSubtreeIfNeeded()
            XCTAssertTrue(card.waitingBar.isHidden)
            XCTAssertFalse(card.mark.isHidden)
            XCTAssertEqual(card.convert(card.openButton.bounds, from: card.openButton), before)
            XCTAssertFalse(window.isVisible)
        }
    }

    @MainActor
    func testUpNextOffersTheWaitingVideoItself() throws {
        for after in [0, 2] {
            let chrome = BrowserChrome()
            var plays = 0
            chrome.playWaiting = { plays += 1 }
            chrome.playlist = queue(after: after)
            let size = CGSize(width: 320, height: 300)
            let library = JellyfinLibrary { _, _ in }
            let row = try XCTUnwrap(controls(of: BrowserQueue(chrome: chrome, library: library), size,
                                             until: "queue.waiting")["queue.waiting"])
            XCTAssertFalse(row.frame.isEmpty)
            row.activate?()
            XCTAssertEqual(plays, 1)
        }
    }

    @MainActor
    private func home() throws -> ContinueWatchingModel {
        let entry = try HistoryFixtures.localEntry()
        session.answer = { _ in .history(result: .welcomeShelf(privateSession: false, entries: [entry])) }
        let model = ContinueWatchingModel(session: session.link) { _, _ in }
        model.refresh()
        return model
    }

    /// The named controls of a view in a window that is never ordered in.
    @MainActor
    private func controls(of view: some View, _ size: CGSize, until id: String) -> [String: HistoryControl] {
        _ = NSApplication.shared
        var found: [String: HistoryControl] = [:]
        let host = NSHostingView(rootView: view.coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { found = $0 })
        host.sizingOptions = []
        host.frame = CGRect(origin: .zero, size: size)
        let window = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        let deadline = Date().addingTimeInterval(2)
        repeat {
            host.layoutSubtreeIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        } while (found[id]?.frame.isEmpty ?? true) && Date() < deadline
        XCTAssertFalse(window.isVisible)
        return found
    }
}
