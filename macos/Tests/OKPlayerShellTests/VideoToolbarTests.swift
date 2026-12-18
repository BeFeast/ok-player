import AppKit
import XCTest
@testable import OKPlayerShell

final class VideoToolbarTests: XCTestCase {
    /// Contrast and detail cross the entire toolbar, including the text.
    private final class Scene: NSView {
        var bright = false { didSet { needsDisplay = true } }

        override func draw(_ dirtyRect: NSRect) {
            let base = bright ? NSColor.white : .black
            let tint = bright ? NSColor.systemYellow : NSColor.systemIndigo
            NSGradient(starting: base, ending: base.blended(withFraction: 0.38, of: tint) ?? base)?
                .draw(in: bounds, angle: -10)
            (bright ? NSColor.systemBlue : .white).withAlphaComponent(0.23).setStroke()
            for x in stride(from: -bounds.height, to: bounds.width, by: 61) {
                let stripe = NSBezierPath()
                stripe.move(to: NSPoint(x: x, y: 0))
                stripe.line(to: NSPoint(x: x + bounds.height, y: bounds.maxY))
                stripe.lineWidth = 12
                stripe.stroke()
            }
        }
    }

    @MainActor
    func testOnlyTheVideoBackdropBlendsAndTheSourceMenuStaysOpaque() throws {
        _ = NSApplication.shared
        let rect = NSRect(x: 0, y: 0, width: 1120, height: 150)
        let window = NSWindow(contentRect: rect, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = NSView(frame: rect)
        window.contentView = root
        let scene = Scene(frame: rect)
        root.addSubview(scene)
        let music = try JSONDecoder().decode(JellyfinNode.self, from: Data(
            #"{"id":"a","title":"Music","kind":"CollectionFolder","collection":"music","folder":true}"#.utf8))
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [music]))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.connect(password: "fixture")
        let layout = BrowserLayout()
        layout.chrome.library = library
        layout.chrome.selected = nil
        layout.chrome.playing = true
        layout.install(in: root, video: scene, full: [])
        let tabs = try XCTUnwrap(layout.tabs)

        func settle() {
            let limit = Date().addingTimeInterval(0.12)
            repeat {
                root.layoutSubtreeIfNeeded()
                root.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < limit
        }
        func descendants(_ view: NSView) -> [NSView] {
            [view] + view.subviews.flatMap { descendants($0) }
        }
        func blur() -> NSVisualEffectView? {
            descendants(tabs).compactMap { $0 as? NSVisualEffectView }
                .first { $0.material == .headerView && !$0.isHiddenOrHasHiddenAncestor }
        }
        let workspace = NSWorkspace.shared
        let solid = workspace.accessibilityDisplayShouldReduceTransparency
            || workspace.accessibilityDisplayShouldIncreaseContrast
        XCTAssertEqual(layout.chrome.shortcutRoots(.music).count, 1)
        for appearance in [NSAppearance.Name.darkAqua, .aqua] {
            window.appearance = NSAppearance(named: appearance)
            for bright in [true, false] {
                scene.bright = bright
                settle()
                let theme = appearance == .darkAqua ? "dark" : "light"
                try capture(root, name: "toolbar-\(theme)-\(bright ? "bright" : "dim")")
                XCTAssertEqual(tabs.alphaValue, 1)
                let button = try XCTUnwrap(descendants(tabs).compactMap { $0 as? BrowserSourceButton }.first)
                XCTAssertEqual(button.item(at: 0)?.title, "Browse")
                XCTAssertEqual(button.alphaValue, 1)
                XCTAssertEqual(button.accessibilityLabel(), "Switch source")
                if solid {
                    XCTAssertNil(blur())
                } else {
                    XCTAssertNotNil(blur())
                    if let effect = blur() {
                        XCTAssertEqual(effect.blendingMode, .withinWindow)
                        XCTAssertEqual(effect.state, .active)
                        XCTAssertGreaterThan(effect.alphaValue, 0)
                        XCTAssertLessThan(effect.alphaValue, 0.5)
                        XCTAssertEqual(effect.bounds.width, tabs.bounds.width, accuracy: 1)
                        XCTAssertEqual(effect.bounds.height, tabs.bounds.height, accuracy: 1)
                        XCTAssertFalse(button.isDescendant(of: effect))
                    }
                }
            }
        }
        layout.chrome.selected = .home
        settle()
        XCTAssertNil(blur())
        XCTAssertFalse(window.isVisible)
    }

    @MainActor
    private func capture(_ root: NSView, name: String) throws {
        guard let path = ProcessInfo.processInfo.environment["OKP_TOP_EVIDENCE"], !path.isEmpty else { return }
        XCTAssertEqual(root.window?.isVisible, false)
        let bitmap = try XCTUnwrap(root.bitmapImageRepForCachingDisplay(in: root.bounds))
        root.effectiveAppearance.performAsCurrentDrawingAppearance { root.cacheDisplay(in: root.bounds, to: bitmap) }
        let directory = URL(fileURLWithPath: path, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
            .write(to: directory.appendingPathComponent(name + ".png"), options: .atomic)
    }
}
