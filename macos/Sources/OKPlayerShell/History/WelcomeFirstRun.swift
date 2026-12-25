import AppKit
import SwiftUI

/// Decorative artwork must never take a Finder drag away from the player.
private final class WelcomeArtwork: NSImageView {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

/// Keep the native Open button in the keyboard loop. The whole player receives drops.
final class WelcomeFirstRun: NSView {
    let openButton = WelcomeOpenButton()
    let urlButton = WelcomeOpenButton(label: "Open URL", symbol: "link")
    let libraryButton = WelcomeOpenButton(label: "Jellyfin", symbol: "rectangle.stack")
    let mark: NSImageView = WelcomeArtwork()
    private let heading = NSTextField(labelWithString: "OK Player")
    private let hint = NSTextField(labelWithString: WelcomeOpenButton.dropHint)
    private let problem = NSTextField(wrappingLabelWithString: "")
    /// Also without a history, the video of the last launch may wait for Play.
    let waitingBar = FirstClickHostingView<WaitingBar?>(rootView: nil)

    init() {
        super.init(frame: .zero)
        mark.image = BrandIcon.welcome
        mark.imageScaling = .scaleProportionallyUpOrDown
        mark.setAccessibilityElement(false)
        heading.font = .systemFont(ofSize: 26, weight: .bold)
        openButton.bezelColor = .controlAccentColor
        hint.font = .systemFont(ofSize: 12)
        hint.textColor = .secondaryLabelColor
        problem.font = .systemFont(ofSize: 11)
        problem.textColor = .systemRed
        problem.alignment = .center
        problem.isHidden = true

        libraryButton.setAccessibilityHelp("Open Jellyfin Library")
        let actions = NSStackView(views: [openButton, urlButton, libraryButton])
        actions.orientation = .horizontal
        actions.spacing = 12
        actions.distribution = .fillEqually
        let stack = NSStackView(views: [mark, heading, actions, hint, problem, waitingBar])
        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 9
        stack.setCustomSpacing(20, after: heading)
        stack.setCustomSpacing(20, after: hint)
        waitingBar.isHidden = true
        let barWidth = waitingBar.widthAnchor.constraint(equalToConstant: 640)
        barWidth.priority = .windowSizeStayPut - 1 // the bar gets narrower, the window stays
        waitingBar.sizingOptions = []
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.centerXAnchor.constraint(equalTo: centerXAnchor),
            stack.centerYAnchor.constraint(equalTo: centerYAnchor),
            mark.widthAnchor.constraint(equalToConstant: 80),
            mark.heightAnchor.constraint(equalTo: mark.widthAnchor),
            openButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 124),
            problem.widthAnchor.constraint(lessThanOrEqualToConstant: 320),
            barWidth,
            waitingBar.widthAnchor.constraint(lessThanOrEqualTo: widthAnchor, constant: -48),
            waitingBar.heightAnchor.constraint(equalToConstant: WaitingBar.height),
        ])
        openButton.onDragChange = { [weak self] in self?.needsDisplay = true }
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    static func isPassiveBackground(_ hit: NSView) -> Bool {
        if hit is WelcomeFirstRun { return true }
        var ancestor = hit.superview
        while let view = ancestor {
            if view is WelcomeFirstRun {
                if let text = hit as? NSTextField { return !text.isEditable && !text.isSelectable }
                return hit is NSStackView
            }
            ancestor = view.superview
        }
        return false
    }

    override func draw(_ dirtyRect: NSRect) {
        // Carry the rising bars in the application mark out into the empty stage.
        let center = convert(mark.bounds, from: mark)
        let spacing = min(13, max(8, bounds.width / 62))
        let count = mark.isHidden ? 0 : max(0, Int((bounds.width * 0.45 - center.width / 2 - 14) / spacing))
        for index in 0..<count {
            let fraction = 1 - CGFloat(index) / CGFloat(count)
            let offset = center.width / 2 + 18 + CGFloat(index) * spacing
            let length = 3 + fraction * (28 + 23 * cos(CGFloat(index) * 1.28))
            NSColor.controlAccentColor.withAlphaComponent(0.22 * fraction).setFill()
            for side: CGFloat in [-1, 1] {
                let bar = NSRect(x: center.midX + side * offset - 1.5, y: center.midY - length / 2,
                                 width: 3, height: length)
                NSBezierPath(roundedRect: bar, xRadius: 1.5, yRadius: 1.5).fill()
            }
        }
        guard openButton.dragActive else { return }
        let target = NSBezierPath(roundedRect: bounds.insetBy(dx: 7, dy: 7), xRadius: 12, yRadius: 12)
        NSColor.controlAccentColor.setStroke()
        target.lineWidth = 2
        target.stroke()
    }

    func setPrivate(_ enabled: Bool) {
        heading.stringValue = enabled ? "Private Session" : "OK Player"
        hint.stringValue = enabled ? "History is hidden. Playback starts from the beginning." : WelcomeOpenButton.dropHint
    }

    func showWaiting(_ waiting: WaitingVideo?, play: @escaping () -> Void) {
        waitingBar.rootView = waiting.map { WaitingBar(waiting: $0, play: play) }
        waitingBar.isHidden = waiting == nil
        makeRoom()
    }

    override func setFrameSize(_ size: NSSize) {
        super.setFrameSize(size)
        makeRoom()
    }

    /// The smallest window has no height for the bar and the mark.
    private func makeRoom() {
        mark.isHidden = !waitingBar.isHidden && bounds.height < 310
        needsDisplay = true
    }

    func showProblem(_ message: String?) {
        problem.stringValue = message ?? ""
        problem.isHidden = message == nil
    }
}

final class WelcomeOpenButton: NSButton {
    static let dropHint = "or drop a file, folder, or link"
    var onOpen: () -> Void = {}
    var onDragChange: () -> Void = {}
    var dragActive = false {
        didSet { if dragActive != oldValue { onDragChange() } }
    }
    var allowsKeyFocus = true
    var showsKeyFocus: Bool { window?.firstResponder === self && window?.isKeyWindow == true }

    init(label: String = "Open File", symbol: String = "folder") {
        super.init(frame: .zero)
        title = label + "…"
        isBordered = true
        bezelStyle = .rounded
        controlSize = .large
        image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        imagePosition = .imageLeading
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityLabel(label)
        setAccessibilityHelp(Self.dropHint)
        target = self
        action = #selector(open)
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override var acceptsFirstResponder: Bool { allowsKeyFocus }
    override var canBecomeKeyView: Bool { allowsKeyFocus && isEnabled && !isHiddenOrHasHiddenAncestor }

    @objc private func open() { onOpen() }
}
