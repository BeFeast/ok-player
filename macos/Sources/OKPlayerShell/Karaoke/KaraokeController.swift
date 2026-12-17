import AppKit

/// Projects the shared Rust karaoke state (`Query.karaoke`, `Command.karaoke`,
/// `Event.karaokeChanged`) onto the Karaoke button and status strip of Compact Music.
final class KaraokeController: NSObject {
    static let commandID = "karaoke"

    let strip = KaraokeStripView()
    var query: ((Query) -> QueryResult?)?
    var dispatch: ((Command) -> DispatchResult)?
    /// A job turned ready with lyrics while the instrumental plays: open the lyrics panel.
    var onReadyWithLyrics: (() -> Void)?
    /// The strip appeared, disappeared or changed height; the music layout reflows.
    var onStripVisibilityChange: (() -> Void)?
    /// Disconnected only by the `karaoke-stems` negative control so the verifier proves
    /// that cancelling a running job is checked live.
    var allowsCancel = true
    /// Disconnected only by the `karaoke-vocal-blend` negative control so the verifier proves
    /// that the vocal level reaches the engine's audio graph.
    var allowsBlend = true

    private(set) var displayed = KaraokeSnapshot.empty

    weak var button: NSButton? {
        didSet {
            button?.target = self
            button?.action = #selector(buttonPressed)
            button?.setButtonType(.onOff)
            updateButton()
        }
    }

    override init() {
        super.init()
        strip.onCancel = { [weak self] in _ = self?.cancel() }
        strip.onRetry = { [weak self] in _ = self?.start() }
        strip.onMode = { [weak self] mode in _ = self?.setMode(mode) }
        strip.onVocalLevel = { [weak self] level in _ = self?.setVocalLevel(level) }
    }

    func sessionChanged(snapshot: SessionSnapshot, batch: EventBatch) {
        let relevant = batch.events.contains { event in
            switch event {
            case .karaokeChanged: return true
            case .snapshotChanged(let changes):
                return changes.contains { change in
                    if case .source = change { return true }
                    return false
                }
            default: return false
            }
        }
        if relevant || displayed.source != snapshot.source { refresh() }
    }

    func refresh() {
        guard case .karaoke(let view)? = query?(.karaoke) else { return }
        let wasReady = displayed.state == .ready && displayed.source == view.source
        let stripWasShown = !strip.isHidden
        let stripHeight = strip.preferredHeight
        displayed = view
        strip.show(view)
        updateButton()
        if stripWasShown == strip.isHidden || stripHeight != strip.preferredHeight { onStripVisibilityChange?() }
        if view.state == .ready && !wasReady && view.hasLyrics && view.mode == .instrumental {
            onReadyWithLyrics?()
        }
    }

    @objc private func buttonPressed() {
        _ = primaryAction()
    }

    /// The Karaoke button: start (or retry) a job, or switch between the instrumental and
    /// the original once karaoke is ready.
    @discardableResult
    func primaryAction() -> DispatchResult? {
        switch displayed.state {
        case .ready:
            return setMode(displayed.mode == .instrumental ? .original : .instrumental)
        case .idle, .failed, .cancelled:
            return start()
        default:
            updateButton()
            return nil
        }
    }

    @discardableResult
    func start() -> DispatchResult? {
        let result = dispatch?(.karaoke(action: .start))
        refresh()
        return result
    }

    @discardableResult
    func cancel() -> DispatchResult? {
        guard allowsCancel else { return nil }
        let result = dispatch?(.karaoke(action: .cancel))
        refresh()
        return result
    }

    @discardableResult
    func setMode(_ mode: KaraokeMode) -> DispatchResult? {
        let result = dispatch?(.karaoke(action: .setMode(mode: mode)))
        refresh()
        return result
    }

    @discardableResult
    func setVocalLevel(_ level: Int) -> DispatchResult? {
        guard allowsBlend else { return nil }
        let result = dispatch?(.karaoke(action: .setVocalLevel(level: max(0, min(100, level)))))
        refresh()
        return result
    }

    @discardableResult
    func configure(serviceUrl: String?, token: String?) -> DispatchResult {
        dispatch?(.karaoke(action: .configure(serviceUrl: serviceUrl, token: token)))
            ?? .rejected(reason: .noActiveMedia, message: "No playback session")
    }

    private func updateButton() {
        guard let button else { return }
        let state = displayed.state
        button.isEnabled = state != .unavailable && !state.isRunning
        let instrumental = state == .ready && displayed.mode == .instrumental
        button.state = instrumental ? .on : .off
        let label: String = switch state {
        case .ready: instrumental ? "Play Original Audio" : "Play Karaoke"
        case .failed, .cancelled: "Try Karaoke Again"
        default: "Karaoke"
        }
        if button.toolTip != label {
            button.toolTip = label
            button.setAccessibilityLabel(label)
        }
        button.contentTintColor = instrumental ? .controlAccentColor : .labelColor
    }
}

/// Keep job status, source selection and vocal level together, distinct from
/// the transport and its master volume below.
final class KaraokeStripView: NSView {
    static let height: CGFloat = 58
    static let blendRowHeight: CGFloat = 30

    private let symbol = NSImageView()
    let titleLabel = NSTextField(labelWithString: "")
    let detailLabel = NSTextField(labelWithString: "")
    let progressBar = NSProgressIndicator()
    let progressLabel = NSTextField(labelWithString: "")
    let actionButton = NSButton(title: "Cancel", target: nil, action: nil)
    let modeControl = NSSegmentedControl(labels: ["Original", "Karaoke"], trackingMode: .selectOne,
                                         target: nil, action: nil)
    let vocalLabel = NSTextField(labelWithString: "Vocals")
    let vocalSlider = NSSlider(value: 0, minValue: 0, maxValue: 100, target: nil, action: nil)
    let vocalValueLabel = NSTextField(labelWithString: "0%")
    let blendNoteLabel = NSTextField(wrappingLabelWithString: "")
    var onCancel: (() -> Void)?
    var onRetry: (() -> Void)?
    var onMode: ((KaraokeMode) -> Void)?
    var onVocalLevel: ((Int) -> Void)?

    /// Height the music layout gives the strip: one more row for the vocal level when ready.
    var preferredHeight: CGFloat {
        displayed.state == .ready ? Self.height + Self.blendRowHeight : Self.height
    }
    private(set) var displayed = KaraokeSnapshot.empty

    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Karaoke")
        symbol.setAccessibilityElement(false)
        symbol.symbolConfiguration = .init(pointSize: 14, weight: .semibold)
        titleLabel.font = .systemFont(ofSize: 12, weight: .semibold)
        titleLabel.textColor = .labelColor
        detailLabel.font = .systemFont(ofSize: 11)
        detailLabel.textColor = .secondaryLabelColor
        for label in [titleLabel, detailLabel] { label.lineBreakMode = .byTruncatingTail }
        progressLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        progressLabel.alignment = .right
        progressLabel.textColor = .secondaryLabelColor
        progressLabel.setAccessibilityElement(false)
        progressBar.style = .bar
        progressBar.setAccessibilityLabel("Karaoke progress")
        progressBar.controlSize = .small
        progressBar.minValue = 0
        progressBar.maxValue = 1
        actionButton.controlSize = .small
        actionButton.bezelStyle = .rounded
        actionButton.target = self
        actionButton.action = #selector(actionPressed)
        modeControl.controlSize = .small
        modeControl.segmentStyle = .rounded
        modeControl.target = self
        modeControl.action = #selector(modeChanged)
        modeControl.setAccessibilityLabel("Karaoke audio")
        vocalLabel.font = .systemFont(ofSize: 12, weight: .medium)
        vocalLabel.textColor = .secondaryLabelColor
        vocalValueLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        vocalValueLabel.alignment = .right
        blendNoteLabel.font = .systemFont(ofSize: 11)
        blendNoteLabel.textColor = .secondaryLabelColor
        blendNoteLabel.maximumNumberOfLines = 2
        vocalSlider.controlSize = .small
        // One change per gesture: every level rebuilds the engine's audio graph.
        vocalSlider.isContinuous = false
        vocalSlider.target = self
        vocalSlider.action = #selector(vocalLevelChanged)
        vocalSlider.setAccessibilityLabel("Vocal level")
        ([symbol, titleLabel, detailLabel, progressBar, progressLabel, actionButton, modeControl, vocalLabel, vocalSlider,
          vocalValueLabel, blendNoteLabel] as [NSView]).forEach(addSubview)
    }

    convenience init() { self.init(frame: .zero) }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ view: KaraokeSnapshot) {
        displayed = view
        isHidden = view.state == .unavailable || view.state == .idle
        titleLabel.stringValue = view.message ?? ""
        titleLabel.toolTip = view.message
        detailLabel.stringValue = view.detail ?? ""
        detailLabel.toolTip = view.detail
        detailLabel.isHidden = detailLabel.stringValue.isEmpty
        let running = view.state.isRunning
        progressBar.isHidden = !running
        progressLabel.isHidden = !running || view.progress == nil
        if running {
            if let progress = view.progress {
                progressBar.stopAnimation(nil)
                progressBar.isIndeterminate = false
                progressBar.doubleValue = progress
                progressLabel.stringValue = progress.formatted(.percent.precision(.fractionLength(0)))
            } else {
                progressBar.isIndeterminate = true
                progressBar.startAnimation(nil)
            }
        } else {
            progressBar.stopAnimation(nil)
        }
        let actionTitle: String? = running ? (view.canCancel ? "Cancel" : nil)
            : (view.state == .failed || view.state == .cancelled) && view.canStart ? "Try Again" : nil
        actionButton.isHidden = actionTitle == nil
        if let actionTitle, actionButton.title != actionTitle { actionButton.title = actionTitle }
        modeControl.isHidden = view.state != .ready
        modeControl.selectedSegment = view.mode == .instrumental ? 1 : 0
        let ready = view.state == .ready
        let icon = ready ? "music.mic" : view.state == .failed ? "exclamationmark.circle" : "waveform"
        symbol.image = NSImage(systemSymbolName: icon, accessibilityDescription: nil)
        symbol.contentTintColor = view.state == .failed ? .systemOrange : .controlAccentColor
        let blendShown = ready && view.hasVocals && view.blendNote == nil
        for control in [vocalLabel, vocalSlider, vocalValueLabel] as [NSView] { control.isHidden = !blendShown }
        vocalSlider.isEnabled = view.canBlend
        vocalValueLabel.textColor = view.canBlend ? .controlAccentColor : .secondaryLabelColor
        vocalSlider.integerValue = view.vocalLevel
        vocalValueLabel.stringValue = "\(view.vocalLevel)%"
        vocalSlider.setAccessibilityValueDescription("\(view.vocalLevel)%")
        blendNoteLabel.isHidden = !ready || view.blendNote == nil
        blendNoteLabel.stringValue = view.blendNote ?? ""
        blendNoteLabel.toolTip = view.blendNote
        setAccessibilityValue([view.message, view.detail].compactMap { $0 }.joined(separator: ". "))
        needsLayout = true
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        let path = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 13, yRadius: 13)
        let active = displayed.state == .ready && displayed.mode == .instrumental
        let tint = active ? NSColor.controlAccentColor : NSColor.labelColor
        tint.withAlphaComponent(active ? 0.08 : 0.045).setFill()
        path.fill()
        let contrast = NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast
        tint.withAlphaComponent(contrast ? 0.72 : 0.14).setStroke()
        path.lineWidth = 1
        path.stroke()
    }

    override func layout() {
        super.layout()
        let inset: CGFloat = 10
        let width = max(0, bounds.width - 2 * inset)
        let end = bounds.width - inset
        let modeWidth: CGFloat = max(142, ceil(modeControl.intrinsicContentSize.width))
        let actionWidth: CGFloat = max(82, ceil(actionButton.intrinsicContentSize.width) + 12)
        let trailingWidth: CGFloat = !modeControl.isHidden ? modeWidth : !actionButton.isHidden ? actionWidth : 0
        let textWidth = max(0, width - trailingWidth - (trailingWidth > 0 ? 8 : 0))
        let center: CGFloat = displayed.state == .ready ? 23 : Self.height / 2
        let hasBar = !progressBar.isHidden
        // A running job can have a long stage name. Keep the action underneath
        // so the title has the full width, even in the narrowest music window.
        let stacked = hasBar || !detailLabel.isHidden
        let controlsY: CGFloat = stacked ? 26 : center - 12
        let titleWidth = stacked ? width - (progressLabel.isHidden ? 0 : 42) : textWidth
        let titleY: CGFloat = stacked ? 6 : center - 9
        symbol.isHidden = titleWidth < titleLabel.intrinsicContentSize.width + 23
        let offset: CGFloat = symbol.isHidden ? 0 : 23
        symbol.frame = NSRect(x: inset, y: titleY, width: 18, height: 18)
        titleLabel.frame = NSRect(x: inset + offset, y: titleY, width: max(0, titleWidth - offset), height: 18)
        progressLabel.frame = NSRect(x: end - 40, y: 7, width: 40, height: 16)
        modeControl.frame = NSRect(x: end - modeWidth, y: controlsY, width: modeWidth, height: 24)
        actionButton.frame = NSRect(x: end - actionWidth, y: controlsY, width: actionWidth, height: 24)
        progressBar.frame = NSRect(x: inset, y: detailLabel.isHidden ? 35 : 26, width: textWidth, height: 6)
        detailLabel.frame = NSRect(x: inset, y: hasBar ? 34 : 30, width: textWidth, height: 16)

        let row: CGFloat = stacked ? 68 : 62
        vocalLabel.frame = NSRect(x: inset, y: row - 8, width: 46, height: 16)
        vocalValueLabel.frame = NSRect(x: end - 40, y: row - 8, width: 40, height: 16)
        vocalSlider.frame = NSRect(x: inset + 50, y: row - 11, width: max(0, width - 96), height: 22)
        blendNoteLabel.frame = NSRect(x: inset, y: row - 14, width: width, height: 28)
    }

    @objc private func actionPressed() {
        if displayed.state.isRunning { onCancel?() } else { onRetry?() }
    }

    @objc private func modeChanged() {
        onMode?(modeControl.selectedSegment == 1 ? .instrumental : .original)
    }

    @objc private func vocalLevelChanged() {
        // 5 % steps; the session clamps and persists.
        let level = Int((vocalSlider.doubleValue / 5).rounded()) * 5
        vocalValueLabel.stringValue = "\(level)%"
        onVocalLevel?(level)
    }
}
