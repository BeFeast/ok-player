import AppKit

/// A reusable, privacy-safe still for the player and text-subtitle previews.
/// Draw it at the current scale instead of sampling the user's playing file.
final class SettingsScene: NSView {
    private(set) var caption = ""
    private(set) var captionSize: CGFloat = 16
    private(set) var captionPosition: CGFloat = 1
    private(set) var captionStyle = ""

    var showsPalette = false {
        didSet { updatePalette() }
    }
    var azure = false {
        didSet { updatePalette() }
    }
    private var night: Bool { effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua }
    private var paletteName: String { (night ? AppearanceTheme.dark : .light).paletteName(azure: azure) }

    override var isFlipped: Bool { true }
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updatePalette()
    }

    private func updatePalette() {
        if showsPalette { setAccessibilityValue(paletteName) }
        needsDisplay = true
    }

    func preview(_ subtitles: SubtitleSettingsView) {
        caption = "Stay until the stars come out."
        captionSize = CGFloat(subtitles.scale) * 16
        captionPosition = CGFloat(subtitles.position) / 100
        captionStyle = subtitles.style.lowercased()
        setAccessibilityElement(true)
        setAccessibilityRole(.image)
        setAccessibilityLabel("Subtitle preview")
        let percent = Int((subtitles.scale * 100).rounded())
        setAccessibilityValue("\(caption) \(subtitles.styleLabel), \(percent)%, position \(subtitles.position)")
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard bounds.width > 0, bounds.height > 0 else { return }
        let outline = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 11, yRadius: 11)
        NSGraphicsContext.saveGraphicsState()
        outline.addClip()
        var scene = bounds
        if caption.isEmpty {
            let title = bounds.divided(atDistance: 24, from: .minYEdge)
            scene = title.remainder
            let paper = showsPalette ? Riviera.color(.canvas, dark: night, azure: azure) : SettingsStyle.canvas
            paper.setFill()
            title.slice.fill()
            for (index, color) in [NSColor.systemRed, .systemYellow, .systemGreen].enumerated() {
                color.setFill()
                NSBezierPath(ovalIn: NSRect(x: 11 + 10 * CGFloat(index), y: 9, width: 6, height: 6)).fill()
            }
            let name = NSAttributedString(string: showsPalette ? "OK Player · \(paletteName)" : "OK Player", attributes: [
                .font: NSFont.systemFont(ofSize: 10, weight: .semibold),
                .foregroundColor: showsPalette ? Riviera.color(.text, dark: night, azure: azure) : NSColor.labelColor
            ])
            name.draw(at: NSPoint(x: bounds.midX - name.size().width / 2, y: 6))
        }
        if scene.height > 0 {
            drawLandscape(in: scene, night: night)
            if caption.isEmpty {
                drawTransport(in: scene)
            } else {
                drawCaption(in: scene)
            }
        }
        NSGraphicsContext.restoreGraphicsState()
        NSColor.labelColor.withAlphaComponent(0.12).setStroke()
        outline.stroke()
    }

    private func drawLandscape(in frame: NSRect, night: Bool) {
        func color(_ day: UInt32, _ dusk: UInt32) -> NSColor { .fromSRGB(night ? dusk : day) }
        func point(_ x: CGFloat, _ y: CGFloat) -> NSPoint {
            NSPoint(x: frame.minX + frame.width * x, y: frame.minY + frame.height * y)
        }
        let blue = showsPalette && azure && !night
        let horizon = showsPalette ? color(blue ? 0xF6FAFF : 0xFFF4CE, 0xFFD2B2) : color(0xFFDFAB, 0xBF869E)
        let water = showsPalette ? color(blue ? 0x006AC9 : 0x298B95, 0x2E233B) : color(0x527C90, 0x132941)
        let sky = NSGradient(colors: [
            showsPalette ? color(blue ? 0x7CC4FF : 0x91CED3, 0x23152F) : color(0x75A5BE, 0x141D47),
            showsPalette ? color(blue ? 0xD2E9FF : 0xDFEFE7, 0x734767) : color(0xF5B599, 0x534E8F),
            horizon, water
        ])
        sky?.draw(from: point(0, 0), to: point(0, 1), options: [])
        let sun = point(0.66, 0.33)
        let radius = min(frame.width / 18, frame.height * 0.126)
        let light = color(0xFFF8D8, 0xFFF5E9)
        let glow = NSGradient(starting: light.withAlphaComponent(0.42), ending: light.withAlphaComponent(0))
        glow?.draw(fromCenter: sun, radius: radius, toCenter: sun, radius: radius * 4.5, options: [])
        light.setFill()
        NSBezierPath(ovalIn: NSRect(x: sun.x - radius, y: sun.y - radius, width: radius * 2, height: radius * 2)).fill()
        if night {
            for i in 0..<42 {
                let star = point(CGFloat((i * 83) % 101) / 101, CGFloat((i * 37) % 47) / 160)
                let size: CGFloat = i.isMultiple(of: 5) ? 1.2 : 0.65
                light.withAlphaComponent(0.72).setFill()
                NSBezierPath(ovalIn: NSRect(origin: star, size: NSSize(width: size, height: size))).fill()
            }
        }

        // Receding headlands and a narrow strip of reflected light on the lake.
        func ridge(_ coordinates: [(CGFloat, CGFloat)], downTo bottom: CGFloat, ink: NSColor) {
            let path = NSBezierPath()
            path.move(to: point(0, bottom))
            for (x, y) in coordinates { path.line(to: point(x, y)) }
            path.line(to: point(1, bottom))
            path.close()
            ink.setFill()
            path.fill()
        }
        ridge([(0, 0.28), (0.12, 0.41), (0.21, 0.25), (0.24, 0.29), (0.27, 0.26),
               (0.36, 0.42), (0.47, 0.32), (0.53, 0.45), (0.6, 0.49), (0.72, 0.44),
               (0.8, 0.34), (0.82, 0.36), (0.95, 0.18), (1, 0.27)],
              downTo: 0.61, ink: color(blue ? 0x81AFD6 : 0xB18C93, 0x555279))
        ridge([(0, 0.36), (0.22, 0.46), (0.28, 0.41), (0.36, 0.49), (0.44, 0.51),
               (0.52, 0.56), (0.65, 0.58), (0.77, 0.49), (0.93, 0.39), (1, 0.3)],
              downTo: 0.62, ink: color(blue ? 0x417AA7 : 0x746A7B, 0x303758))
        NSGradient(starting: horizon, ending: water)?.draw(from: point(0, 0.62), to: point(0, 1), options: [])
        for i in 0..<29 {
            let origin = point(0.66 + 0.026 * sin(CGFloat(i * 11)), 0.627 + CGFloat(i) * 0.013)
            let width = (1.1 + cos(CGFloat(i * 3))) * radius
            light.withAlphaComponent(0.8 - CGFloat(i) * 0.024).setFill()
            NSRect(x: origin.x - width / 2, y: origin.y, width: width, height: 0.85).fill()
        }
        ridge([(0, 0.24), (0.08, 0.34), (0.14, 0.36), (0.2, 0.45), (0.24, 0.49), (0.3, 0.55),
               (0.33, 0.55), (0.42, 0.63), (0.51, 0.66), (0.56, 0.68), (0.66, 0.68),
               (0.73, 0.68), (0.84, 0.63), (0.88, 0.54), (0.94, 0.51), (1, 0.42)],
              downTo: 0.68, ink: color(0x3D4F60, 0x162340))
        let bank = NSBezierPath()
        bank.move(to: point(0, 0.61))
        bank.curve(to: point(0.51, 1), controlPoint1: point(0.1, 0.8), controlPoint2: point(0.34, 0.73))
        bank.line(to: point(0, 1))
        bank.close()
        color(0x243B45, 0x101D2D).setFill()
        bank.fill()
    }

    private func drawTransport(in frame: NSRect) {
        let panel = NSRect(x: bounds.midX - 90, y: frame.maxY - 42, width: 180, height: 27)
        NSColor.black.withAlphaComponent(0.68).setFill()
        NSBezierPath(roundedRect: panel, xRadius: 13.5, yRadius: 13.5).fill()
        for i in 0..<2 {
            NSColor.white.setFill()
            NSBezierPath(roundedRect: NSRect(x: panel.minX + 13 + CGFloat(i * 4), y: panel.midY - 4,
                                             width: 2.5, height: 8), xRadius: 1, yRadius: 1).fill()
        }
        let timeline = NSRect(x: panel.minX + 32, y: panel.midY - 1.5, width: 134, height: 3)
        NSColor.white.withAlphaComponent(0.35).setFill()
        NSBezierPath(roundedRect: timeline, xRadius: 1.5, yRadius: 1.5).fill()
        NSColor.white.setFill()
        NSBezierPath(roundedRect: timeline.divided(atDistance: 53, from: .minXEdge).slice,
                     xRadius: 1.5, yRadius: 1.5).fill()
    }

    private func drawCaption(in frame: NSRect) {
        let font = NSFont.systemFont(ofSize: max(8, captionSize), weight: captionStyle == "bold" ? .bold : .medium)
        let line = NSAttributedString(string: caption, attributes: [
            .font: font, .foregroundColor: captionStyle == "classic" ? NSColor.yellow : NSColor.white,
            .strokeColor: NSColor.black, .strokeWidth: captionStyle == "contrast" ? 0 : -3
        ])
        let size = line.size()
        let scale = min(1, max(1, frame.width - 24) / max(1, size.width))
        let x = frame.midX - size.width * scale / 2
        let y = frame.minY + 8 + (frame.height - size.height * scale - 16) * captionPosition
        NSGraphicsContext.saveGraphicsState()
        defer { NSGraphicsContext.restoreGraphicsState() }
        let context = NSGraphicsContext.current?.cgContext
        context?.translateBy(x: x, y: y)
        context?.scaleBy(x: scale, y: scale)
        if captionStyle == "contrast" {
            NSColor.black.withAlphaComponent(0.72).setFill()
            NSRect(origin: .zero, size: size).insetBy(dx: -5, dy: -2).fill()
        }
        line.draw(at: .zero)
    }
}
