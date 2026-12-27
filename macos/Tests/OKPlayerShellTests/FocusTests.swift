import AppKit
import XCTest
@testable import OKPlayerShell

final class FocusTests: XCTestCase {
    private static let credits = Data(#"""
        {"title":"Departure","cast":[{"name":"Alex","role":"Pilot"},{"name":"Sam"}],
         "chapters":[{"name":"Boarding","startSeconds":2},{"name":"Takeoff","startSeconds":12.25}],
         "otherMovies":[]}
        """#.utf8)
    private static let related = Data(#"""
        {"title":"Departure","cast":[{"name":"Alex","role":"Pilot"},{"name":"Sam"}],
         "chapters":[],"otherMovies":[{"title":"Calling","year":2002},{"title":"Landing"}]}
        """#.utf8)
    private static let empty = Data(#"{"title":"Lights","cast":[],"chapters":[],"otherMovies":[]}"#.utf8)

    @MainActor
    func testInFocusSharesTransportAndFoldsIntoMoreForNarrowVideo() async throws {
        _ = NSApplication.shared
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("focus-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: dir.appendingPathComponent("data").path,
            configDir: dir.appendingPathComponent("config").path,
            cacheDir: dir.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
        defer { client.close() }
        let app = PlayerApp()
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 1000, height: 400))
        let window = NSWindow(contentRect: root.frame, styleMask: [.titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        app.window = window
        app.client = client
        window.contentView = app.makeDropTarget(content: root)
        let osc = app.osc
        osc.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(osc)
        NSLayoutConstraint.activate([
            osc.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            osc.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            osc.topAnchor.constraint(equalTo: root.topAnchor),
            osc.bottomAnchor.constraint(equalTo: root.bottomAnchor),
        ])
        osc.queryLayout = { client.oscLayout(width: $0, slots: $1) }
        osc.addTrailingControl(app.tracks.subtitleButton, id: "subtitles")
        osc.addTrailingControl(app.tracks.audioButton, id: "audio")
        osc.addTrailingControl(app.upNext.button, id: "chapters")
        osc.addTrailingControl(app.screenshots.button, id: "screenshot")
        let decoded = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let view) = decoded.result else { return XCTFail("Missing transport") }
        osc.query = { _ in view }
        var state = SessionSnapshot()
        state.status = .paused
        state.source = MediaSource(kind: .local, location: "reference.mov")
        app.checkedFocusSource = state.source
        app.localFocusMovie = Self.credits
        client.store.replace(with: state)
        osc.sessionChanged(state)
        osc.noteActivity()
        app.syncFocusButton()
        let button = try XCTUnwrap(app.focusButton)
        let action = #selector(PlayerApp.toggleFocus)
        XCTAssertTrue(button.superview === osc.panel)
        XCTAssertEqual(button.imagePosition, .imageOnly)
        XCTAssertEqual(button.accessibilityLabel(), "In Focus")
        XCTAssertEqual(button.toolTip, "In Focus · ⇧⌘J")
        for width: CGFloat in [1000, 676, 640, 440, 1000] {
            window.setContentSize(NSSize(width: width, height: 400))
            window.contentView?.layoutSubtreeIfNeeded()
            XCTAssertEqual(osc.bounds.width, width, accuracy: 0.5)
            let items = osc.moreMenu().items.filter { $0.action == action }
            if width == 440 {
                XCTAssertTrue(button.isHidden)
                XCTAssertEqual(items.count, 1)
                let item = try XCTUnwrap(items.first)
                XCTAssertTrue(NSApp.sendAction(action, to: item.target, from: item))
                XCTAssertTrue(app.focus.isVisible)
                app.dismissFocus()
            } else {
                XCTAssertFalse(button.isHidden)
                XCTAssertTrue(items.isEmpty)
                XCTAssertEqual(button.frame.midY, osc.fullscreenButton.frame.midY, accuracy: 0.5)
                XCTAssertTrue(osc.panel.bounds.contains(button.frame))
                let live = osc.slots.filter { !$0.view.isHidden }
                for (index, slot) in live.enumerated() {
                    for other in live.dropFirst(index + 1) {
                        XCTAssertFalse(slot.view.frame.intersects(other.view.frame), "\(width) · \(slot.id) and \(other.id)")
                    }
                }
            }
        }
        button.performClick(nil)
        await app.focus.work?.value
        XCTAssertEqual(app.focus.castCount, 2)
        app.dismissFocus()
        client.store.replace(with: SessionSnapshot())
        app.updateFocus()
        osc.layoutSubtreeIfNeeded()
        XCTAssertTrue(app.focusButton?.isHidden ?? true)
        XCTAssertFalse(osc.moreMenu().items.contains { $0.action == action })
    }

    @MainActor
    func testChapterFollowsPlaybackWithoutLoadingAgainOrSeekingUntilClicked() async throws {
        _ = NSApplication.shared
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 440, height: 280))
        let overlay = FocusOverlay()
        var requests: [Int?] = []
        var seeks: [Double] = []
        overlay.show(in: root, positionSeconds: 0, load: { index in
            requests.append(index)
            return Self.credits
        }, seek: { seeks.append($0) })
        defer { overlay.dismiss() }
        XCTAssertTrue(overlay.isVisible)
        XCTAssertTrue(overlay.loading)
        overlay.update(positionSeconds: 12.25)
        await overlay.work?.value
        root.layoutSubtreeIfNeeded()
        let panel = try XCTUnwrap(overlay.panel)
        XCTAssertTrue(root.bounds.contains(panel.frame))
        XCTAssertGreaterThan(panel.frame.width, 200)
        XCTAssertGreaterThan(panel.frame.height, 100)
        XCTAssertGreaterThanOrEqual(panel.frame.minY, 100)
        XCTAssertGreaterThan(panel.frame.minX, 160)
        XCTAssertEqual(overlay.chapter?.name, "Takeoff")
        XCTAssertTrue(seeks.isEmpty)
        overlay.restartChapter()
        overlay.update(positionSeconds: 12.249)
        XCTAssertEqual(overlay.chapter?.name, "Boarding")
        overlay.restartChapter()
        overlay.update(positionSeconds: 1)
        XCTAssertNil(overlay.chapter)
        overlay.restartChapter()
        XCTAssertEqual(seeks, [12.25, 2])
        XCTAssertEqual(requests, [nil])
    }

    @MainActor
    func testActorUsesDisplayedIndexAndBackRestoresCastWithoutARequest() async {
        _ = NSApplication.shared
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 820, height: 520))
        let overlay = FocusOverlay()
        var requests: [Int?] = []
        overlay.show(in: root, positionSeconds: 3, load: { index in
            requests.append(index)
            return index == 1 ? Self.related : Self.credits
        }, seek: { _ in XCTFail("Browsing credits must not seek") })
        defer { overlay.dismiss() }
        await overlay.work?.value
        XCTAssertEqual(overlay.castCount, 2)
        overlay.selectActor(-1)
        overlay.selectActor(2)
        XCTAssertNil(overlay.actor)
        overlay.selectActor(1)
        XCTAssertEqual(overlay.actor?.name, "Sam")
        XCTAssertNil(overlay.actor?.role)
        await overlay.work?.value
        XCTAssertEqual(overlay.otherMovies.map(\.title), ["Calling", "Landing"])
        XCTAssertEqual(overlay.otherMovies.map(\.year), [2002, nil])
        overlay.update(positionSeconds: 13)
        overlay.showCast()
        XCTAssertNil(overlay.actor)
        XCTAssertEqual(overlay.otherMovieCount, 0)
        XCTAssertEqual(overlay.chapter?.name, "Takeoff")
        overlay.selectActor(0)
        await overlay.work?.value
        XCTAssertEqual(overlay.actor?.role, "Pilot")
        XCTAssertEqual(overlay.otherMovieCount, 0)
        XCTAssertFalse(overlay.failed)
        XCTAssertEqual(requests, [nil, 1, 0])
    }

    @MainActor
    func testReplacingAnOpenMovieRejectsLateMatchesAndDismissRemovesThePanel() async throws {
        _ = NSApplication.shared
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 820, height: 520))
        let overlay = FocusOverlay()
        var pending: CheckedContinuation<Data?, Never>?
        let started = AsyncStream<Void>.makeStream()
        overlay.show(in: root, positionSeconds: 7, load: { index in
            guard index != nil else { return Self.credits }
            return await withCheckedContinuation { continuation in
                pending = continuation
                started.continuation.yield()
            }
        }, seek: { _ in XCTFail("Previous movie must not seek") })
        await overlay.work?.value
        overlay.selectActor(1)
        let previous = try XCTUnwrap(overlay.work)
        var iterator = started.stream.makeAsyncIterator()
        _ = await iterator.next()
        started.continuation.finish()
        overlay.show(in: root, positionSeconds: 0, load: { _ in Self.empty }, seek: { _ in XCTFail("No chapters") })
        XCTAssertTrue(previous.isCancelled)
        XCTAssertNil(overlay.movie)
        XCTAssertNil(overlay.actor)
        XCTAssertNil(overlay.chapter)
        XCTAssertEqual(root.subviews.count, 1)
        await overlay.work?.value
        pending?.resume(returning: Self.related)
        await previous.value
        XCTAssertEqual(overlay.movie?.title, "Lights")
        XCTAssertEqual(overlay.castCount, 0)
        XCTAssertEqual(overlay.otherMovieCount, 0)
        XCTAssertFalse(overlay.failed)
        overlay.restartChapter()
        overlay.dismiss()
        XCTAssertFalse(overlay.isVisible)
        XCTAssertTrue(root.subviews.isEmpty)
        XCTAssertNil(overlay.movie)
    }

    @MainActor
    func testPortraitsDoNotBlockNavigationAndCannotSurviveDismissal() async throws {
        _ = NSApplication.shared
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 820, height: 520))
        let overlay = FocusOverlay()
        let pixels = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 2, pixelsHigh: 2,
                                                    bitsPerSample: 8, samplesPerPixel: 3, hasAlpha: false,
                                                    isPlanar: false, colorSpaceName: .deviceRGB,
                                                    bytesPerRow: 0, bitsPerPixel: 0))
        let jpeg = try XCTUnwrap(pixels.representation(using: .jpeg, properties: [:]))
        var requested: [Int] = []
        var pending: CheckedContinuation<Data?, Never>?
        let started = AsyncStream<Void>.makeStream()
        overlay.show(in: root, positionSeconds: 5, load: { index in
            index == nil ? Self.credits : Self.related
        }, portrait: { index in
            requested.append(index)
            if index == 0 { return jpeg }
            return await withCheckedContinuation { continuation in
                pending = continuation
                started.continuation.yield()
            }
        }, seek: { _ in XCTFail("Browsing credits must not seek") })
        await overlay.work?.value
        let images = try XCTUnwrap(overlay.portraitWork)
        var iterator = started.stream.makeAsyncIterator()
        _ = await iterator.next()
        started.continuation.finish()
        XCTAssertEqual(requested, [0, 1])
        XCTAssertNotNil(overlay.portraits[0])
        XCTAssertNil(overlay.portraits[1])
        overlay.selectActor(1)
        await overlay.work?.value
        XCTAssertEqual(overlay.actor?.initials, "S")
        XCTAssertEqual(overlay.otherMovieCount, 2)
        overlay.dismiss()
        XCTAssertTrue(images.isCancelled)
        pending?.resume(returning: jpeg)
        await images.value
        XCTAssertTrue(overlay.portraits.isEmpty)
    }

    @MainActor
    func testErrorsCanBeRetriedWithoutLosingTheSelectedActor() async {
        _ = NSApplication.shared
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 820, height: 520))
        let overlay = FocusOverlay()
        var requests: [Int?] = []
        overlay.show(in: root, positionSeconds: 3, load: { index in
            requests.append(index)
            switch requests.count {
            case 1: return nil
            case 2: return Self.credits
            case 3: return Data("invalid".utf8)
            default: return Self.related
            }
        }, seek: { _ in XCTFail("Retry must not seek") })
        defer { overlay.dismiss() }
        await overlay.work?.value
        XCTAssertTrue(overlay.failed)
        overlay.retry()
        await overlay.work?.value
        XCTAssertFalse(overlay.failed)
        overlay.selectActor(1)
        await overlay.work?.value
        XCTAssertTrue(overlay.failed)
        XCTAssertEqual(overlay.actor?.name, "Sam")
        overlay.retry()
        await overlay.work?.value
        XCTAssertEqual(requests, [nil, nil, 1, 1])
        XCTAssertFalse(overlay.failed)
        XCTAssertEqual(overlay.otherMovieCount, 2)
    }
}

extension FocusTests {
    @MainActor
    func testVerifiedScenesClearOnBackwardSeekSourceReplacementAndAlternateSoundtrack() async {
        _ = NSApplication.shared
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 640, height: 420))
        let overlay = FocusOverlay()
        let verified = Data(#"{"title":"Reference","cast":[],"chapters":[],"otherMovies":[],"verifiedScenes":true}"#.utf8)
        overlay.show(in: root, positionSeconds: 32, load: { _ in verified }, seek: { _ in XCTFail() })
        defer { overlay.dismiss() }
        await overlay.work?.value
        XCTAssertEqual(overlay.scene?.visible.count, 2)
        XCTAssertNotNil(overlay.scene?.fact)
        overlay.update(positionSeconds: 30)
        XCTAssertNil(overlay.scene?.fact)
        overlay.update(positionSeconds: 35)
        XCTAssertNil(overlay.scene)
        overlay.originalAudio = true
        overlay.update(positionSeconds: 603)
        XCTAssertNotNil(overlay.scene?.music)
        overlay.originalAudio = false
        overlay.update(positionSeconds: 603)
        XCTAssertNil(overlay.scene)
        overlay.update(positionSeconds: 25)
        XCTAssertEqual(overlay.scene?.visible.count, 2)
        overlay.show(in: root, positionSeconds: 25, load: { _ in Self.credits }, seek: { _ in XCTFail() })
        await overlay.work?.value
        XCTAssertNil(overlay.scene)
        XCTAssertEqual(overlay.castCount, 2)
    }

    @MainActor
    func testThePanelFollowsWhoIsOnScreen() async throws {
        let overlay = FocusOverlay()
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 900, height: 600))
        var asked: [Double] = []
        overlay.show(in: root, positionSeconds: 5, load: { _ in Self.credits }, people: { seconds in
            asked.append(seconds)
            if seconds < 10 { return .init(visible: [], state: .preparing) }
            return .init(visible: seconds < 20 ? [1] : [], state: .ready)
        }, seek: { _ in })
        defer { overlay.dismiss() }
        overlay.update(positionSeconds: 5)
        XCTAssertNil(overlay.onScreen, "Positions mean nothing before the cast arrives")
        await overlay.work?.value
        XCTAssertEqual(overlay.onScreen?.state, .preparing)
        overlay.update(positionSeconds: 12)
        XCTAssertEqual(overlay.onScreen?.visible, [1])
        overlay.update(positionSeconds: 25)
        XCTAssertEqual(overlay.onScreen?.visible, [])
        XCTAssertEqual(asked, [5, 12, 25])
        overlay.dismiss()
        XCTAssertNil(overlay.onScreen)
    }

    /// The core may go on saying «preparing» or «offline». With the switch off neither is shown.
    @MainActor
    func testWithTheSceneSwitchOffThePanelHasOnlyTheCast() async throws {
        let film = MediaSource(kind: .url, location: "okpjellyfin://film/Jellyfin.mkv")
        let library = JellyfinLibrary { _, _ in }
        let overlay = FocusOverlay()
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 900, height: 600))
        var state = FocusOverlay.OnScreen.State.preparing
        overlay.show(in: root, positionSeconds: 5, load: { _ in Self.credits }, people: { seconds in
            library.onScreen(film, at: seconds) { _, _ in .init(visible: [1], state: state) }
        }, seek: { _ in })
        defer { overlay.dismiss() }
        await overlay.work?.value
        XCTAssertEqual(overlay.onScreen?.state, .preparing)
        library.setNamesScenes(false)
        for next in [FocusOverlay.OnScreen.State.preparing, .offline, .ready] {
            state = next
            overlay.update(positionSeconds: 5)
            XCTAssertNil(overlay.onScreen, "\(next)")
        }
        XCTAssertEqual(overlay.castCount, 2)
        library.setNamesScenes(true)
        overlay.update(positionSeconds: 5)
        XCTAssertEqual(overlay.onScreen?.visible, [1])
        XCTAssertNil(library.onScreen(MediaSource(kind: .local, location: "/m/film.mkv"), at: 5) { _, _ in
            .init(visible: [1], state: .ready)
        })
    }

    /// Nobody looks in a private session, so nothing is being found either.
    func testAPrivateSessionHasOnlyTheCast() {
        let film = MediaSource(kind: .url, location: "okpjellyfin://film/Jellyfin.mkv")
        let library = JellyfinLibrary { _, _ in }
        let ask = { library.onScreen(film, at: 5) { _, _ in .init(visible: [], state: .preparing) } }
        XCTAssertEqual(ask()?.state, .preparing)
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertNil(ask())
        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertEqual(ask()?.state, .preparing)
    }

    /// A paused film sends no ticks. The panel asks by itself until there is an answer, and not after.
    @MainActor
    func testThePanelOfAPausedFilmAsksUntilThereIsAnAnswer() async throws {
        let answers: [FocusOverlay.OnScreen?] = [.init(visible: [], state: .preparing), .init(visible: [], state: .offline),
                                                 .init(visible: [1], state: .ready), nil]
        // It ends with who is there, and also when nothing can be known.
        for last in [2, 3] {
            let overlay = FocusOverlay()
            let root = NSView(frame: NSRect(x: 0, y: 0, width: 900, height: 600))
            var asked = 0
            var held = true
            overlay.rest = { repeat { await Task.yield() } while held && !Task.isCancelled }
            overlay.show(in: root, positionSeconds: 5, load: { _ in Self.credits }, people: { _ in
                asked += 1
                return asked < 3 ? answers[asked - 1] : answers[last]
            }, seek: { _ in })
            await overlay.work?.value
            XCTAssertEqual(overlay.onScreen?.state, .preparing)
            let work = try XCTUnwrap(overlay.peopleWork)
            held = false
            for _ in 0..<1000 where overlay.peopleWork != nil { await Task.yield() }
            XCTAssertNil(overlay.peopleWork)
            if overlay.peopleWork != nil { overlay.dismiss() }
            await work.value
            XCTAssertEqual(overlay.onScreen, answers[last])
            XCTAssertEqual(asked, 3, "asked no more once it is known")
            overlay.dismiss()
        }
        // It ends with the panel too.
        let overlay = FocusOverlay()
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 900, height: 600))
        overlay.rest = { repeat { await Task.yield() } while !Task.isCancelled }
        overlay.show(in: root, positionSeconds: 5, load: { _ in Self.credits }, people: { _ in answers[0] }, seek: { _ in })
        await overlay.work?.value
        let work = try XCTUnwrap(overlay.peopleWork)
        overlay.dismiss()
        XCTAssertTrue(work.isCancelled)
        XCTAssertNil(overlay.peopleWork)
    }
}
