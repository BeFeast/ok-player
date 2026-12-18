import AppKit

struct MiniPlayerAccessibility: Equatable {
    let reduceMotion: Bool
    let reduceTransparency: Bool
    let increaseContrast: Bool

    static var system: Self {
        let workspace = NSWorkspace.shared
        return Self(reduceMotion: workspace.accessibilityDisplayShouldReduceMotion,
                    reduceTransparency: workspace.accessibilityDisplayShouldReduceTransparency,
                    increaseContrast: workspace.accessibilityDisplayShouldIncreaseContrast)
    }
}

/// Three small surfaces over the existing video: title and window actions,
/// play/pause, and the seek and sound controls.
final class MiniPlayerControls: NSView {
    let expand = TransportOverlay.iconButton("arrow.up.left.and.arrow.down.right", "Expand Mini-Player")
    let closeMedia = TransportOverlay.iconButton("xmark", "Close Media")
    let play = TransportOverlay.iconButton("play.circle.fill", "Play")
    let mute = TransportOverlay.iconButton("speaker.wave.2.fill", "Mute")
    let more = TransportOverlay.iconButton("ellipsis", "More commands")
    let seek = ScrubberView()
    private let caption = MiniMaterial(radius: 11)
    private let playPlate = MiniMaterial(radius: 22, floating: true)
    private let rail = MiniMaterial(radius: 13)
    private let title = NSTextField(labelWithString: "")
    private let elapsed = NSTextField(labelWithString: "00:00")
    private var surfaces: [MiniMaterial] { [caption, playPlate, rail] }
    private var animationGeneration = 0
    private(set) var revealed = false
    var hasSubtitles = false {
        didSet { if hasSubtitles != oldValue { needsLayout = true } }
    }

    var accessibility = MiniPlayerAccessibility.system {
        didSet {
            guard accessibility != oldValue else { return }
            updateMaterial()
            if accessibility.reduceMotion { present(revealed, animated: false) }
        }
    }
    var onLayout: (() -> Void)?

    init() {
        super.init(frame: .zero)
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Mini-Player controls")
        surfaces.forEach(addSubview)
        [expand, title, closeMedia].forEach(caption.addSubview)
        playPlate.addSubview(play)
        [elapsed, seek, mute, more].forEach(rail.addSubview)
        [expand, play, closeMedia, mute, more].forEach { $0.refusesFirstResponder = false }
        title.font = .systemFont(ofSize: 12, weight: .semibold)
        title.lineBreakMode = .byTruncatingMiddle
        title.alignment = .center
        play.image = play.image?.withSymbolConfiguration(.init(pointSize: 34, weight: .medium))
        play.imageScaling = .scaleProportionallyDown
        elapsed.font = .monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        updateMaterial()
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func layout() {
        super.layout()
        let width = bounds.width
        caption.frame = NSRect(x: 8, y: bounds.height - 42, width: width - 16, height: 34)
        expand.frame = NSRect(x: 4, y: 3, width: 28, height: 28)
        closeMedia.frame = NSRect(x: caption.bounds.width - 32, y: 3, width: 28, height: 28)
        title.frame = NSRect(x: 36, y: 8, width: max(0, caption.bounds.width - 72), height: 17)
        playPlate.frame = NSRect(x: bounds.midX - 22, y: bounds.midY - 22, width: 44, height: 44)
        rail.frame = NSRect(x: 8, y: 8, width: width - 16, height: 40)
        // A centered play button would cover the lifted cue on a short
        // video. Keep it in the rail while that subtitle track is selected.
        let playInRail = hasSubtitles && bounds.height < 220
        let playHost = playInRail ? rail : playPlate
        if play.superview !== playHost {
            play.removeFromSuperview()
            playHost.addSubview(play)
        }
        playPlate.isHidden = playInRail
        play.frame = playInRail ? NSRect(x: 5, y: 6, width: 28, height: 28) : playPlate.bounds
        more.frame = NSRect(x: rail.bounds.width - 34, y: 6, width: 28, height: 28)
        mute.isHidden = width < 360
        mute.frame = more.frame.offsetBy(dx: -30, dy: 0)
        let end = mute.isHidden ? more.frame.minX : mute.frame.minX
        let elapsedWidth = min(58, ceil(elapsed.intrinsicContentSize.width))
        elapsed.isHidden = playInRail && width < 236
        elapsed.frame = NSRect(x: playInRail ? play.frame.maxX + 3 : 9, y: 12,
                               width: elapsed.isHidden ? 0 : elapsedWidth, height: 16)
        seek.frame = NSRect(x: elapsed.frame.maxX + 3, y: 8,
                            width: max(0, end - elapsed.frame.maxX - 5), height: 24)
        onLayout?()
    }

    override func draw(_ dirtyRect: NSRect) {
        guard !usesSolidMaterial,
              let fade = NSGradient(starting: NSColor.black.withAlphaComponent(0.84),
                                    ending: NSColor.black.withAlphaComponent(0)) else { return }
        let depth = min(112, bounds.height * 0.50)
        fade.draw(in: NSRect(x: 0, y: 0, width: bounds.width, height: depth), angle: 90)
        fade.draw(in: NSRect(x: 0, y: bounds.maxY - depth, width: bounds.width, height: depth), angle: -90)
    }

    func update(_ view: TransportView, title name: String, playing: Bool) {
        if title.stringValue != name {
            title.stringValue = name
            title.toolTip = name
        }
        if elapsed.stringValue != view.elapsed {
            elapsed.stringValue = view.elapsed
            needsLayout = true
        }
        seek.isEnabled = view.seekable
        seek.progress = view.progress
        seek.buffered = view.buffered
        seek.setAccessibilityValue(NSNumber(value: view.progress))
        updateSymbol(play, playing ? "pause.circle.fill" : "play.circle.fill", label: playing ? "Pause" : "Play")
        updateSymbol(mute, view.volume.muted ? "speaker.slash.fill" : "speaker.wave.2.fill",
                     label: view.volume.muted ? "Unmute" : "Mute")
    }

    private func updateSymbol(_ button: NSButton, _ symbol: String, label: String) {
        guard button.toolTip != label else { return }
        button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: label)?
            .withSymbolConfiguration(.init(pointSize: button === play ? 34 : 14, weight: .medium))
        button.toolTip = label
        button.setAccessibilityLabel(label)
    }

    private func updateMaterial() {
        needsDisplay = true
        for view in surfaces { view.accessibility = accessibility }
        let text = accessibility.increaseContrast ? NSColor.labelColor : NSColor.white
        [expand, play, closeMedia, mute, more].forEach { $0.contentTintColor = text }
        title.textColor = text
        elapsed.textColor = text
        seek.highContrast = accessibility.increaseContrast
    }

    func present(_ visible: Bool, animated: Bool) {
        guard revealed != visible || !animated else { return }
        revealed = visible
        animationGeneration += 1
        let generation = animationGeneration
        seek.allowsFocus = visible
        if visible { isHidden = false }
        if animated && !accessibility.reduceMotion {
            NSAnimationContext.runAnimationGroup({ context in
                context.duration = visible ? 0.15 : 0.12
                animator().alphaValue = visible ? 1 : 0
            }, completionHandler: { [weak self] in
                guard let self, self.animationGeneration == generation else { return }
                self.isHidden = !visible
            })
        } else {
            alphaValue = visible ? 1 : 0
            isHidden = !visible
        }
    }

    var subtitleClearance: CGFloat { revealed ? rail.frame.maxY + 8 : 0 }
    var usesSolidMaterial: Bool { surfaces.allSatisfy(\.isSolid) }
    var visiblePlates: [CGRect] { revealed ? surfaces.filter { !$0.isHidden }.map(\.frame) : [] }

    func interactive(at point: NSPoint) -> NSView? {
        guard revealed else { return nil }
        return [expand, closeMedia, play, seek, mute, more].first { view in
            !view.isHidden && view.bounds.contains(view.convert(point, from: nil))
        }
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard let parent = superview else { return nil }
        return interactive(at: parent.convert(point, to: nil))
    }
}

private final class MiniMaterial: NSView {
    let radius: CGFloat
    let floating: Bool
    var accessibility = MiniPlayerAccessibility.system { didSet { needsDisplay = true } }
    var isSolid: Bool { accessibility.reduceTransparency || accessibility.increaseContrast }

    init(radius: CGFloat, floating: Bool = false) {
        self.radius = radius
        self.floating = floating
        super.init(frame: .zero)
    }

    required init?(coder: NSCoder) { fatalError("Use init(radius:)") }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard isSolid || floating else { return }
        let body = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: radius, yRadius: radius)
        effectiveAppearance.performAsCurrentDrawingAppearance {
            let fill = accessibility.increaseContrast ? NSColor.windowBackgroundColor
                : NSColor(white: 0.09, alpha: isSolid ? 1 : 0.52)
            fill.setFill()
            body.fill()
            let stroke = accessibility.increaseContrast ? NSColor.labelColor : NSColor.white.withAlphaComponent(0.18)
            stroke.setStroke()
            body.lineWidth = accessibility.increaseContrast ? 1 : 0.5
            body.stroke()
        }
    }
}
