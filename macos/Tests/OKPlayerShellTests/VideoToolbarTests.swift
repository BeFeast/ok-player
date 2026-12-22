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
    func testTheRowDarkensAnyFrameAndLeavesTheRestAlone() throws {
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
        func luminance(y: CGFloat) throws -> CGFloat {
            let bitmap = try XCTUnwrap(root.bitmapImageRepForCachingDisplay(in: root.bounds))
            root.cacheDisplay(in: root.bounds, to: bitmap)
            let scale = CGFloat(bitmap.pixelsWide) / root.bounds.width
            let color = try XCTUnwrap(bitmap.colorAt(x: Int(700 * scale), y: Int(y * scale))?.usingColorSpace(.sRGB))
            return 0.2126 * color.redComponent + 0.7152 * color.greenComponent + 0.0722 * color.blueComponent
        }
        scene.bright = true
        for appearance in [NSAppearance.Name.darkAqua, .aqua] {
            window.appearance = NSAppearance(named: appearance)
            settle()
            try capture(root, name: "row-\(appearance == .darkAqua ? "dark" : "light")")
            XCTAssertLessThan(try luminance(y: 14), 0.5)
            XCTAssertGreaterThan(try luminance(y: 120), 0.5)
        }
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
