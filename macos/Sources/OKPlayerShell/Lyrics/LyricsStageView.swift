import AppKit

/// A two-line view of the shared lyric sheet. Timing and word selection come
/// from Rust. Only the short-lived presentation timers live in AppKit.
final class LyricsStageView: NSView {
    let current = StageLineButton(current: true)
    let upcoming = StageLineButton(current: false)
    var onSeek: ((Double) -> Void)?
    private(set) var transitions: [Timer] = []
    private var lines: [LyricsLineView] = []
    private var parts: [LyricsPart?] = []
    private(set) var visibleIndex: Int?
    private var visibleWord: LyricsWordRange?
    weak var mirror: LyricsStageView? {
        didSet { updateMirror() }
    }

    override var isFlipped: Bool { true }

    init() {
        super.init(frame: .zero)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Karaoke Stage")
        for button in [current, upcoming] {
            button.target = self
            button.action = #selector(seek(_:))
            addSubview(button)
        }
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func layout() {
        super.layout()
        let inset = min(44, bounds.width * 0.045)
        let height = bounds.height
        let width = max(0, bounds.width - 2 * inset)
        // Use a single pixel-aligned split so fractional heights cannot leave
        // the same strip of the view inside both button hit targets.
        let split = floor(height * 0.6)
        let top = floor(height * 0.05)
        let gap = min(4, floor(height / 20))
        current.frame = NSRect(x: inset, y: top, width: width, height: max(0, split - top - gap))
        upcoming.frame = NSRect(x: inset, y: split, width: width, height: max(0, height - top - split))
    }

    func show(_ snapshot: LyricsLookupSnapshot, rate: Double) {
        cancelTransitions()
        lines = snapshot.lines
        parts = snapshot.practice?.parts ?? []
        guard let cues = snapshot.stage, let first = cues.first else {
            render(index: snapshot.activeIndex, word: nil)
            return
        }
        render(index: first.lineIndex, word: first.word)
        guard rate.isFinite, rate > 0 else { return }
        for cue in cues.dropFirst() {
            let delay = (cue.atSeconds - first.atSeconds) / rate
            guard delay.isFinite, delay > 0 else { continue }
            let timer = Timer(timeInterval: delay, repeats: false) { [weak self] _ in
                MainActor.assumeIsolated { self?.render(index: cue.lineIndex, word: cue.word) }
            }
            transitions.append(timer)
            RunLoop.main.add(timer, forMode: .common)
        }
    }

    func cancelTransitions() {
        transitions.forEach { $0.invalidate() }
        transitions.removeAll()
    }

    func clear() {
        cancelTransitions()
        lines = []
        parts = []
        render(index: nil, word: nil)
    }

    private func render(index: Int?, word: LyricsWordRange?) {
        let active = index.flatMap { lines.indices.contains($0) ? $0 : nil }
        visibleIndex = active
        visibleWord = word
        displayLines(index: active, word: word)
        updateMirror()
    }

    private func updateMirror() {
        guard let mirror else { return }
        mirror.lines = lines
        mirror.parts = parts
        mirror.displayLines(index: visibleIndex, word: visibleWord)
    }

    private func displayLines(index: Int?, word: LyricsWordRange?) {
        let next = index.map { $0 + 1 } ?? 0
        current.show(index.map { lines[$0] }, word: word, part: index.flatMap { parts.indices.contains($0) ? parts[$0] : nil })
        upcoming.show(lines.indices.contains(next) ? lines[next] : nil, part: parts.indices.contains(next) ? parts[next] : nil)
    }

    @objc private func seek(_ sender: StageLineButton) {
        guard let line = sender.line, !line.isGap else { return }
        cancelTransitions()
        onSeek?(line.timeSeconds)
    }
}

/// A single attributed string preserves shaping and bidirectional layout.
/// The active word changes color and gains an underline without reflow.
final class StageLineButton: NSButton {
    private let current: Bool
    private(set) var line: LyricsLineView?
    private(set) var highlightedRange: NSRange?
    private(set) var part: LyricsPart?
    private var hover = false { didSet { needsDisplay = true } }
    private var tracking: NSTrackingArea?

    override var isFlipped: Bool { true }

    init(current: Bool) {
        self.current = current
        super.init(frame: .zero)
        isBordered = false
        isHidden = true
        isEnabled = false
        focusRingType = .none
        setButtonType(.momentaryChange)
        setAccessibilityRole(.button)
    }

    required init?(coder: NSCoder) { fatalError("Use init(current:)") }

    func show(_ value: LyricsLineView?, word: LyricsWordRange? = nil, part: LyricsPart? = nil) {
        if line != value || self.part != part {
            self.part = part
            line = value
            isHidden = value == nil
            isEnabled = value?.isGap == false
            title = value?.text ?? ""
            toolTip = isEnabled ? (current ? "Replay this line" : "Jump to next line") : nil
            let partLabel = part.map { "Singer \($0.rawValue.uppercased()), " } ?? ""
            setAccessibilityLabel(value?.isGap == true ? "Instrumental break" : partLabel + title)
            setAccessibilityHelp(toolTip)
            needsDisplay = true
        }
        let range = word.flatMap { word -> NSRange? in
            guard isEnabled, word.location >= 0, word.length > 0,
                  word.length <= title.utf16.count - word.location else { return nil }
            let range = NSRange(location: word.location, length: word.length)
            return Range(range, in: title) == nil ? nil : range
        }
        if highlightedRange != range {
            highlightedRange = range
            needsDisplay = true
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeInKeyWindow],
                                  owner: self)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) { hover = true }
    override func mouseExited(with event: NSEvent) { hover = false }

    override func draw(_ dirtyRect: NSRect) {
        guard !bounds.isEmpty, line != nil else { return }
        let rect = bounds.insetBy(dx: 3, dy: 3)
        let path = NSBezierPath(roundedRect: rect, xRadius: 10, yRadius: 10)
        if isEnabled && (hover || isHighlighted) {
            PaletteRole.accent.color.withAlphaComponent(isHighlighted ? 0.18 : 0.09).setFill()
            path.fill()
        }
        if window?.firstResponder === self {
            PaletteRole.focus.color.setStroke()
            path.lineWidth = 2
            path.stroke()
        }

        var box = rect.insetBy(dx: 6, dy: 2)
        guard box.width > 0, box.height > 0 else { return }
        // Keep the role independent from the lyric run so bidirectional text
        // retains its natural alignment and timed UTF-16 ranges stay exact.
        let ink: NSColor = switch part {
        case .a: .systemTeal
        case .b: .systemOrange
        case nil: PaletteRole.link.color
        }
        if let part, box.width > 96 && box.height >= 18 {
            let diameter = min(48, max(18, min(box.height * 0.34, box.width * 0.068)))
            let badge = NSRect(x: box.minX, y: floor(box.midY - diameter / 2), width: diameter, height: diameter)
            ink.withAlphaComponent(0.18).setFill()
            NSBezierPath(ovalIn: badge).fill()
            let letter = NSAttributedString(string: part.rawValue.uppercased(), attributes: [
                .font: NSFont.systemFont(ofSize: diameter * 0.58, weight: .bold),
                .foregroundColor: NSColor.labelColor,
            ])
            let size = letter.size()
            letter.draw(at: NSPoint(x: badge.midX - size.width / 2, y: badge.midY - size.height / 2))
            box = box.insetBy(dx: diameter + 5, dy: 0)
        }
        let style = NSMutableParagraphStyle()
        style.alignment = .center
        style.baseWritingDirection = .natural
        style.lineBreakMode = .byWordWrapping
        let text = NSMutableAttributedString(string: title, attributes: [
            .foregroundColor: current && isEnabled ? PaletteRole.text.color : PaletteRole.textMuted.color,
            .paragraphStyle: style,
        ])
        if let highlightedRange {
            text.addAttributes([.foregroundColor: ink,
                                .underlineStyle: NSUnderlineStyle.single.rawValue], range: highlightedRange)
        }
        let options: NSString.DrawingOptions = [.usesLineFragmentOrigin, .usesFontLeading, .truncatesLastVisibleLine]
        let maxSize = NSSize(width: box.width, height: .greatestFiniteMagnitude)
        let ceiling: CGFloat = window is LyricsPresentationWindow ? (current ? 168 : 104) : (current ? 56 : 36)
        var size = max(13, min(ceiling, box.width / (current ? 13 : 18), box.height * 0.48))
        var height: CGFloat
        repeat {
            text.addAttribute(.font, value: NSFont.systemFont(ofSize: size, weight: current ? .bold : .medium),
                              range: NSRange(location: 0, length: text.length))
            height = ceil(text.boundingRect(with: maxSize, options: options, context: nil).height)
            size -= 1
        } while height > box.height && size >= 13
        let y = box.minY + max(0, (box.height - height) / 2)
        text.draw(with: NSRect(x: box.minX, y: y, width: box.width, height: box.maxY - y),
                  options: options, context: nil)
    }
}
