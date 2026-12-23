import AppKit

protocol RemotePairingPresenting: AnyObject {
    func close()
}

/// The six digits over the player window while a phone pairs. It floats and takes no
/// focus: whoever holds the phone reads it, and the app in front keeps its keyboard.
final class RemotePairingPanel: NSObject, RemotePairingPresenting, NSWindowDelegate {
    private final class Panel: NSPanel {
        var onCancel: () -> Void = {}
        override func cancelOperation(_ sender: Any?) { onCancel() }
    }

    private let panel = Panel(contentRect: NSRect(x: 0, y: 0, width: 380, height: 230),
                              styleMask: [.titled, .closable, .nonactivatingPanel], backing: .buffered, defer: true)
    var window: NSPanel { panel }
    let introLabel: NSTextField
    let codeLabel: NSTextField
    let expiryLabel: NSTextField
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)
    private let onCancel: () -> Void
    private var secondsLeft: Int
    private var countdown: Timer?
    private var finished = false

    /// `onCancel` also reports an expired code. `close()` does not call it.
    init(_ prompt: PairingPrompt, onCancel: @escaping () -> Void) {
        // Plain text on purpose: the phone chose this name.
        introLabel = NSTextField(wrappingLabelWithString:
            "“\(prompt.clientName)” wants to control OK Player. Enter this code on the phone.")
        codeLabel = NSTextField(labelWithString: Self.grouped(prompt.code))
        expiryLabel = NSTextField(labelWithString: Self.expiry(prompt.expiresIn))
        secondsLeft = prompt.expiresIn
        self.onCancel = onCancel
        super.init()
        build(code: prompt.code)
        let timer = Timer(timeInterval: 1, repeats: true) { [weak self] _ in self?.countDown() }
        RunLoop.main.add(timer, forMode: .common)
        countdown = timer
    }

    deinit { countdown?.invalidate() }

    static func grouped(_ code: String) -> String {
        let half = code.count / 2
        return "\(code.prefix(half)) \(code.dropFirst(half))"
    }

    static func expiry(_ seconds: Int) -> String { "The code expires in \(seconds) s." }

    /// Show it in the middle of `parent`, also over its fullscreen Space.
    func present(over parent: NSWindow) {
        panel.appearance = parent.effectiveAppearance
        panel.layoutIfNeeded()
        let frame = parent.frame
        panel.setFrameOrigin(NSPoint(x: frame.midX - panel.frame.width / 2, y: frame.midY - panel.frame.height / 2))
        panel.orderFrontRegardless()
    }

    func close() {
        guard !finished else { return }
        finished = true
        countdown?.invalidate()
        countdown = nil
        panel.delegate = nil
        panel.orderOut(nil)
    }

    func countDown() {
        secondsLeft = max(0, secondsLeft - 1)
        expiryLabel.stringValue = Self.expiry(secondsLeft)
        if secondsLeft == 0 { cancel() }
    }

    func windowWillClose(_ notification: Notification) { cancel() }

    @objc private func cancel() {
        guard !finished else { return }
        close()
        onCancel()
    }

    private func build(code: String) {
        panel.title = "Pair a Phone"
        panel.level = .floating
        panel.isReleasedWhenClosed = false
        panel.hidesOnDeactivate = false
        panel.becomesKeyOnlyIfNeeded = true
        panel.collectionBehavior = [.fullScreenAuxiliary, .moveToActiveSpace]
        panel.standardWindowButton(.miniaturizeButton)?.isHidden = true
        panel.standardWindowButton(.zoomButton)?.isHidden = true
        panel.delegate = self
        panel.onCancel = { [weak self] in self?.cancel() }

        introLabel.font = .systemFont(ofSize: 13)
        codeLabel.font = .monospacedDigitSystemFont(ofSize: 44, weight: .bold)
        codeLabel.alignment = .center
        // One digit at a time, not "one hundred twenty-three thousand".
        codeLabel.setAccessibilityLabel("Pairing code \(code.map(String.init).joined(separator: " "))")
        expiryLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .regular)
        expiryLabel.textColor = .secondaryLabelColor
        cancelButton.bezelStyle = .rounded
        cancelButton.target = self
        cancelButton.action = #selector(cancel)

        let footer = NSStackView(views: [expiryLabel, NSView(), cancelButton])
        footer.alignment = .centerY
        let content = NSView()
        SettingsStyle.column([introLabel, codeLabel, footer], in: content, inset: 20, spacing: 16)
        content.widthAnchor.constraint(equalToConstant: 380).isActive = true
        panel.contentView = content
        panel.setContentSize(content.fittingSize)
    }
}
