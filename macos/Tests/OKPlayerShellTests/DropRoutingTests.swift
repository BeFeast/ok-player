import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// A Finder drag dropped anywhere over the window reaches the window's drop target,
/// with every pasteboard type a Finder drag carries.
final class DropRoutingTests: XCTestCase {
    private struct ShelfLike: View {
        var body: some View {
            VStack(spacing: 12) {
                Image(systemName: "play.rectangle")
                Text("Open a file or drop one here")
                Button("Open File") {}
                ScrollView { Text(String(repeating: "Recent item\n", count: 20)) }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    /// Hosted SwiftUI over AppKit controls, like the Welcome view over the player canvas.
    private func window(content: NSView) -> (NSWindow, FileDropView) {
        let drop = FileDropView(content: content)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: true)
        window.contentView = drop
        drop.layoutSubtreeIfNeeded()
        return (window, drop)
    }

    private func playerLikeContent() -> NSView {
        let content = NSView()
        let hosting = NSHostingView(rootView: ShelfLike())
        hosting.frame = NSRect(x: 0, y: 80, width: 640, height: 320)
        hosting.autoresizingMask = [.width, .height]
        content.addSubview(hosting)
        let button = NSButton(title: "Play", target: nil, action: nil)
        button.frame = NSRect(x: 10, y: 10, width: 80, height: 30)
        let label = NSTextField(labelWithString: "00:00")
        label.frame = NSRect(x: 100, y: 10, width: 60, height: 30)
        let time = NSTextField(string: "00:00:00")
        time.isEditable = true
        time.frame = NSRect(x: 170, y: 10, width: 90, height: 30)
        let slider = NSSlider(value: 0.3, minValue: 0, maxValue: 1, target: nil, action: nil)
        slider.frame = NSRect(x: 270, y: 10, width: 360, height: 30)
        for view in [button, label, time, slider] { content.addSubview(view) }
        return content
    }

    func testAFinderDragAnywhereOverTheContentLandsOnTheDropTarget() {
        let (window, drop) = window(content: playerLikeContent())
        let misses = DropRouting.misroutes(in: drop, target: drop)
        XCTAssertTrue(misses.isEmpty, DropRouting.describe(misses))
        let centre = drop.convert(NSPoint(x: drop.bounds.midX, y: drop.bounds.midY), to: nil)
        XCTAssertTrue(DropRouting.destination(in: drop, atWindowPoint: centre) === drop)
        withExtendedLifetime(window) {}
    }

    func testFinderDragThroughWelcomeArtworkReachesTheWindow() {
        let welcome = WelcomeFirstRun()
        let (window, drop) = window(content: welcome)
        let mark = welcome.mark
        XCTAssertFalse(mark.bounds.isEmpty)
        // Image view registrations vary with AppKit. Exercise the conflicting case on every OS.
        mark.registerForDraggedTypes([.string])
        let centre = mark.convert(NSPoint(x: mark.bounds.midX, y: mark.bounds.midY), to: nil)
        XCTAssertTrue(DropRouting.destination(in: drop, atWindowPoint: centre) === drop)
        let misses = DropRouting.misroutes(in: drop, target: drop)
        XCTAssertTrue(misses.isEmpty, DropRouting.describe(misses))
        withExtendedLifetime(window) {}
    }

    /// Negative control: a view registered for any carried type takes the drag first,
    /// including one that never registered for file URLs.
    func testAViewRegisteredForACarriedTypeTakesTheDragFirst() {
        let content = playerLikeContent()
        final class FilesToo: NSView {}
        let text = FilesToo(frame: NSRect(x: 0, y: 200, width: 200, height: 200))
        text.registerForDraggedTypes([.fileURL, .string])
        content.addSubview(text)
        final class StringsOnly: NSView {}
        let strings = StringsOnly(frame: NSRect(x: 440, y: 200, width: 200, height: 200))
        strings.registerForDraggedTypes([.string])
        content.addSubview(strings)
        let (window, drop) = window(content: content)

        let misses = DropRouting.misroutes(in: drop, target: drop)
        XCTAssertFalse(misses.isEmpty)
        let overText = text.convert(NSPoint(x: text.bounds.midX, y: text.bounds.midY), to: nil)
        XCTAssertTrue(DropRouting.destination(in: drop, atWindowPoint: overText) === text)
        let overStrings = strings.convert(NSPoint(x: strings.bounds.midX, y: strings.bounds.midY), to: nil)
        XCTAssertTrue(DropRouting.destination(in: drop, atWindowPoint: overStrings) === strings,
                      "a view that registered only for strings still takes a Finder drag")
        XCTAssertTrue(DropRouting.destination(in: drop, atWindowPoint: overStrings, carrying: [.fileURL]) === drop,
                      "a file-URL-only check would have missed it")
        withExtendedLifetime(window) {}
    }
}

/// A folder or a file reaching `PlayerApp` through a real drag pasteboard and through
/// the Open Documents event a Dock-icon drop sends.
final class FolderDeliveryTests: XCTestCase {
    private var root: URL!
    private var app: PlayerApp!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-folder-\(UUID().uuidString)")
        let show = root.appendingPathComponent("Show", isDirectory: true)
        try FileManager.default.createDirectory(at: show, withIntermediateDirectories: true)
        for name in ["Episode 1.mp4", "Episode 2.mp4"] {
            try Data([0]).write(to: show.appendingPathComponent(name))
        }
        try Data([0]).write(to: root.appendingPathComponent("control.mp4"))
        app = PlayerApp()
        app.window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: true)
        app.window.contentView = app.makeDropTarget(content: NSView())
        app.system = SystemIntegration(session: { _ in .noOp }, open: { _ in },
                                       nowPlayingCenter: RecordingNowPlayingCenter(),
                                       remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                       recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
    }

    override func tearDownWithError() throws {
        app = nil
        try? FileManager.default.removeItem(at: root)
    }

    private func resolved(_ path: String) -> String { URL(fileURLWithPath: path).resolvingSymlinksInPath().path }
    private var show: URL { root.appendingPathComponent("Show", isDirectory: true) }
    private var control: URL { root.appendingPathComponent("control.mp4") }
    private func local(_ url: URL) -> MediaSource { MediaSource(kind: .local, location: url.path) }

    @MainActor
    private func drag(_ urls: [URL]) throws -> (FileDropView, VerificationDrag) {
        let target = try XCTUnwrap(app.dropTarget)
        let centre = target.convert(NSPoint(x: target.bounds.midX, y: target.bounds.midY), to: nil)
        XCTAssertTrue(DropRouting.destination(in: target, atWindowPoint: centre) === target)
        return (target, try VerificationDrag(window: app.window, location: centre, urls: urls))
    }

    @MainActor
    func testAFolderAndAFileDraggedOntoTheWindowReachTheSession() throws {
        let session = FakeOpenSession(plan: .open(sources: [local(show)]))
        app.connectOpenRouter(session)

        let (target, folderDrag) = try drag([show])
        XCTAssertEqual(target.draggingEntered(folderDrag), .copy, "a folder drag is accepted")
        XCTAssertTrue(target.prepareForDragOperation(folderDrag))
        XCTAssertTrue(target.performDragOperation(folderDrag))
        XCTAssertEqual(session.asked.last?.map(resolved), [resolved(show.path)])
        XCTAssertEqual(session.folders.last?.map(resolved), [resolved(show.path)], "known as a folder")
        XCTAssertEqual(session.dispatched.last, Command.playlist(action: .open(sources: [local(show)])))

        session.plan = .open(sources: [local(control)])
        let (_, fileDrag) = try drag([control])
        XCTAssertEqual(target.draggingEntered(fileDrag), .copy)
        XCTAssertTrue(target.performDragOperation(fileDrag))
        XCTAssertEqual(session.dispatched.last, Command.playlist(action: .open(sources: [local(control)])))
    }

    /// Negative control: a source that offers only Move is refused and opens nothing.
    @MainActor
    func testADragThatOffersNoCopyOpensNothing() throws {
        let session = FakeOpenSession(plan: .open(sources: [local(show)]))
        app.connectOpenRouter(session)
        let (target, sender) = try drag([show])
        sender.draggingSourceOperationMask = .move
        XCTAssertEqual(target.draggingEntered(sender), [])
        XCTAssertFalse(target.prepareForDragOperation(sender))
        XCTAssertTrue(session.dispatched.isEmpty)
    }

    func testADockDropOfAFolderOpensItThroughOpenDocuments() {
        let session = FakeOpenSession(plan: .open(sources: [local(show)]))
        app.connectOpenRouter(session)
        app.application(NSApplication.shared, open: [show])
        XCTAssertEqual(session.asked.last?.map(resolved),
                       [resolved(show.path)])
        XCTAssertEqual(session.dispatched.last, Command.playlist(action: .open(sources: [local(show)])))
    }
}
