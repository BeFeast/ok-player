import AppKit
import ScreenCaptureKit
import SwiftUI

/// Diagnostic only, never merged: what the WindowServer shows for Home on this
/// macOS next to what `cacheDisplay` returns, and which part makes them differ.
@MainActor
extension VerifyRun {
    func probeHome(_ name: String, root: NSView) async {
        await probe("\(name)-0-as-is", root: root)
        guard name == "welcome-before-playback" else { return }
        let shelf = app.history.shelfView
        var tree = ""
        describe(shelf, depth: 0, into: &tree)
        try? tree.write(to: options.output.appendingPathComponent("probe-tree.txt"), atomically: true, encoding: .utf8)

        func scrolls(_ view: NSView) -> [NSScrollView] {
            (view as? NSScrollView).map { [$0] } ?? view.subviews.flatMap(scrolls)
        }
        func surfaces(_ view: NSView) -> [NSView] {
            (view is WindowDragArea.Surface ? [view] : []) + view.subviews.flatMap(surfaces)
        }
        if let scroll = scrolls(shelf).first {
            cached(scroll, "\(name)-0-scrollview")
            cached(scroll.contentView, "\(name)-0-clipview")
            if let document = scroll.documentView { cached(document, "\(name)-0-document") }
            print("OKP_PROBE scroll frame=\(scroll.frame) insets=\(scroll.contentInsets) auto=\(scroll.automaticallyAdjustsContentInsets) visible=\(scroll.documentVisibleRect) safe=\(scroll.safeAreaInsets)")
            let automatic = scroll.automaticallyAdjustsContentInsets
            scroll.automaticallyAdjustsContentInsets = false
            await probe("\(name)-1-no-auto-insets", root: root)
            scroll.automaticallyAdjustsContentInsets = automatic
        }
        let areas = surfaces(shelf)
        print("OKP_PROBE drag surfaces=\(areas.count)")
        areas.forEach { $0.isHidden = true }
        await probe("\(name)-2-no-drag-area", root: root)
        areas.forEach { $0.isHidden = false }

        if let host = shelf as? FirstClickHostingView<WelcomeView> {
            host.safeAreaRegions = .all
            await probe("\(name)-3-safe-area", root: root)
            host.safeAreaRegions = []
        } else {
            print("OKP_PROBE shelf host is \(type(of: shelf))")
        }
        if let top = app.history.welcomeView.constraints.first(where: {
            $0.firstItem === shelf && $0.firstAttribute == .top
        }) {
            top.constant = BrowserToolbar.height
            await probe("\(name)-4-below-row", root: root)
            top.constant = 0
        }
        if let tabs = app.browser.tabs {
            tabs.isHidden = true
            await probe("\(name)-5-no-row", root: root)
            tabs.isHidden = false
        }
        await probe("\(name)-6-restored", root: root)
    }

    private func probe(_ label: String, root: NSView) async {
        try? await Task.sleep(nanoseconds: 400_000_000)
        root.layoutSubtreeIfNeeded()
        app.window.displayIfNeeded()
        await screen("\(label)-screen")
        cached(app.history.welcomeView, "\(label)-cached")
        let shelf = app.history.shelfView
        if let layer = shelf.layer, let space = CGColorSpace(name: CGColorSpace.sRGB),
           let context = CGContext(data: nil, width: Int(shelf.bounds.width), height: Int(shelf.bounds.height),
                                   bitsPerComponent: 8, bytesPerRow: 0, space: space,
                                   bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) {
            layer.render(in: context)
            if let image = context.makeImage() { save(NSBitmapImageRep(cgImage: image), "\(label)-layer") }
        }
    }

    /// The window as the WindowServer composes it, at the display's own scale.
    private func screen(_ label: String) async {
        do {
            let window = app.window!
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            guard let own = content.windows.first(where: { $0.windowID == CGWindowID(window.windowNumber) }) else {
                print("OKP_PROBE \(label) window is not on screen")
                return
            }
            let config = SCStreamConfiguration()
            config.width = Int(window.frame.width * window.backingScaleFactor)
            config.height = Int(window.frame.height * window.backingScaleFactor)
            config.showsCursor = false
            config.ignoreShadowsSingleWindow = true
            let image = try await SCScreenshotManager.captureImage(
                contentFilter: SCContentFilter(desktopIndependentWindow: own), configuration: config)
            save(NSBitmapImageRep(cgImage: image), label)
        } catch {
            print("OKP_PROBE \(label) error=\(error)")
        }
    }

    private func cached(_ view: NSView, _ label: String) {
        guard !view.bounds.isEmpty, view.bounds.height < 8000,
              let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(ceil(view.bounds.width * 2)),
                                            pixelsHigh: Int(ceil(view.bounds.height * 2)), bitsPerSample: 8,
                                            samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else {
            print("OKP_PROBE \(label) not captured bounds=\(view.bounds)")
            return
        }
        bitmap.size = view.bounds.size
        view.effectiveAppearance.performAsCurrentDrawingAppearance { view.cacheDisplay(in: view.bounds, to: bitmap) }
        save(bitmap, label)
    }

    /// Colours in the middle of the picture tell an empty Home from a drawn one.
    private func save(_ bitmap: NSBitmapImageRep, _ label: String) {
        var colours = Set<String>()
        for x in stride(from: bitmap.pixelsWide / 20, to: bitmap.pixelsWide, by: max(1, bitmap.pixelsWide / 40)) {
            for y in stride(from: bitmap.pixelsHigh / 6, to: bitmap.pixelsHigh * 5 / 6, by: max(1, bitmap.pixelsHigh / 40)) {
                if let c = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) {
                    colours.insert("\(Int(c.redComponent * 15)),\(Int(c.greenComponent * 15)),\(Int(c.blueComponent * 15)),\(Int(c.alphaComponent * 3))")
                }
            }
        }
        print("OKP_PROBE \(label) \(bitmap.pixelsWide)x\(bitmap.pixelsHigh) colours=\(colours.count)")
        try? bitmap.representation(using: .png, properties: [:])?
            .write(to: options.output.appendingPathComponent("probe-\(label).png"))
    }

    private func describe(_ view: NSView, depth: Int, into text: inout String) {
        let layer = view.layer.map { "\(type(of: $0)) opacity=\($0.opacity) mask=\($0.mask != nil) filters=\($0.filters?.count ?? 0) contents=\($0.contents != nil) sublayers=\($0.sublayers?.count ?? 0)" } ?? "none"
        text += String(repeating: "  ", count: depth)
            + "\(type(of: view)) frame=\(view.frame) hidden=\(view.isHidden) alpha=\(view.alphaValue) layer=\(layer)\n"
        for child in view.subviews { describe(child, depth: depth + 1, into: &text) }
    }
}
