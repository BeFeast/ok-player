import AppKit
import XCTest
@testable import OKPlayerShell

/// Stands in for the video: the clicks that reach it, and keyboard focus, which it
/// takes like the video view.
private final class ClickTarget: NSView {
    override var acceptsFirstResponder: Bool { true }
}

/// A key view that takes focus whatever the keyboard navigation setting, where a
/// card button takes it only with keyboard navigation on.
private final class FocusableView: NSView {
    override var acceptsFirstResponder: Bool { true }
}

/// The status layer over real AppKit views, in a window that is never shown: what
/// each state draws, which clicks the card takes, what its buttons do, and the toast.
final class StatusOverlayTests: XCTestCase {
    private var window: NSWindow!
    private var root: NSView!
    private var video: ClickTarget!
    private var timer: ManualHideTimer!
    private var layer: StatusLayer!
    private var surface = StatusSurface.clear
    private var retried: [MediaSource] = []
    private var openedAnother = 0
    private var copied: [String] = []
    private var toasted: [String] = []

    override func setUp() {
        super.setUp()
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 800, height: 450)
        window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        root = NSView(frame: frame)
        window.contentView = root
        video = ClickTarget(frame: root.bounds)
        root.addSubview(video)
        timer = ManualHideTimer()
        layer = StatusLayer(timer: timer)
        layer.install(in: root, above: video)
        layer.overlay.focusReturn = video
        layer.query = { [unowned self] in self.surface }
        layer.onRetry = { [unowned self] source in self.retried.append(source) }
        layer.onOpenAnother = { [unowned self] in self.openedAnother += 1 }
        layer.copy = { [unowned self] text in self.copied.append(text) }
        layer.onToast = { [unowned self] text in self.toasted.append(text) }
        retried = []
        openedAnother = 0
        copied = []
        toasted = []
    }

    override func tearDown() {
        window.close()
        super.tearDown()
    }

    private func show(_ surface: StatusSurface) {
        self.surface = surface
        layer.refresh()
        root.layoutSubtreeIfNeeded()
    }

    /// What a click at `point` in the root view lands on (`hitTest` takes the
    /// point in the superview's coordinates).
    private func hit(at point: NSPoint) -> NSView? {
        root.hitTest(root.convert(point, to: root.superview))
    }

    private func hit(_ view: NSView) -> NSView? {
        hit(at: view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: root))
    }

    func testFailureCardReservesBothMarginsBesideTheQueue() {
        for width: CGFloat in [440, 498, 560, 700, 817] {
            XCTAssertEqual(FailureCardPlacement.layout(width: width, panelVisible: true), .below)
            XCTAssertEqual(FailureCardPlacement.layout(width: width, panelVisible: false), .centered)
        }
        for width: CGFloat in [818, 900, 1280] {
            guard case .beside(let offset) = FailureCardPlacement.layout(width: width, panelVisible: true)
            else { return XCTFail("Expected room alongside Up Next") }
            let center = width / 2 + offset
            XCTAssertGreaterThanOrEqual(center - 210, 16)
            XCTAssertLessThanOrEqual(center + 210, width - 14 - 352 - 16)
        }
    }

    func testFailureAndCurrentRowStayReachableAsWindowShrinks() throws {
        let strip = NSView()
        let bar = NSView()
        for view in [strip, bar] {
            view.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(view, positioned: .below, relativeTo: video)
            view.leadingAnchor.constraint(equalTo: root.leadingAnchor).isActive = true
            view.trailingAnchor.constraint(equalTo: root.trailingAnchor).isActive = true
        }
        NSLayoutConstraint.activate([
            strip.topAnchor.constraint(equalTo: root.topAnchor),
            strip.heightAnchor.constraint(equalToConstant: BrowserToolbar.height),
            bar.topAnchor.constraint(equalTo: root.bottomAnchor, constant: -118),
            bar.heightAnchor.constraint(equalToConstant: 104),
        ])
        let controller = UpNextController()
        controller.install(in: root, below: strip, above: bar)
        let panel = controller.panel
        var queue = upNextView(upNextPlaylist((0..<20).map { "Film \($0)" }, current: 12))
        queue.rows[12].unavailableReason = "Jellyfin server unavailable"
        panel.show(queue)
        panel.select(.upNext)
        controller.registryCommandRan()
        let overlay = layer.overlay
        overlay.queuePanel = panel
        var failure = StatusTests.card
        failure.source = MediaSource(kind: .url, location: "https://example.org/film")
        failure.message = "The Jellyfin server is unavailable. You can retry or choose another."
        failure.detail = "Server unavailable"
        show(.failed(card: failure))
        let table = panel.tableView
        let scroll = try XCTUnwrap(table.enclosingScrollView)
        func checkRow() {
            let seen = scroll.documentVisibleRect
            let row = table.rect(ofRow: 12)
            XCTAssertGreaterThanOrEqual(row.minY, seen.minY - 1)
            XCTAssertLessThanOrEqual(row.maxY, seen.maxY + 1)
        }
        for (width, height) in [(900, 600), (700, 500), (560, 420), (440, 360), (498, 280), (440, 280)] {
            window.setContentSize(NSSize(width: CGFloat(width), height: CGFloat(height)))
            root.layoutSubtreeIfNeeded()
            XCTAssertEqual(root.bounds.height, CGFloat(height), accuracy: 1)
            let card = overlay.cardPanel.frame
            XCTAssertTrue(overlay.bounds.contains(card))
            XCTAssertFalse(card.intersects(overlay.convert(panel.bounds, from: panel)))
            checkRow()
            for button in [overlay.closeButton] + overlay.buttons.map({ $0.button }) {
                XCTAssertTrue(hit(button) === button, "Unreachable action at \(width) × \(height)")
            }
        }
        show(.clear)
        checkRow()
        controller.hide()
        overlay.queuePanel = nil
        show(.failed(card: failure))
        XCTAssertEqual(overlay.cardPanel.frame.midX, overlay.bounds.midX, accuracy: 1)
    }

    /// The Music page takes the panel out of the video's view. `onVisibilityChange` and the order of
    /// `hide` and `useMusicLayout` are those of `PlayerApp`.
    func testTheCardIsInTheMiddleAgainAfterTheMusicPageTookThePanel() {
        let bar = NSView()
        bar.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(bar, positioned: .below, relativeTo: video)
        NSLayoutConstraint.activate([
            bar.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            bar.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            bar.topAnchor.constraint(equalTo: root.bottomAnchor, constant: -118),
            bar.heightAnchor.constraint(equalToConstant: 104),
        ])
        let controller = UpNextController()
        controller.install(in: root, above: bar)
        let panel = controller.panel
        let overlay = layer.overlay
        var musicActive = false
        controller.onVisibilityChange = { overlay.queuePanel = $0 && !musicActive ? panel : nil }
        panel.show(upNextView(upNextPlaylist(["a.mkv", "b.mkv"], current: 0)))
        panel.select(.upNext)
        window.setContentSize(NSSize(width: 560, height: 420))
        func constraintsBetweenCardAndPanel() -> Int {
            func all(_ view: NSView) -> [NSLayoutConstraint] { view.constraints + view.subviews.flatMap(all) }
            return all(root).filter { item in
                let ends = [item.firstItem, item.secondItem]
                return ends.contains { $0 === panel } && ends.contains { $0 === overlay.cardPanel }
            }.count
        }
        func checkCentered(_ step: String) {
            root.layoutSubtreeIfNeeded()
            XCTAssertNil(overlay.queuePanel, step)
            XCTAssertEqual(overlay.cardPanel.frame.midX, overlay.bounds.midX, accuracy: 1, step)
            XCTAssertEqual(overlay.cardPanel.frame.midY, centeredY, accuracy: 1, step)
            XCTAssertEqual(constraintsBetweenCardAndPanel(), 0, step)
            XCTAssertFalse(panel.constraints.contains { $0.firstAttribute == .height && $0.constant == 140 }, step)
        }
        show(.failed(card: StatusTests.card))
        root.layoutSubtreeIfNeeded()
        let centeredY = overlay.cardPanel.frame.midY
        checkCentered("before the panel")

        controller.registryCommandRan()
        XCTAssertTrue(controller.isShown)
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(constraintsBetweenCardAndPanel(), 1)
        XCTAssertFalse(overlay.cardPanel.frame.intersects(overlay.convert(panel.bounds, from: panel)))

        let music = MusicView()
        music.isHidden = false
        music.frame = root.bounds
        root.addSubview(music)
        musicActive = true
        controller.hide()
        controller.useMusicLayout(music.queueHost)
        checkCentered("music open")
        controller.registryCommandRan()
        XCTAssertTrue(controller.isShown)
        checkCentered("the panel of the music page")

        musicActive = false
        controller.hide()
        controller.useMusicLayout(nil)
        music.removeFromSuperview()
        checkCentered("music closed")

        controller.registryCommandRan()
        XCTAssertTrue(controller.isShown)
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(constraintsBetweenCardAndPanel(), 1, "the panel over the video again")
        XCTAssertFalse(overlay.cardPanel.frame.intersects(overlay.convert(panel.bounds, from: panel)))
    }

    func testLongLocalPathUsesAvailableWidthAndWrapsInsteadOfElidingTheMiddle() {
        var failure = StatusTests.card
        let path = "/Movies/" + String(repeating: "sample-folder/", count: 9) + "episode.ts"
        failure.source.location = path
        failure.detail = "Unavailable\nPath: " + path + "\nReason: unsupported"
        show(.failed(card: failure))
        let overlay = layer.overlay
        XCTAssertGreaterThan(overlay.cardPanel.bounds.width, 440)
        XCTAssertTrue(overlay.sourceLabel.isSelectable)
        XCTAssertTrue(overlay.sourceLabel.stringValue.contains(path))
        XCTAssertGreaterThan(overlay.sourceLabel.bounds.height, 20)
        XCTAssertNotEqual(overlay.sourceLabel.lineBreakMode, .byTruncatingMiddle)
        XCTAssertTrue(root.bounds.contains(overlay.cardPanel.convert(overlay.cardPanel.bounds, to: root)))
    }

    @MainActor
    func testLocalFailuresWithSameFilenameOnlyCopyTheCurrentFullPath() async throws {
        let files = FileManager.default
        let directory = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let profile = directory.appendingPathComponent("config")
        try files.createDirectory(at: profile, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: directory) }
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: directory.appendingPathComponent("data").path, configDir: profile.path,
            cacheDir: directory.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        let client = try SessionClient(config: config)
        defer { client.close() }
        let status = try XCTUnwrap(layer)
        status.query = { [weak client] in
            guard case .statusSurface(let surface)? = client?.query(.statusSurface) else { return nil }
            return surface
        }
        @MainActor
        func openMissing(in folder: String) async -> String {
            let file = directory.appendingPathComponent(folder).appendingPathComponent("Missing #1.mkv")
            let source = MediaSource(kind: .local, location: file.path)
            let failed = expectation(description: "libmpv reported the missing file in \(folder)")
            var observed = false
            client.onBatch = { _ in
                guard !observed, case .failed(let card)? = status.query?(), card.source == source else { return }
                observed = true
                failed.fulfill()
            }
            defer { client.onBatch = nil }
            client.dispatch(.open(source: source))
            await fulfillment(of: [failed], timeout: 5)
            return file.path
        }

        let first = await openMissing(in: "First cut")
        status.refresh()
        let overlay = status.overlay
        XCTAssertEqual(overlay.sourceLabel.stringValue, first)
        XCTAssertEqual(overlay.sourceLabel.toolTip, first)
        let oldCopy = try XCTUnwrap(overlay.button(for: .copyDetails))

        // Hold the second batch back from the UI until after the old click.
        let second = await openMissing(in: "Second cut")
        oldCopy.performClick(nil)
        XCTAssertTrue(copied.isEmpty)
        XCTAssertEqual(overlay.messageLabel.stringValue, "Playback changed. No action was taken.")
        status.refresh()
        XCTAssertEqual(overlay.sourceLabel.stringValue, second)
        XCTAssertEqual(overlay.sourceLabel.toolTip, second)
        try XCTUnwrap(overlay.button(for: .copyDetails)).performClick(nil)
        XCTAssertEqual(copied.count, 1)
        let details = try XCTUnwrap(copied.last)
        XCTAssertTrue(details.contains("Path: " + second))
        XCTAssertFalse(details.contains(first))
    }

    func testLocalFailureDoesNotResizeTheWindowOrPreventTheNextVideoFit() {
        // Model the priority at which AppKit holds a window to the fitted video size.
        let container = NSView(frame: root.bounds)
        let overlay = StatusOverlay()
        overlay.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(overlay)
        let width = overlay.widthAnchor.constraint(equalToConstant: 800)
        let height = overlay.heightAnchor.constraint(equalToConstant: 450)
        width.priority = .windowSizeStayPut
        height.priority = .windowSizeStayPut
        NSLayoutConstraint.activate([
            overlay.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            overlay.topAnchor.constraint(equalTo: container.topAnchor),
            width, height,
        ])

        overlay.show(.failure(StatusTests.card))
        container.layoutSubtreeIfNeeded()
        XCTAssertEqual(overlay.cardPanel.frame.width, 680, accuracy: 0.5)

        overlay.show(.progress("Opening film.mkv"))
        width.constant = 640
        height.constant = 360
        container.layoutSubtreeIfNeeded()
        XCTAssertEqual(overlay.frame.size, NSSize(width: 640, height: 360))
        overlay.show(.clear)
        container.layoutSubtreeIfNeeded()
        XCTAssertEqual(overlay.frame.size, NSSize(width: 640, height: 360))

        overlay.show(.failure(StatusTests.card))
        container.layoutSubtreeIfNeeded()
        XCTAssertEqual(overlay.frame.size, NSSize(width: 640, height: 360))
        XCTAssertEqual(overlay.cardPanel.frame.width, 608, accuracy: 0.5)
    }

    func testFailedLocalFileActionsUseExactSourceAndNeverOfferFinderForURLs() {
        var revealed: MediaSource?
        var forgotten: MediaSource?
        var closed: MediaSource?
        let overlay = layer.overlay
        overlay.onReveal = { revealed = $0; return "File unavailable" }
        overlay.onForget = { forgotten = $0; return nil }
        overlay.onClose = { closed = $0; return nil }
        show(.failed(card: StatusTests.card))
        XCTAssertTrue(hit(overlay.revealButton) === overlay.revealButton)
        overlay.revealButton.performClick(nil)
        XCTAssertEqual(revealed, StatusTests.card.source)
        XCTAssertEqual(overlay.messageLabel.stringValue, "File unavailable")
        overlay.forgetButton.performClick(nil)
        XCTAssertEqual(forgotten, StatusTests.card.source)
        overlay.closeButton.performClick(nil)
        XCTAssertEqual(closed, StatusTests.card.source)
        for (address, label) in [
            ("https://media.example.org/clip?secret=value", "Source: Network stream"),
            ("okpjellyfin://fixture/ticket", "Source: Jellyfin"),
        ] {
            var online = StatusTests.card
            online.source = MediaSource(kind: .url, location: address)
            online.detail = "OK Player could not open the stream.\n\(label)\nReason: libmpv error -13"
            show(.failed(card: online))
            XCTAssertNil(overlay.revealButton.superview)
            XCTAssertNil(overlay.forgetButton.superview)
            XCTAssertEqual(overlay.sourceLabel.stringValue, label)
            XCTAssertEqual(overlay.sourceLabel.toolTip, label)
            overlay.button(for: .copyDetails)?.performClick(nil)
            XCTAssertEqual(copied.last, online.detail)
            overlay.button(for: .retry)?.performClick(nil)
            XCTAssertEqual(retried.last, online.source)
        }
    }

    func testFileActionsAndCloseRemainClickableWithoutSessionActions() {
        var card = StatusTests.card
        card.actions = []
        show(.failed(card: card))
        let overlay = layer.overlay
        for button in [overlay.revealButton, overlay.forgetButton, overlay.closeButton] {
            XCTAssertTrue(hit(button) === button, button.title)
        }

        card.source = MediaSource(kind: .url, location: "https://media.example.org/clip")
        card.detail = "Could not open the URL."
        show(.failed(card: card))
        XCTAssertTrue(hit(overlay.closeButton) === overlay.closeButton)
        XCTAssertTrue(overlay.buttonRow.isHidden)
        XCTAssertNil(overlay.revealButton.superview)
        XCTAssertNil(overlay.forgetButton.superview)

        layer.showShellFailure("The playback engine stopped")
        XCTAssertTrue(overlay.closeButton.isHidden)
        XCTAssertTrue(overlay.buttonRow.isHidden)
    }

    func testStaleFailureReportsInactionUntilTheNextSessionUpdate() {
        let overlay = layer.overlay
        var handled: [MediaSource] = []
        overlay.onReveal = { handled.append($0); return nil }
        overlay.onForget = { handled.append($0); return nil }
        overlay.onClose = { handled.append($0); return nil }
        show(.failed(card: StatusTests.card))
        var next = StatusTests.card
        next.source.location = "/Movies/next.mkv"
        next.message = "Missing codec"
        // The session has moved on but the event batch has not reached AppKit.
        surface = .failed(card: next)
        for button in [overlay.revealButton, overlay.forgetButton, overlay.closeButton] {
            button.performClick(nil)
            XCTAssertEqual(overlay.messageLabel.stringValue, "Playback changed. No action was taken.")
        }
        XCTAssertTrue(handled.isEmpty)
        for (_, button) in overlay.buttons { button.performClick(nil) }
        XCTAssertTrue(copied.isEmpty)
        XCTAssertTrue(retried.isEmpty)
        XCTAssertEqual(openedAnother, 0)
        layer.refresh()
        XCTAssertEqual(overlay.messageLabel.stringValue, next.message)
        overlay.forgetButton.performClick(nil)
        XCTAssertEqual(handled, [next.source])
    }

    func testDelayedRefreshAfterNewOpenLeavesClipboardUntouchedOnStaleFailureCard() throws {
        let overlay = layer.overlay
        let streamAddress = "https://media.example.org/private/video?token=secret123"
        let streamCard = FailureCard(
            kind: .signInRequired,
            title: "Sign-in required",
            message: "This site only plays this link for a signed-in account.",
            detail: "OK Player could not open the stream.\nSource: Network stream\nReason: This site only plays this link for a signed-in account.",
            source: MediaSource(kind: .url, location: streamAddress),
            actions: [
                FailureActionView(action: .retry, label: "Retry"),
                FailureActionView(action: .openAnother, label: "Open another"),
                FailureActionView(action: .copyDetails, label: "Copy details"),
            ]
        )
        show(.failed(card: streamCard))

        // While the failure card is current, Copy details shares the sanitized diagnosis
        // and Retry still targets the original network address.
        let copyButton = try XCTUnwrap(overlay.button(for: .copyDetails))
        copyButton.performClick(nil)
        XCTAssertEqual(copied, [streamCard.detail])
        XCTAssertFalse(try XCTUnwrap(copied.last).contains(streamAddress))
        XCTAssertFalse(try XCTUnwrap(copied.last).contains("secret123"))
        try XCTUnwrap(overlay.button(for: .retry)).performClick(nil)
        XCTAssertEqual(retried, [streamCard.source])

        // A new open advances the session before AppKit refreshes the overlay.
        copied.removeAll()
        retried.removeAll()
        surface = .loading(label: "Opening next-clip.mkv")
        copyButton.performClick(nil)
        try XCTUnwrap(overlay.button(for: .retry)).performClick(nil)
        XCTAssertTrue(copied.isEmpty)
        XCTAssertTrue(retried.isEmpty)
        XCTAssertEqual(overlay.messageLabel.stringValue, "Playback changed. No action was taken.")

        // Same when the new source is already playing (surface is clear) before refresh.
        surface = .clear
        copyButton.performClick(nil)
        XCTAssertTrue(copied.isEmpty)

        layer.refresh()
        XCTAssertTrue(overlay.cardPanel.isHidden)
    }

    func testClicksFromReplacedButtonsCannotActOnTheNextFailure() throws {
        let overlay = layer.overlay
        var handled: [MediaSource] = []
        overlay.onReveal = { handled.append($0); return nil }
        overlay.onForget = { handled.append($0); return nil }
        overlay.onClose = { handled.append($0); return nil }
        show(.failed(card: StatusTests.card))
        let previous = [overlay.revealButton, overlay.forgetButton, overlay.closeButton,
                        try XCTUnwrap(overlay.button(for: .retry))]
        var next = StatusTests.card
        next.source.location = "/Movies/next.mkv"
        show(.failed(card: next))
        for button in previous { button.performClick(nil) }
        XCTAssertTrue(handled.isEmpty)
        XCTAssertTrue(retried.isEmpty)
        XCTAssertEqual(overlay.messageLabel.stringValue, next.message)
        overlay.closeButton.performClick(nil)
        XCTAssertEqual(handled, [next.source])
    }

    func testAFailureShowsTheSessionsCardWithItsButtonsInOrderAndTakesItsClicksOnly() throws {
        show(.failed(card: StatusTests.card))
        let overlay = layer.overlay
        XCTAssertFalse(overlay.cardPanel.isHidden)
        XCTAssertTrue(overlay.progressPanel.isHidden)
        XCTAssertEqual(overlay.titleLabel.stringValue, "Playback failed")
        XCTAssertEqual(overlay.messageLabel.stringValue, "OK Player could not open this source.")
        XCTAssertEqual(overlay.buttons.map { $0.action }, [.retry, .openAnother, .copyDetails])
        XCTAssertEqual(overlay.buttons.map { $0.button.title }, ["Retry", "Open another", "Copy details"])
        // A click on the card stays on the card; anywhere else it reaches the video.
        let retry = try XCTUnwrap(overlay.button(for: .retry))
        XCTAssertTrue(hit(retry) === retry)
        XCTAssertTrue(hit(at: NSPoint(x: 10, y: 10)) === video)
    }

    func testRecoveryActionsStayAboveTheTransportAtMinimumSize() throws {
        window.setContentSize(NSSize(width: 440, height: 252))
        show(.failed(card: StatusTests.card))
        let overlay = layer.overlay
        let card = overlay.cardPanel.convert(overlay.cardPanel.bounds, to: root)
        XCTAssertTrue(root.bounds.contains(card))
        XCTAssertGreaterThanOrEqual(card.minY, 98)
        let heading = overlay.titleLabel.convert(overlay.titleLabel.bounds, to: root)
        let symbol = overlay.iconView.convert(overlay.iconView.bounds, to: root)
        XCTAssertLessThan(symbol.maxX, heading.minX)
        for (_, action) in overlay.buttons { XCTAssertTrue(hit(action) === action) }
        let copy = try XCTUnwrap(overlay.button(for: .copyDetails))
        XCTAssertEqual(copy.accessibilityLabel(), "Copy details")
        XCTAssertNotNil(copy.image)
    }

    func testTheCardsButtonsRetryItsSourceOpenAnotherAndCopyItsDetails() throws {
        show(.failed(card: StatusTests.card))
        let overlay = layer.overlay
        try XCTUnwrap(overlay.button(for: .retry)).performClick(nil)
        XCTAssertEqual(retried, [StatusTests.card.source])
        try XCTUnwrap(overlay.button(for: .openAnother)).performClick(nil)
        XCTAssertEqual(openedAnother, 1)
        try XCTUnwrap(overlay.button(for: .copyDetails)).performClick(nil)
        XCTAssertEqual(copied, [StatusTests.card.detail])
        XCTAssertEqual(overlay.button(for: .copyDetails)?.title, "Copied")
        XCTAssertTrue(layer.toastView.isHidden)
    }

    func testLoadingAndBufferingShowASpinnerThatClicksPassThrough() {
        show(.loading(label: "Opening film.mkv"))
        let overlay = layer.overlay
        XCTAssertFalse(overlay.progressPanel.isHidden)
        XCTAssertTrue(overlay.cardPanel.isHidden)
        XCTAssertEqual(overlay.progressLabel.stringValue, "Opening film.mkv")
        XCTAssertTrue(hit(overlay.progressPanel) === video, "a double click on the video still reaches it")
        show(.buffering(percent: 45, label: "Buffering 45%"))
        XCTAssertEqual(overlay.progressLabel.stringValue, "Buffering 45%")
        show(.clear)
        XCTAssertTrue(overlay.progressPanel.isHidden)
        XCTAssertTrue(overlay.cardPanel.isHidden)
        XCTAssertEqual(layer.display, .clear)
    }

    func testUrlOpeningShowsRecoveryAndCancelsTheDisplayedRequest() {
        var cancelled: [UInt64] = []
        layer.onCancelUrlOpen = { cancelled.append($0) }
        let progress = UrlOpenProgress(
            requestId: 42, step: .resolve(access: .alternativeClients),
            attempt: 2, maxAttempts: 4, startedAtUnixMs: 1000)
        var view = UrlOpenView(
            progress: progress, label: "YouTube asked for verification — trying another way (attempt 2 of 4)…",
            elapsedSeconds: 0, highlight: false, title: nil, thumbnailUrl: nil, cancelLabel: "Cancel")
        show(.urlOpening(view: view))
        let overlay = layer.overlay
        XCTAssertEqual(overlay.progressLabel.stringValue, view.label)
        XCTAssertEqual(overlay.elapsedLabel.stringValue, "0 s")
        XCTAssertTrue(overlay.progressTitle.isHidden)
        XCTAssertEqual(overlay.progressLabel.textColor?.cgColor, PaletteRole.text.color.cgColor)

        view.title = "Video title"
        view.elapsedSeconds = 4
        view.highlight = true
        show(.urlOpening(view: view))
        XCTAssertEqual(overlay.elapsedLabel.stringValue, "4 s")
        XCTAssertEqual(overlay.progressTitle.stringValue, "Video title")
        XCTAssertFalse(overlay.progressTitle.isHidden)
        XCTAssertEqual(overlay.progressLabel.textColor?.cgColor, PaletteRole.warning.color.cgColor)
        XCTAssertTrue(hit(overlay.cancelButton) === overlay.cancelButton)
        overlay.cancelButton.performClick(nil)
        XCTAssertEqual(cancelled, [42])
        show(.clear)
        XCTAssertTrue(overlay.cancelButton.isHidden)
    }

    func testAShellFailureShowsACardWithoutActionsOverAnySurface() {
        show(.loading(label: "Opening film.mkv"))
        layer.showShellFailure("The playback engine stopped")
        let overlay = layer.overlay
        XCTAssertFalse(overlay.cardPanel.isHidden)
        XCTAssertEqual(overlay.titleLabel.stringValue, StatusRules.shellFailureTitle)
        XCTAssertEqual(overlay.messageLabel.stringValue, "The playback engine stopped")
        XCTAssertTrue(overlay.buttons.isEmpty)
        // Later surfaces, opens and failures do not replace it.
        show(.clear)
        layer.opened(.accepted(requestId: 7))
        XCTAssertFalse(layer.showShellFailure("Video rendering failed", clearsOnOpen: true))
        XCTAssertEqual(layer.display, .shellFailure("The playback engine stopped"))
    }

    func testARendererFailureStaysUntilTheNextAcceptedOpenThenTheSessionsSurfaceShows() {
        show(.loading(label: "Opening film.mkv"))
        XCTAssertTrue(layer.showShellFailure("Video rendering failed", clearsOnOpen: true))
        let overlay = layer.overlay
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(layer.display, .shellFailure("Video rendering failed"))
        XCTAssertTrue(overlay.buttons.isEmpty)
        let cardCenter = overlay.cardPanel.convert(
            NSPoint(x: overlay.cardPanel.bounds.midX, y: overlay.cardPanel.bounds.midY), to: root)
        // Playback goes on under it until an open.
        show(.clear)
        XCTAssertEqual(layer.display, .shellFailure("Video rendering failed"))
        // An open the session rejects leaves it and toasts the reason.
        layer.opened(.rejected(reason: .unavailable, message: "The engine is not available"))
        XCTAssertEqual(layer.display, .shellFailure("Video rendering failed"))
        XCTAssertEqual(toasted, ["The engine is not available"])
        // The next accepted open shows the session's surface for the new source.
        surface = .loading(label: "Opening next.mkv")
        layer.opened(.accepted(requestId: 8))
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(layer.display, .progress("Opening next.mkv"))
        XCTAssertTrue(overlay.cardPanel.isHidden)
        XCTAssertTrue(hit(at: cardCenter) === video, "clicks on the video reach it again")
        show(.failed(card: StatusTests.card))
        XCTAssertEqual(layer.display, .failure(StatusTests.card))
        // An engine that quits after a renderer failure stays for good.
        XCTAssertTrue(layer.showShellFailure("Video rendering failed", clearsOnOpen: true))
        XCTAssertTrue(layer.showShellFailure("The playback engine stopped"))
        layer.opened(.accepted(requestId: 9))
        XCTAssertEqual(layer.display, .shellFailure("The playback engine stopped"))
    }

    /// Puts keyboard focus on the card: on its Retry button when the host has
    /// keyboard navigation on, else on a key view placed in the card.
    private func focusTheCard() throws -> NSView {
        let overlay = layer.overlay
        let retry = try XCTUnwrap(overlay.button(for: .retry))
        if window.makeFirstResponder(retry) { return retry }
        let inCard = FocusableView(frame: NSRect(x: 0, y: 0, width: 4, height: 4))
        overlay.cardPanel.addSubview(inCard)
        XCTAssertTrue(window.makeFirstResponder(inCard))
        return inCard
    }

    func testFocusOnTheCardGoesBackToTheVideoWhenTheCardHidesOrItsButtonsChange() throws {
        show(.failed(card: StatusTests.card))
        let holder = try focusTheCard()
        XCTAssertTrue(window.firstResponder === holder)
        // Retry or Open another moves the card on to loading, which hides it.
        show(.loading(label: "Opening film.mkv"))
        XCTAssertTrue(window.firstResponder === video, "Space would not reach the video")
        // A second failure's card replaces the buttons.
        show(.failed(card: StatusTests.card))
        _ = try focusTheCard()
        var next = StatusTests.card
        next.kind = .missingCodec
        next.title = "Missing codec"
        show(.failed(card: next))
        XCTAssertTrue(window.firstResponder === video)
        // Focus outside the card stays where it is.
        let elsewhere = FocusableView(frame: NSRect(x: 0, y: 0, width: 4, height: 4))
        root.addSubview(elsewhere)
        XCTAssertTrue(window.makeFirstResponder(elsewhere))
        show(.clear)
        XCTAssertTrue(window.firstResponder === elsewhere)
    }

    func testABatchsNoticesShowAsAToastNearTheTopThatTakesNoClicks() {
        layer.sessionChanged(EventBatch(schemaVersion: 1, events: [
            .notice(text: "Volume 95%"),
            .error(kind: .loadFailed, message: "loading failed", requestId: nil),
            .notice(text: "Volume 90%"),
        ]))
        root.layoutSubtreeIfNeeded()
        let toast = layer.toastView
        XCTAssertEqual(toasted, ["Volume 95%", "Volume 90%"])
        XCTAssertFalse(toast.isHidden)
        XCTAssertEqual(toast.label.stringValue, "Volume 90%")
        XCTAssertGreaterThan(toast.convert(toast.bounds, to: root).minY, root.bounds.midY, "clear of captions")
        XCTAssertTrue(hit(toast) === video)
        timer.elapse()
        XCTAssertTrue(toast.isHidden)
        // Any part of the shell can show one the same way.
        layer.show(toast: "Speed 1.25×")
        XCTAssertEqual(toast.label.stringValue, "Speed 1.25×")
    }

    func testANoticeOfTheStartOutlivesTheFileThePlayerWasStartedWith() {
        let notice = "Your settings file is damaged. It is kept; using defaults"
        layer.show(startNotice: notice)
        layer.opened(.accepted(requestId: 1))
        XCTAssertEqual(layer.toast.text, notice)

        // It has been up for its full time, so no later open brings it back.
        timer.elapse()
        XCTAssertNil(layer.toast.text)
        layer.opened(.accepted(requestId: 2))
        XCTAssertNil(layer.toast.text)

        // Any other toast still goes when something opens.
        layer.show(toast: "Speed 1.25×")
        layer.opened(.accepted(requestId: 3))
        XCTAssertNil(layer.toast.text)
    }
}
