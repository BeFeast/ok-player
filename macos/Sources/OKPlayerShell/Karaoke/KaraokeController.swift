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
    /// The strip appeared or disappeared; the music layout reflows.
    var onStripVisibilityChange: (() -> Void)?
    /// Disconnected only by the `karaoke-stems` negative control so the verifier proves
    /// that cancelling a running job is checked live.
    var allowsCancel = true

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
        displayed = view
        strip.show(view)
        updateButton()
        if stripWasShown == strip.isHidden { onStripVisibilityChange?() }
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

/// One-line karaoke status under the music metadata: stage, progress and Cancel while a
/// job runs; the outcome with Try Again; or the Original / Karaoke switch when ready.
final class KaraokeStripView: NSView {
    static let height: CGFloat = 46

    let titleLabel = NSTextField(labelWithString: "")
    let detailLabel = NSTextField(labelWithString: "")
    let progressBar = NSProgressIndicator()
    let actionButton = NSButton(title: "Cancel", target: nil, action: nil)
    let modeControl = NSSegmentedControl(labels: ["Original", "Karaoke"], trackingMode: .selectOne,
                                         target: nil, action: nil)
    var onCancel: (() -> Void)?
    var onRetry: (() -> Void)?
    var onMode: ((KaraokeMode) -> Void)?
    private(set) var displayed = KaraokeSnapshot.empty

    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Karaoke")
        titleLabel.font = .systemFont(ofSize: 12, weight: .semibold)
        detailLabel.font = .systemFont(ofSize: 11)
        detailLabel.textColor = .secondaryLabelColor
        for label in [titleLabel, detailLabel] { label.lineBreakMode = .byTruncatingTail }
        progressBar.style = .bar
        progressBar.controlSize = .small
        progressBar.minValue = 0
        progressBar.maxValue = 1
        actionButton.controlSize = .small
        actionButton.bezelStyle = .rounded
        actionButton.target = self
        actionButton.action = #selector(actionPressed)
        modeControl.controlSize = .small
        modeControl.target = self
        modeControl.action = #selector(modeChanged)
        modeControl.setAccessibilityLabel("Karaoke audio")
        ([titleLabel, detailLabel, progressBar, actionButton, modeControl] as [NSView]).forEach(addSubview)
    }

    convenience init() { self.init(frame: .zero) }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ view: KaraokeSnapshot) {
        displayed = view
        isHidden = view.state == .unavailable || view.state == .idle
        titleLabel.stringValue = view.message ?? ""
        detailLabel.stringValue = view.detail ?? ""
        let running = view.state.isRunning
        progressBar.isHidden = !running
        if running {
            if let progress = view.progress {
                progressBar.stopAnimation(nil)
                progressBar.isIndeterminate = false
                progressBar.doubleValue = progress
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
        setAccessibilityValue([view.message, view.detail].compactMap { $0 }.joined(separator: ". "))
        needsLayout = true
    }

    override func layout() {
        super.layout()
        let trailingWidth: CGFloat = !modeControl.isHidden ? 150 : !actionButton.isHidden ? 84 : 0
        let textWidth = max(0, bounds.width - trailingWidth - (trailingWidth > 0 ? 8 : 0))
        titleLabel.frame = NSRect(x: 0, y: 2, width: textWidth, height: 16)
        let hasBar = !progressBar.isHidden
        progressBar.frame = NSRect(x: 0, y: 21, width: textWidth, height: 6)
        detailLabel.frame = NSRect(x: 0, y: hasBar ? 29 : 20, width: textWidth, height: 15)
        modeControl.frame = NSRect(x: bounds.width - 150, y: 9, width: 150, height: 24)
        actionButton.frame = NSRect(x: bounds.width - 84, y: 9, width: 84, height: 24)
    }

    @objc private func actionPressed() {
        if displayed.state.isRunning { onCancel?() } else { onRetry?() }
    }

    @objc private func modeChanged() {
        onMode?(modeControl.selectedSegment == 1 ? .instrumental : .original)
    }
}
