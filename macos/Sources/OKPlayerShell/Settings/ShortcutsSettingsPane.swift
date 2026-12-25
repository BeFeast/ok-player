import AppKit

final class ShortcutsSettingsPane: NSView, NSSearchFieldDelegate {
    let searchField = NSSearchField()
    let resetAllButton = NSButton(title: "Reset All…", target: nil, action: nil)
    let problemLabel = NSTextField(wrappingLabelWithString: "")
    private let emptyLabel = NSTextField(labelWithString: "No matching shortcuts")
    private let list = NSStackView()
    private var rows: [ShortcutSettingsRow] = []
    private weak var recorder: ShortcutRecorderButton?
    /// A recorder is waiting for a key.
    var isRecording: Bool { recorder != nil }
    private var monitor: Any?
    var onEdit: ((ShortcutEdit) -> Void)?
    /// The question of Reset All, while it is open.
    private(set) var resetAlert: NSAlert?
    /// A test can answer the question in place of the sheet.
    var answerReset: ((NSAlert, @escaping (NSApplication.ModalResponse) -> Void) -> Void)?

    var visibleActions: [String] { rows.filter { !$0.isHidden }.map(\.binding.action) }

    init(rows: [ShortcutRow]) {
        super.init(frame: .zero)
        let panel = SettingsStyle.group()
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        searchField.placeholderString = "Search commands or keys"
        searchField.controlSize = .large
        searchField.setAccessibilityLabel("Search shortcuts")
        searchField.delegate = self
        resetAllButton.target = self
        resetAllButton.action = #selector(resetAll)
        resetAllButton.setAccessibilityLabel("Reset all keyboard shortcuts")
        problemLabel.textColor = PaletteRole.danger.color
        emptyLabel.textColor = .secondaryLabelColor
        list.orientation = .vertical
        list.alignment = .leading
        list.spacing = 0

        let controls = NSStackView(views: [searchField, resetAllButton])
        controls.spacing = 8
        resetAllButton.setContentHuggingPriority(.required, for: .horizontal)
        let column = NSStackView(views: [controls, problemLabel, emptyLabel, list])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 15
        column.translatesAutoresizingMaskIntoConstraints = false
        panel.addSubview(column)
        NSLayoutConstraint.activate([
            panel.leadingAnchor.constraint(equalTo: leadingAnchor),
            panel.trailingAnchor.constraint(equalTo: trailingAnchor),
            panel.topAnchor.constraint(equalTo: topAnchor),
            panel.bottomAnchor.constraint(equalTo: bottomAnchor),
            column.leadingAnchor.constraint(equalTo: panel.leadingAnchor, constant: 14),
            column.trailingAnchor.constraint(equalTo: panel.trailingAnchor, constant: -14),
            column.topAnchor.constraint(equalTo: panel.topAnchor, constant: 14),
            column.bottomAnchor.constraint(equalTo: panel.bottomAnchor, constant: -14),
            controls.widthAnchor.constraint(equalTo: column.widthAnchor),
            problemLabel.widthAnchor.constraint(equalTo: column.widthAnchor),
            list.widthAnchor.constraint(equalTo: column.widthAnchor)
        ])
        show(rows)
    }

    required init?(coder: NSCoder) { fatalError("Use init(rows:)") }

    deinit {
        if let monitor { NSEvent.removeMonitor(monitor) }
    }

    func show(_ bindings: [ShortcutRow]) {
        cancelRecording()
        if rows.map(\.binding.action) != bindings.map(\.action) {
            rows.forEach { $0.removeFromSuperview() }
            rows = bindings.map { binding in
                let row = ShortcutSettingsRow(binding)
                for button in [row.primary, row.secondary] {
                    button.target = self
                    button.action = #selector(beginRecording(_:))
                    button.onResign = { [weak self, weak button] in
                        if let button, self?.recorder === button { self?.cancelRecording() }
                    }
                }
                row.onEdit = { [weak self] edit in
                    self?.cancelRecording()
                    self?.onEdit?(edit)
                }
                list.addArrangedSubview(row)
                row.widthAnchor.constraint(equalTo: list.widthAnchor).isActive = true
                return row
            }
        }
        for (row, binding) in zip(rows, bindings) { row.show(binding) }
        filterRows()
    }

    func showProblem(_ message: String) {
        if let recorder, let row = rows.first(where: { $0.binding.action == recorder.actionID }) {
            row.showProblem(message)
        } else {
            problemLabel.stringValue = message
            problemLabel.isHidden = false
        }
    }

    func recordButton(for action: String, slot: ShortcutSlot) -> NSButton? {
        guard let row = rows.first(where: { $0.binding.action == action }) else { return nil }
        return slot == .primary ? row.primary : row.secondary
    }

    func rowProblem(for action: String) -> String? {
        rows.first { $0.binding.action == action }?.visibleProblem
    }

    func resetButton(for action: String) -> NSButton? {
        rows.first { $0.binding.action == action }?.resetButton
    }

    func controlTextDidChange(_ notification: Notification) {
        cancelRecording()
        filterRows()
    }

    private func filterRows() {
        let query = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        for row in rows {
            let binding = row.binding
            let chords = [binding.primary, binding.secondary].compactMap { $0 }
            let terms = [binding.label, binding.action, binding.command]
                + chords.flatMap { [$0.label, $0.macOSHint] }
            row.isHidden = !query.isEmpty && !terms.contains { $0.localizedCaseInsensitiveContains(query) }
        }
        emptyLabel.isHidden = !visibleActions.isEmpty
    }

    @objc private func beginRecording(_ button: ShortcutRecorderButton) {
        let alreadyRecording = recorder === button
        cancelRecording()
        guard !alreadyRecording, window?.makeFirstResponder(button) == true else { return }
        recorder = button
        button.title = "Press keys"
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            self?.capture(event) == true ? nil : event
        }
    }

    func capture(_ event: NSEvent) -> Bool {
        guard event.type == .keyDown, let window, event.windowNumber == window.windowNumber,
              let recorder, window.firstResponder === recorder else { return false }
        guard !event.isARepeat else { return true }
        guard let press = KeyPress(event: event) else {
            showProblem("Choose a non-modifier key.")
            return true
        }
        if press.key == "Escape", press.modifiers == ShortcutModifiers() {
            cancelRecording()
            return true
        }
        if press.key == "Tab", press.modifiers == ShortcutModifiers(shift: press.modifiers.shift) {
            cancelRecording()
            return false
        }
        let chord = ShortcutChord(key: press.key, modifiers: press.modifiers, label: press.key)
        onEdit?(.assign(action: recorder.actionID, slot: recorder.slot, chord: chord))
        return true
    }

    func cancelRecording() {
        recorder?.restoreTitle()
        recorder = nil
        if let monitor {
            NSEvent.removeMonitor(monitor)
            self.monitor = nil
        }
        problemLabel.isHidden = true
        rows.forEach { $0.showProblem(nil) }
    }

    /// It also changes the shortcuts a search hides, so the viewer is asked first.
    @objc private func resetAll() {
        cancelRecording()
        guard let window, resetAlert == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Reset all shortcuts?"
        alert.informativeText = "Every shortcut goes back to its default."
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\r"
        let reset = alert.addButton(withTitle: "Reset All")
        reset.hasDestructiveAction = true
        reset.keyEquivalent = ""
        resetAlert = alert
        if let answerReset {
            answerReset(alert) { [weak self] response in self?.finishReset(response) }
        } else {
            alert.beginSheetModal(for: window) { [weak self] response in self?.finishReset(response) }
        }
    }

    private func finishReset(_ response: NSApplication.ModalResponse) {
        resetAlert = nil
        if response == .alertSecondButtonReturn { onEdit?(.resetAll) }
    }
}

private final class ShortcutRecorderButton: NSButton {
    let actionID: String
    let slot: ShortcutSlot
    var restingTitle = ""
    var onResign: (() -> Void)?

    init(action: String, slot: ShortcutSlot) {
        actionID = action
        self.slot = slot
        super.init(frame: .zero)
        bezelStyle = .rounded
        controlSize = .regular
        font = .monospacedSystemFont(ofSize: 12, weight: .medium)
        widthAnchor.constraint(greaterThanOrEqualToConstant: 73).isActive = true
        setContentCompressionResistancePriority(.required, for: .horizontal)
        setContentHuggingPriority(.defaultHigh, for: .horizontal)
    }

    required init?(coder: NSCoder) { fatalError("Use init(action:slot:)") }
    override var acceptsFirstResponder: Bool { isEnabled }

    override func resignFirstResponder() -> Bool {
        guard super.resignFirstResponder() else { return false }
        onResign?()
        return true
    }

    func restoreTitle() { title = restingTitle }
}

private final class ShortcutSettingsRow: NSView {
    private(set) var binding: ShortcutRow
    let primary: ShortcutRecorderButton
    let secondary: ShortcutRecorderButton
    let resetButton = NSButton(title: "Reset", target: nil, action: nil)
    private let clear = NSButton(title: "×", target: nil, action: nil)
    private let problem = NSTextField(wrappingLabelWithString: "")
    var onEdit: ((ShortcutEdit) -> Void)?
    var visibleProblem: String? { problem.isHidden ? nil : problem.stringValue }

    init(_ binding: ShortcutRow) {
        self.binding = binding
        primary = ShortcutRecorderButton(action: binding.action, slot: .primary)
        secondary = ShortcutRecorderButton(action: binding.action, slot: .secondary)
        super.init(frame: .zero)

        let title = NSTextField(labelWithString: binding.label)
        title.lineBreakMode = .byTruncatingTail
        title.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        for button in [resetButton, clear] {
            button.controlSize = .small
            button.setContentHuggingPriority(.required, for: .horizontal)
        }
        for (button, image) in [(clear, "xmark.circle"), (resetButton, "arrow.counterclockwise")] {
            button.image = NSImage(systemSymbolName: image, accessibilityDescription: nil)
            button.imagePosition = .imageOnly
            button.isBordered = false
            button.widthAnchor.constraint(equalToConstant: 26).isActive = true
            button.heightAnchor.constraint(equalToConstant: 26).isActive = true
        }
        resetButton.toolTip = "Reset \(binding.label)"
        resetButton.target = self
        resetButton.action = #selector(resetRow)
        resetButton.setAccessibilityLabel("Reset \(binding.label)")
        clear.target = self
        clear.action = #selector(clearSecondary)
        clear.toolTip = "Clear secondary shortcut"
        clear.setAccessibilityLabel("Clear secondary shortcut for \(binding.label)")
        problem.textColor = PaletteRole.danger.color

        let line = SettingsStyle.divider()
        let fields = NSStackView(views: [title, primary, secondary, clear, resetButton])
        fields.distribution = .fill
        fields.spacing = 7
        resetButton.trailingAnchor.constraint(equalTo: fields.trailingAnchor).isActive = true
        fields.heightAnchor.constraint(greaterThanOrEqualToConstant: 37).isActive = true
        let stack = NSStackView(views: [fields, problem, line])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 3
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: topAnchor), stack.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor), stack.trailingAnchor.constraint(equalTo: trailingAnchor),
            fields.widthAnchor.constraint(equalTo: stack.widthAnchor),
            line.widthAnchor.constraint(equalTo: stack.widthAnchor),
            problem.widthAnchor.constraint(equalTo: stack.widthAnchor)
        ])
        show(binding)
        showProblem(nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(_:)") }

    func show(_ binding: ShortcutRow) {
        self.binding = binding
        for (button, name, chord) in [(primary, "Primary", binding.primary), (secondary, "Secondary", binding.secondary)] {
            button.restingTitle = chord?.macOSHint ?? (button.slot == .primary ? "Record…" : "Add…")
            button.restoreTitle()
            button.toolTip = "\(name) shortcut for \(binding.label)"
            button.setAccessibilityLabel("\(name) shortcut for \(binding.label), \(chord?.label ?? "unassigned")")
        }
        clear.isEnabled = binding.secondary != nil
    }

    func showProblem(_ message: String?) {
        problem.stringValue = message ?? ""
        problem.isHidden = message == nil
    }

    @objc private func resetRow() { onEdit?(.reset(action: binding.action)) }
    @objc private func clearSecondary() { onEdit?(.clearSecondary(action: binding.action)) }
}
