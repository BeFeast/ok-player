import AppKit

@MainActor
extension PlayerApp {
    /// Capture only our own rendered content, including the separate OpenGL plane.
    func windowComposite(root: NSView, video: VideoView?, frame: CGImage?, scale: CGFloat) -> CGImage? {
        let width = Int((root.bounds.width * scale).rounded())
        let height = Int((root.bounds.height * scale).rounded())
        guard width > 0, height > 0, let controller = windowBehaviour,
              let space = CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                      bytesPerRow: width * 4, space: space,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        context.scaleBy(x: scale, y: scale)
        if miniPlayer.isActive {
            context.addPath(CGPath(roundedRect: root.bounds, cornerWidth: 14, cornerHeight: 14, transform: nil))
            context.clip()
        }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
        PlayerCanvas.drawCanvas(in: root.bounds, appearance: root.effectiveAppearance)
        NSGraphicsContext.restoreGraphicsState()
        // Cache AppKit surfaces in their real stacking order. The OpenGL
        // drawable must be read separately, even in the small corner.
        // The title floats over the content. The side panel and toast sit above the OSC.
        var planes: [NSView] = [history.welcomeView]
        if let host = jellyfinHost, host.window === root.window { planes.append(host) }
        if let video { planes.append(video) }
        if !music.isActive { planes.append(lyrics.panel) }
        planes += [osc.scrim, osc.panel, skipIntro.button, miniPlayer.controls, music.view,
                   statusLayer.overlay, prompt,
                   controller.titleChrome.label]
        if let tabs = browser.tabs { planes += [tabs, browser.pause, browser.move, browser.close] }
        if let prompt = browser.episodePrompt { planes.append(prompt) }
        if let bar = browser.nowPlaying.host { planes.append(bar) }
        if !music.isActive { planes.append(upNext.panel) }
        planes += [osc.abLoopBadge, osc.seekPreview, tracks.panel, statusLayer.toastView]
            + controller.trafficLights
        if let dropTarget = dropTarget { planes.append(dropTarget.highlight) }
        if commandPopover.isShown { planes.append(commandPopover) }
        for view in planes where view.window === root.window && !view.isHiddenOrHasHiddenAncestor
            && view.alphaValue > 0 && !view.bounds.isEmpty {
            let bounds = view.bounds
            if view === video {
                if let frame, let video, video.isSeen {
                    let destination = video.convert(bounds, to: root)
                    let radius = video.layer?.cornerRadius ?? 0
                    context.saveGState()
                    context.addPath(CGPath(roundedRect: destination, cornerWidth: radius, cornerHeight: radius, transform: nil))
                    context.clip()
                    context.draw(frame, in: destination)
                    context.restoreGState()
                }
                continue
            }
            guard let image = cachedImage(of: view, scale: scale) else { return nil }
            context.saveGState()
            context.setAlpha(view.alphaValue)
            // The view's own image is transparent where such a list lies.
            for list in Self.listsBehindTitleBar(in: view) {
                guard let content = cachedImage(of: list, scale: scale) else { return nil }
                context.draw(content, in: list.convert(list.bounds, to: root))
            }
            context.draw(image, in: view.convert(bounds, to: root))
            context.restoreGState()
        }
        return context.makeImage()
    }

    private func cachedImage(of view: NSView, scale: CGFloat) -> CGImage? {
        let bounds = view.bounds
        guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(ceil(bounds.width * scale)),
                                           pixelsHigh: Int(ceil(bounds.height * scale)), bitsPerSample: 8,
                                           samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                           colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else { return nil }
        bitmap.size = bounds.size
        view.effectiveAppearance.performAsCurrentDrawingAppearance { view.cacheDisplay(in: bounds, to: bitmap) }
        return bitmap.cgImage
    }

    /// macOS 26 puts a backdrop layer into a scroll view that runs behind the title
    /// bar. `cacheDisplay` then leaves that whole scroll view empty, although it is
    /// on screen, while its clip view still draws. macOS 27 adds no such layer.
    static func listsBehindTitleBar(in view: NSView) -> [NSClipView] {
        // The clip view is drawn on its own, so nothing invisible above it may lead here.
        guard !view.isHidden, view.alphaValue > 0, view.layer?.opacity != 0 else { return [] }
        if let scroll = view as? NSScrollView, scroll.subviews.contains(where: { child in
            !child.isHidden && child.layer.map { NSStringFromClass(type(of: $0)) == "CABackdropLayer" } == true
        }) {
            return scroll.contentView.bounds.isEmpty ? [] : [scroll.contentView]
        }
        return view.subviews.flatMap { listsBehindTitleBar(in: $0) }
    }
}


@MainActor
extension VerifyRun {
    func windowComposite(root: NSView, video: VideoView, frame: CGImage?) -> CGImage? {
        app.windowComposite(root: root, video: video, frame: frame, scale: 2)
    }
}
