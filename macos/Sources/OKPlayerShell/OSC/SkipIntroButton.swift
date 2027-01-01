import AppKit
import COKPCore

/// Where «Skip intro» lies over the picture. It does not depend on whether the controls are shown: they
/// come and go with the pointer, and the button must not move away from it.
struct SkipIntroPlace: Equatable {
    static let size = NSSize(width: 126, height: 40)
    static let margin: CGFloat = 24
    /// Three lines of subtitles in their ordinary size end below this part of the picture.
    private static let subtitles: CGFloat = 0.25
    /// Two lines above the controls, where the subtitles move while the controls are shown.
    private static let raisedSubtitles: CGFloat = 0.17

    let trailing: CGFloat
    let bottom: CGFloat

    /// `controls` is the upper edge of the controls, shown or not, `panel` the width that a side panel
    /// takes. `nil` where the button would cover something else.
    init?(window: NSSize, controls: CGFloat, panel: CGFloat) {
        let bottom = max(window.height * Self.subtitles, controls + 8 + window.height * Self.raisedSubtitles)
        guard window.width - panel >= Self.size.width + 2 * Self.margin,
              bottom + Self.size.height + Self.margin <= window.height else { return nil }
        trailing = panel + Self.margin
        self.bottom = bottom.rounded()
    }
}

/// One press goes to the end of the opening titles. The core says when it is there and where it goes;
/// this only draws it. It stays while the controls are hidden, and does not bring them back.
final class SkipIntroButton: NSButton {
    var onSkip: (() -> Void)?
    /// The video view: with the focus there, nothing else waits for Return.
    weak var video: NSView?
    private var hovered = false { didSet { needsDisplay = true } }
    /// The press of the mouse that has skipped took the button away. What follows of a double click would
    /// fall on the video below.
    private var clicked = false
    /// The key that has skipped. It took the button away, and while it is held down it repeats.
    private var heldKey: UInt16?

    init() {
        super.init(frame: NSRect(origin: .zero, size: SkipIntroPlace.size))
        title = "Skip intro"
        isBordered = false
        isHidden = true
        appearance = NSAppearance(named: .darkAqua)
        toolTip = "Skip intro (↩)"
        target = self
        action = #selector(pressed)
        setAccessibilityLabel("Skip intro")
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                                       owner: self, userInfo: nil))
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override var intrinsicContentSize: NSSize { SkipIntroPlace.size }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }
    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }
    override var focusRingMaskBounds: NSRect { bounds }
    override func drawFocusRingMask() { outline.fill() }

    private var outline: NSBezierPath {
        NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 12, yRadius: 12)
    }

    override func draw(_ dirtyRect: NSRect) {
        let fill = PaletteRole.surface.overVideo
        (isHighlighted || hovered ? PaletteRole.surfaceRaised.overVideo : fill).withAlphaComponent(0.88).setFill()
        outline.fill()
        PaletteRole.border.overVideo.setStroke()
        outline.stroke()
        let ink = PaletteRole.text.overVideo
        let words = NSAttributedString(string: title, attributes: [
            .font: NSFont.systemFont(ofSize: 14, weight: .semibold), .foregroundColor: ink,
        ])
        let style = NSImage.SymbolConfiguration(pointSize: 12, weight: .semibold)
            .applying(NSImage.SymbolConfiguration(paletteColors: [ink]))
        let icon = NSImage(systemSymbolName: "forward.end.fill", accessibilityDescription: nil)?
            .withSymbolConfiguration(style)
        let size = words.size(), gap: CGFloat = 8, width = (icon?.size.width ?? -gap) + gap + size.width
        var x = (bounds.width - width) / 2
        if let icon {
            icon.draw(in: NSRect(x: x, y: (bounds.height - icon.size.height) / 2,
                                 width: icon.size.width, height: icon.size.height))
            x += icon.size.width + gap
        }
        words.draw(at: NSPoint(x: x, y: (bounds.height - size.height) / 2))
    }

    @objc private func pressed() {
        guard !isHidden else { return }
        if NSApp.currentEvent?.type == .leftMouseUp { pressedByMouse() } else { onSkip?() }
    }

    func pressedByMouse() {
        clicked = true
        onSkip?()
    }

    /// The rest of a double or triple click whose first one has skipped. Any new click ends it.
    func takesRestOfClick(_ event: NSEvent) -> Bool {
        guard clicked, event.type == .leftMouseDown || event.type == .leftMouseUp else { return false }
        if event.clickCount > 1 { return true }
        if event.type == .leftMouseDown { clicked = false }
        return false
    }

    /// Return, which the window offers only after the viewer's own shortcuts. In a text field, a list
    /// or on another control it is theirs.
    func handleKey(_ event: NSEvent, focus: NSResponder?) -> Bool {
        let wanted = wants(event, focus: focus)
        if event.type == .keyDown, !event.isARepeat {
            heldKey = wanted ? event.keyCode : nil
            if wanted { pressed() }
        }
        return wanted
    }

    /// Whether `handleKey` would take the key. It changes nothing.
    func wants(_ event: NSEvent, focus: NSResponder?) -> Bool {
        guard event.type == .keyDown, event.keyCode == 36 || event.keyCode == 76,
              event.modifierFlags.intersection([.command, .option, .control, .shift]).isEmpty,
              focus == nil || focus is NSWindow || focus === self || focus === video else { return false }
        return !isHiddenOrHasHiddenAncestor || event.isARepeat && heldKey == event.keyCode
    }
}

/// Asks the core whether a skip is offered, puts the button into the window and keeps it clear of the
/// controls, the subtitles and the side panel.
final class SkipIntroLayer {
    let button = SkipIntroButton()
    var dispatch: ((Command) -> Void)?
    /// `okp_jellyfin_skip_intro`: where a press leads at this place, or less than 0 for no button.
    var ask: (_ location: String, _ seconds: Double, _ length: Double, _ pressed: Bool) -> Double = {
        okp_jellyfin_skip_intro($0, $1, $2, $3)
    }
    /// The core offers a skip now.
    private(set) var offered = false { didSet { if offered != oldValue { update() } } }
    /// The video is the whole window: no library, no small player, no music, no failure card.
    var allowed = true { didSet { if allowed != oldValue { poll() } } }
    private var film: (location: String, seconds: Double, length: Double)?
    /// The marks may come while the film is paused, when the session has nothing to report.
    private var timer: Timer?
    /// The panels that can lie at the right side of the picture, those that are shown now.
    var sidePanels: () -> [NSView] = { [] }
    private weak var root: NSView?
    private weak var controls: NSView?
    private var trailing: NSLayoutConstraint!
    private var bottom: NSLayoutConstraint!
    private var resized: NSObjectProtocol?

    deinit {
        timer?.invalidate()
        resized.map(NotificationCenter.default.removeObserver)
    }

    func sessionChanged(_ snapshot: SessionSnapshot) {
        if snapshot.status == .playing || snapshot.status == .paused, let source = snapshot.source,
           source.isJellyfinStream, let seconds = snapshot.timePos {
            film = (source.location, seconds, snapshot.duration ?? 0)
        } else {
            film = nil
        }
        poll()
    }

    private func poll() {
        if let film, allowed {
            offered = ask(film.location, film.seconds, film.length, false) >= 0
            if timer == nil {
                let timer = Timer(timeInterval: 0.3, repeats: true) { [weak self] _ in self?.poll() }
                timer.tolerance = 0.1
                self.timer = timer
                RunLoop.main.add(timer, forMode: .common)
            }
        } else {
            offered = false
            timer?.invalidate()
            timer = nil
        }
        update()
    }

    private func skip() {
        guard let film else { return }
        let end = ask(film.location, film.seconds, film.length, true)
        offered = false
        if end >= 0 { dispatch?(.seek(seconds: end, mode: .absolute, precision: .exact)) }
    }

    func install(in root: NSView, above osc: NSView, controls: NSView) {
        self.root = root
        self.controls = controls
        button.onSkip = { [weak self] in self?.skip() }
        button.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(button, positioned: .above, relativeTo: osc)
        trailing = button.trailingAnchor.constraint(equalTo: root.trailingAnchor)
        bottom = button.bottomAnchor.constraint(equalTo: root.bottomAnchor)
        // The window may be as small as it was: a hidden button asks for no room.
        for it in [trailing, bottom] { it?.priority = .defaultLow }
        NSLayoutConstraint.activate([trailing, bottom])
        root.postsFrameChangedNotifications = true
        resized = NotificationCenter.default.addObserver(forName: NSView.frameDidChangeNotification, object: root,
                                                         queue: nil) { [weak self] _ in self?.update() }
        update()
    }

    func update() {
        guard let root else { return }
        let top = controls.map { $0.convert($0.bounds, to: root).maxY } ?? 0
        let panel = sidePanels().filter { !$0.isHiddenOrHasHiddenAncestor && $0.isDescendant(of: root) }
            .map { root.bounds.maxX - $0.convert($0.bounds, to: root).minX }.max() ?? 0
        let place = offered && allowed
            ? SkipIntroPlace(window: root.bounds.size, controls: top, panel: panel) : nil
        if let place {
            trailing.constant = -place.trailing
            bottom.constant = -place.bottom
        } else if let window = button.window, window.firstResponder === button {
            window.makeFirstResponder(nil)
        }
        button.isHidden = place == nil
    }
}
