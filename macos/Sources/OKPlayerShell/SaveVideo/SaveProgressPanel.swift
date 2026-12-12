import AppKit

/// Non-modal AppKit progress window for an in-flight Save Video operation.
/// Renders only the portable stage label, progress fraction, destination filename,
/// and cancel control reported by the Rust session.
final class SaveProgressPanel: NSObject, NSWindowDelegate {
    let window = NSPanel(
        contentRect: NSRect(x: 0, y: 0, width: 420, height: 162),
        styleMask: [.titled, .closable],
        backing: .buffered,
        defer: false
    )
    let headingLabel = NSTextField(labelWithString: "Save Video")
    let titleLabel = NSTextField(wrappingLabelWithString: "")
    let destinationLabel = NSTextField(labelWithString: "")
    let stageLabel = NSTextField(labelWithString: "")
    let progressBar = NSProgressIndicator()
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)

    private(set) var activeJobId: UInt64?
    private(set) var currentPhase: SaveVideoPhase = .idle
    private(set) var currentTargetPath: String = ""
    private var canCancel = true
    private weak var hostWindow: NSWindow?
    private let onCancel: () -> Void

    init(hostWindow: NSWindow? = nil, onCancel: @escaping () -> Void) {
        self.hostWindow = hostWindow
        self.onCancel = onCancel
        super.init()
        buildUI()
    }

    func update(
        jobId: UInt64,
        phase: SaveVideoPhase,
        title: String,
        targetPath: String,
        stage: String,
        fraction: Double?,
        canCancel: Bool,
        host: NSWindow?
    ) {
        activeJobId = jobId
        currentPhase = phase
        currentTargetPath = targetPath
        self.canCancel = canCancel

        titleLabel.stringValue = title
        let file = URL(fileURLWithPath: targetPath)
        titleLabel.toolTip = title
        titleLabel.isHidden = title.isEmpty || title == file.lastPathComponent ||
            title == file.deletingPathExtension().lastPathComponent
        destinationLabel.stringValue = file.lastPathComponent
        destinationLabel.toolTip = targetPath
        stageLabel.stringValue = stage
        cancelButton.isEnabled = canCancel

        if let fraction {
            if progressBar.isIndeterminate {
                progressBar.stopAnimation(nil)
                progressBar.isIndeterminate = false
            }
            progressBar.doubleValue = min(max(fraction, 0.0), 1.0) * 100.0
        } else {
            if !progressBar.isIndeterminate {
                progressBar.isIndeterminate = true
            }
            progressBar.startAnimation(nil)
        }

        if let host {
            hostWindow = host
            window.appearance = host.effectiveAppearance
        }
        relayoutHeight()
        presentIfNeeded()
    }

    func dismiss() {
        progressBar.stopAnimation(nil)
        activeJobId = nil
        currentPhase = .idle
        if let parent = window.parent {
            parent.removeChildWindow(window)
        }
        window.orderOut(nil)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if activeJobId != nil && canCancel {
            onCancel()
            return false
        }
        return true
    }

    @objc private func cancelClicked() {
        guard canCancel else { return }
        onCancel()
    }

    private func presentIfNeeded() {
        guard !window.isVisible else { return }
        if let host = hostWindow, host.isVisible {
            let hostFrame = host.frame
            let size = window.frame.size
            let x = hostFrame.midX - size.width / 2
            let y = hostFrame.midY - size.height / 2 + 20
            window.setFrameOrigin(NSPoint(x: x.rounded(), y: y.rounded()))
            if window.parent !== host {
                host.addChildWindow(window, ordered: .above)
            }
        } else {
            window.center()
        }
        window.orderFront(nil)
    }

    private func relayoutHeight() {
        guard let content = window.contentView else { return }
        content.layoutSubtreeIfNeeded()
        let targetHeight = max(134, ceil(content.fittingSize.height))
        if abs(content.frame.height - targetHeight) > 1 {
            window.setContentSize(NSSize(width: content.frame.width, height: targetHeight))
        }
    }

    private func buildUI() {
        window.title = "Save Video"
        window.delegate = self
        window.isReleasedWhenClosed = false
        window.isFloatingPanel = false
        window.hidesOnDeactivate = false
        if let hostWindow {
            window.appearance = hostWindow.effectiveAppearance
        }

        let root = PalettePanel(fill: SettingsStyle.canvas, border: .clear, radius: 0)
        window.contentView = root

        let header = PlayerSheet.heading(headingLabel, symbol: "arrow.down.circle", in: window)
        window.backgroundColor = SettingsStyle.canvas

        titleLabel.font = .systemFont(ofSize: 12)
        titleLabel.textColor = .secondaryLabelColor
        titleLabel.maximumNumberOfLines = 2
        titleLabel.preferredMaxLayoutWidth = 380

        destinationLabel.font = .systemFont(ofSize: 14, weight: .medium)
        destinationLabel.textColor = .labelColor
        destinationLabel.lineBreakMode = .byTruncatingMiddle
        destinationLabel.maximumNumberOfLines = 1
        destinationLabel.setAccessibilityLabel("Destination file")

        stageLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        stageLabel.textColor = .secondaryLabelColor
        stageLabel.lineBreakMode = .byTruncatingTail
        stageLabel.maximumNumberOfLines = 1
        stageLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        stageLabel.setAccessibilityLabel("Save progress status")

        progressBar.style = .bar
        progressBar.minValue = 0.0
        progressBar.maxValue = 100.0
        progressBar.isIndeterminate = true
        progressBar.controlSize = .regular

        cancelButton.bezelStyle = .rounded
        cancelButton.keyEquivalent = "\u{1b}"
        cancelButton.target = self
        cancelButton.action = #selector(cancelClicked)
        cancelButton.setAccessibilityLabel("Cancel save video")

        let actions = SettingsStyle.row([stageLabel], control: cancelButton)

        let stack = NSStackView(views: [
            header,
            destinationLabel,
            titleLabel,
            progressBar,
            actions,
        ])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.setCustomSpacing(14, after: header)
        stack.setCustomSpacing(4, after: destinationLabel)
        stack.setCustomSpacing(6, after: progressBar)
        stack.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(stack)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: root.topAnchor, constant: 16),
            stack.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            stack.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -16),
            titleLabel.widthAnchor.constraint(equalTo: stack.widthAnchor),
            destinationLabel.widthAnchor.constraint(equalTo: stack.widthAnchor),
            progressBar.widthAnchor.constraint(equalTo: stack.widthAnchor),
            actions.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
    }
}
