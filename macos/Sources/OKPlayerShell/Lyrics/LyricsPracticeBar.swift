import AppKit

/// All track-dependent actions carry the generation captured when the menu
/// opened. The session decides which words to show and owns the actual loop.
final class LyricsPracticeBar: NSView {
    let role = NSButton(title: "Solo", target: nil, action: nil)
    let hints = NSButton(title: "Words", target: nil, action: nil)
    let loop = NSButton(title: "Loop", target: nil, action: nil)
    let speed = NSButton(title: "1×", target: nil, action: nil)
    let display = TransportOverlay.iconButton("rectangle.on.rectangle", "Present Stage")
    var onCommand: ((Command) -> Void)?
    var onPresentation: (() -> Void)?
    var speeds: (() -> [SpeedChoice])?
    var canGuide: (() -> Bool)?
    var visibleLine: (() -> Int?)?
    private var generation: UInt64 = 0
    private var practice = LyricsPractice()

    private struct Choice {
        let generation: UInt64
        let command: Command
    }

    override var isFlipped: Bool { true }

    init() {
        super.init(frame: .zero)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Rehearsal")
        for button in [role, hints, loop, speed] {
            button.target = self
            button.action = #selector(openMenu(_:))
            button.controlSize = .small
            button.bezelStyle = .rounded
            button.font = .systemFont(ofSize: 11, weight: .medium)
            button.lineBreakMode = .byTruncatingTail
            addSubview(button)
        }
        role.toolTip = "Alternate sung lines between two singers"
        hints.toolTip = "Choose how much of the lyrics to show"
        speed.toolTip = "Playback speed"
        display.target = self
        display.action = #selector(togglePresentation)
        addSubview(display)
        presenting(false)
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func layout() {
        super.layout()
        let buttons = [role, hints, loop, speed, display]
        let gap: CGFloat = bounds.width < 305 ? 2 : 5
        let room = max(0, min(372, bounds.width - 12) - 4 * gap)
        let y = floor((bounds.height - 24) / 2)
        var x = floor((bounds.width - room - 4 * gap) / 2)
        let widths: [CGFloat] = [0.20, 0.255, 0.23, 0.20, 0.115]
        for (button, fraction) in zip(buttons, widths) {
            let width = floor(room * fraction)
            button.frame = NSRect(x: x, y: y, width: width, height: 24)
            x += width + gap
        }
    }

    func show(_ view: LyricsLookupSnapshot, playbackSpeed: Double) {
        generation = view.generation
        practice = view.practice ?? LyricsPractice()
        role.title = switch practice.role {
        case .solo: "Solo"
        case .duet: "Duet"
        case .a: "Part A"
        case .b: "Part B"
        }
        role.setAccessibilityLabel("Singers, \(role.title)")
        hints.title = switch practice.hints {
        case .words: "Words"
        case .initials: "Initials"
        case .rhythm: "Rhythm"
        case .fade: "Fade"
        }
        hints.setAccessibilityLabel("Lyrics hints, \(hints.title)")
        speed.title = String(format: "%.3g×", playbackSpeed)
        speed.setAccessibilityLabel("Playback speed, \(speed.title)")
        let guide = practice.guidePercent.map { " · Vocal guide \($0)%" } ?? ""
        loop.title = practice.pass.map { "Stop \($0)" } ?? "Loop"
        loop.toolTip = practice.pass.map { "Stop rehearsal · Pass \($0)" + guide } ?? "Loop a phrase"
        loop.setAccessibilityLabel(loop.toolTip)
        loop.bezelColor = practice.pass == nil ? nil : .controlAccentColor
    }

    func presenting(_ active: Bool) {
        display.contentTintColor = active ? .controlAccentColor : .secondaryLabelColor
        display.toolTip = active ? "Close Stage window" : "Present Stage on another display or in a separate window"
        display.setAccessibilityLabel(display.toolTip)
    }

    @objc private func togglePresentation() { onPresentation?() }

    @objc private func openMenu(_ button: NSButton) {
        if button === loop, practice.pass != nil {
            onCommand?(.lyrics(action: .endPhrase(generation: generation)))
            return
        }
        let menu = choices(for: button)
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: button.bounds.maxY), in: button)
    }

    func choices(for button: NSButton) -> NSMenu {
        let menu = NSMenu()
        menu.autoenablesItems = false
        func add(_ title: String, _ command: Command, selected: Bool = false, enabled: Bool = true) {
            let item = NSMenuItem(title: title, action: #selector(choose(_:)), keyEquivalent: "")
            item.target = self
            item.representedObject = Choice(generation: generation, command: command)
            item.state = selected ? .on : .off
            item.isEnabled = enabled
            menu.addItem(item)
        }
        if button === role {
            let titles = ["Solo", "Duet · Alternate A and B", "Practise A · Keep B visible", "Practise B · Keep A visible"]
            for (value, title) in zip(LyricsRole.allCases, titles) {
                add(title, .lyrics(action: .practice(generation: generation, role: value, hints: practice.hints)),
                    selected: practice.role == value)
            }
        } else if button === hints {
            let titles = ["All words", "First letters", "Rhythm only", "Fade on repeat · Words → Initials → Rhythm"]
            for (value, title) in zip(LyricsHints.allCases, titles) {
                add(title, .lyrics(action: .practice(generation: generation, role: practice.role, hints: value)),
                    selected: practice.hints == value)
            }
        } else if button === loop {
            let first = visibleLine?()
            let available = canGuide?() == true
            for count in [1, 2, 4] {
                add(count == 1 ? "Loop this line" : "Loop \(count) lines",
                    .lyrics(action: .loopPhrase(generation: generation, firstLine: first ?? 0, lineCount: count, guide: false)),
                    enabled: first != nil)
            }
            menu.addItem(.separator())
            let title = available ? "2 lines · Vocal guide 50% → 25% → Off" : "Vocal guide requires both stems in Karaoke"
            add(title, .lyrics(action: .loopPhrase(generation: generation, firstLine: first ?? 0, lineCount: 2, guide: true)),
                enabled: available && first != nil)
        } else if button === speed {
            for choice in speeds?() ?? [] {
                add(choice.label, .setSpeed(speed: choice.speed), selected: choice.selected)
            }
        }
        return menu
    }

    @objc func choose(_ item: NSMenuItem) {
        guard item.isEnabled, let choice = item.representedObject as? Choice,
              generation == choice.generation, !isHidden else { return }
        onCommand?(choice.command)
    }
}

/// A second view of the main Stage's already-resolved frame. This window
/// has no session, audio, timer, transport controls or persistent frame state.
final class LyricsPresentationWindow: NSWindow {
    let stage = LyricsStageView()
    var onDismiss: (() -> Void)?

    init() {
        super.init(contentRect: NSRect(x: 0, y: 0, width: 960, height: 540),
                   styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
                   backing: .buffered, defer: false)
        title = "Karaoke Stage"
        titleVisibility = .hidden
        titlebarAppearsTransparent = true
        isReleasedWhenClosed = false
        isMovableByWindowBackground = true
        collectionBehavior = [.fullScreenPrimary]
        appearance = NSAppearance(named: .darkAqua)
        backgroundColor = .black
        contentMinSize = NSSize(width: 320, height: 180)
        contentView = stage
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func present(from owner: NSWindow?) {
        if let second = NSScreen.screens.first(where: { $0 != (owner?.screen ?? NSScreen.main) }) {
            setFrame(second.visibleFrame, display: false)
        } else {
            center()
        }
        makeKeyAndOrderFront(nil)
    }

    override func cancelOperation(_ sender: Any?) { close() }

    override func close() {
        stage.clear()
        onDismiss?()
        super.close()
    }
}
