import AppKit
import UniformTypeIdentifiers

/// Non-modal panel for searching cues in a supported external SRT, ASS or LRC subtitle track.
/// Parsing, matching, delay-compensated seeking and cue sync stay in the Rust session.
@MainActor
final class SubtitleSearchPanel: NSPanel, NSSearchFieldDelegate {
    let queryField = NSSearchField()
    let searchButton = NSButton(title: "Search", target: nil, action: nil)
    let undoSyncButton = NSButton(title: "Undo Sync  ⌥⌘Z", target: nil, action: nil)
    let closeButton = NSButton(title: "Close", target: nil, action: nil)
    let statusLabel = NSTextField(wrappingLabelWithString: "Enter subtitle text")
    private let resultsStack = NSStackView()
    private(set) var resultButtons: [NSButton] = []
    private(set) var syncButtons: [NSButton] = []
    private(set) var anchorControls: [(a: NSButton, b: NSButton)] = []
    private(set) var matches: [SubtitleCueMatchView] = []
    private var undoContext: SubtitleCueContext? {
        didSet { undoSyncButton.isEnabled = undoContext != nil }
    }

    var performSearch: ((String) -> SubtitleSearchView?)?
    var performSync: ((SubtitleAction) -> SubtitleActionResult)?
    var chooseCopy: ((@escaping (URL?) -> Void) -> Void)?
    var onSelectMatch: ((SubtitleCueMatchView) -> Void)?
    var onClose: (() -> Void)?

    init() {
        super.init(
            contentRect: NSRect(x: 0, y: 0, width: 620, height: 350),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        title = "Search Subtitles"
        isReleasedWhenClosed = false
        backgroundColor = .windowBackgroundColor
        build()
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func showInitial() {
        queryField.stringValue = ""
        undoContext = nil
        rebuildResults(status: "Enter subtitle text", matches: [])
        if let initial = performSearch?("") {
            rebuildResults(status: initial.status, matches: initial.matches)
        }
        makeFirstResponder(queryField)
    }

    func controlTextDidChange(_ notification: Notification) {
        if !matches.isEmpty {
            rebuildResults(status: "Press Return to search", matches: [])
        }
    }

    @objc func runSearch() {
        let query = queryField.stringValue
        guard let result = performSearch?(query) else {
            rebuildResults(status: "Subtitle search is unavailable", matches: [])
            return
        }
        rebuildResults(status: result.status, matches: result.matches)
    }

    @objc func closePanel() { close() }

    override func close() {
        parent?.removeChildWindow(self)
        super.close()
        onClose?()
    }

    override func cancelOperation(_ sender: Any?) {
        closePanel()
    }

    private func rebuildResults(status: String, matches: [SubtitleCueMatchView]) {
        self.matches = matches
        if let context = matches.first?.context, context != undoContext { undoContext = nil }
        statusLabel.stringValue = status
        for view in resultsStack.arrangedSubviews {
            resultsStack.removeArrangedSubview(view)
            view.removeFromSuperview()
        }
        syncButtons = []
        anchorControls = []
        resultButtons = matches.enumerated().map { index, match in
            let button = NSButton(title: "\(match.timestampLabel)  \(match.text)", target: self, action: #selector(selectMatch(_:)))
            button.tag = index
            button.alignment = .left
            button.isBordered = false
            button.bezelStyle = .inline
            button.heightAnchor.constraint(equalToConstant: 30).isActive = true
            button.toolTip = match.text
            let line = NSMutableAttributedString(string: match.timestampLabel + "   ", attributes: [
                .font: NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium),
                .foregroundColor: NSColor.secondaryLabelColor,
            ])
            line.append(NSAttributedString(string: match.text, attributes: [
                .font: NSFont.systemFont(ofSize: 13), .foregroundColor: NSColor.labelColor,
            ]))
            button.attributedTitle = line
            button.lineBreakMode = .byTruncatingTail
            button.toolTip = "Jump to \(match.timestampLabel)  \(match.text)"
            button.setAccessibilityLabel(button.toolTip)
            button.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            button.setContentHuggingPriority(.defaultLow, for: .horizontal)

            let sync = NSButton(title: "This Line Is Playing Now", target: self, action: #selector(syncMatch(_:)))
            sync.tag = index
            sync.bezelStyle = .rounded
            sync.setContentCompressionResistancePriority(.required, for: .horizontal)
            sync.setAccessibilityLabel("This line is playing now, \(match.timestampLabel) \(match.text)")
            sync.toolTip = "Align this subtitle with the current playback position without jumping."
            if index < 9 {
                sync.keyEquivalent = String(index + 1)
                sync.keyEquivalentModifierMask = .command
                sync.title += "  ⌘\(index + 1)"
            }
            syncButtons.append(sync)
            func anchor(_ letter: String, _ hint: String) -> NSButton {
                let anchor = NSButton(title: letter, target: self, action: #selector(setAnchor(_:)))
                anchor.tag = index
                anchor.bezelStyle = .rounded
                anchor.toolTip = hint
                anchor.setAccessibilityLabel("\(hint) \(match.timestampLabel) \(match.text)")
                anchor.setContentCompressionResistancePriority(.required, for: .horizontal)
                return anchor
            }
            let a = anchor("A", "Mark the first line at the current playback position.")
            let b = anchor("B", "Mark a later line now and save a corrected plain SRT copy.")
            anchorControls.append((a, b))
            let row = NSStackView(views: [button, sync, a, b])
            row.translatesAutoresizingMaskIntoConstraints = false
            row.orientation = .horizontal
            row.alignment = .centerY
            row.spacing = 8
            resultsStack.addArrangedSubview(row)
            row.widthAnchor.constraint(equalTo: resultsStack.widthAnchor).isActive = true
            return button
        }
        if let first = resultButtons.first {
            contentView?.layoutSubtreeIfNeeded()
            first.scrollToVisible(first.bounds)
        }
    }

    @objc private func selectMatch(_ sender: NSButton) {
        guard resultButtons.indices.contains(sender.tag), resultButtons[sender.tag] === sender else { return }
        onSelectMatch?(matches[sender.tag])
    }

    @objc private func syncMatch(_ sender: NSButton) {
        guard syncButtons.indices.contains(sender.tag), syncButtons[sender.tag] === sender else { return }
        let match = matches[sender.tag]
        runSync(.syncCue(cueIndex: match.cueIndex, context: match.context), undo: match.context)
    }

    @objc private func undoSync() {
        guard let undoContext else { return }
        runSync(.undoCueSync(context: undoContext), undo: nil)
    }

    @objc private func setAnchor(_ sender: NSButton) {
        guard anchorControls.indices.contains(sender.tag) else { return }
        let pair = anchorControls[sender.tag]
        guard sender === pair.a || sender === pair.b else { return }
        let match = matches[sender.tag]
        let action = SubtitleAction.driftAnchor(cueIndex: match.cueIndex, context: match.context,
                                               first: sender === pair.a)
        runSync(action, undo: undoContext)
    }

    private func saveCopy(_ text: String) {
        let save: (URL?) -> Void = { [weak self] url in
            guard let self, let url, url.isFileURL else { return }
            do {
                try Data(text.utf8).write(to: url, options: .withoutOverwriting)
                statusLabel.stringValue = "Saved \(url.lastPathComponent). Add the copy to try it with delay set to zero."
            } catch {
                statusLabel.stringValue = "Could not save the copy. Choose a new, writable filename."
            }
        }
        if let chooseCopy {
            chooseCopy(save)
            return
        }
        let panel = NSSavePanel()
        panel.title = "Save Retimed Subtitles"
        panel.message = "Plain SRT with corrected times. Choose a new filename. Existing files are kept."
        panel.nameFieldStringValue = "Retimed.srt"
        if let type = UTType(filenameExtension: "srt") { panel.allowedContentTypes = [type] }
        panel.beginSheetModal(for: self) { result in save(result == .OK ? panel.url : nil) }
    }

    private func runSync(_ action: SubtitleAction, undo: SubtitleCueContext?) {
        switch performSync?(action) {
        case .retimedSrt(let text)?:
            saveCopy(text)
        case .done(let message, _)?:
            undoContext = undo
            statusLabel.stringValue = message
        case .unchanged(let message, _)?, .failed(let message)?:
            // A repeat at the same paused frame must leave the original undo available.
            statusLabel.stringValue = message
        case .unavailable(let message)?:
            if undo == nil { undoContext = nil }
            statusLabel.stringValue = message
        case nil:
            statusLabel.stringValue = "Subtitle sync is unavailable"
        }
    }

    private func build() {
        let root = PlayerCanvas()
        root.translatesAutoresizingMaskIntoConstraints = false
        contentView = root

        let heading = NSTextField(labelWithString: "Search Subtitles")
        let header = PlayerSheet.heading(heading, symbol: "captions.bubble", in: self)

        queryField.placeholderString = "Find text in subtitles"
        queryField.sendsWholeSearchString = true
        queryField.setAccessibilityLabel("Cue text")
        queryField.delegate = self
        queryField.target = self
        queryField.action = #selector(runSearch)

        searchButton.bezelStyle = .rounded
        searchButton.keyEquivalent = "\r"
        searchButton.target = self
        searchButton.action = #selector(runSearch)
        searchButton.setAccessibilityLabel("Search")

        undoSyncButton.bezelStyle = .rounded
        undoSyncButton.target = self
        undoSyncButton.action = #selector(undoSync)
        undoSyncButton.keyEquivalent = "z"
        undoSyncButton.keyEquivalentModifierMask = [.command, .option]
        undoSyncButton.toolTip = "Restore the previous subtitle delay (⌥⌘Z)"
        undoSyncButton.setAccessibilityLabel("Undo subtitle sync")
        undoSyncButton.isEnabled = false

        closeButton.bezelStyle = .rounded
        closeButton.keyEquivalent = "\u{1b}"
        closeButton.target = self
        closeButton.action = #selector(closePanel)
        closeButton.setAccessibilityLabel("Close")

        let queryRow = NSStackView(views: [queryField, searchButton])
        queryRow.orientation = .horizontal
        queryRow.alignment = .centerY
        queryRow.spacing = 8

        statusLabel.font = .systemFont(ofSize: 12)
        statusLabel.textColor = .secondaryLabelColor

        resultsStack.orientation = .vertical
        resultsStack.alignment = .leading
        resultsStack.spacing = 2
        resultsStack.translatesAutoresizingMaskIntoConstraints = false

        let scroll = NSScrollView()
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.documentView = resultsStack
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.heightAnchor.constraint(greaterThanOrEqualToConstant: 150).isActive = true

        let driftHint = NSTextField(labelWithString: "Fix drift · mark A, then B to save a new SRT")
        driftHint.font = .systemFont(ofSize: 11)
        driftHint.textColor = .secondaryLabelColor
        let footer = NSStackView(views: [undoSyncButton, NSView(), driftHint, NSView(), closeButton])
        footer.orientation = .horizontal
        footer.alignment = .centerY

        let stack = NSStackView(views: [header, queryRow, statusLabel, scroll, footer])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 10
        stack.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(stack)

        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 16),
            stack.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -16),
            stack.topAnchor.constraint(equalTo: root.topAnchor, constant: 14),
            stack.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -14),
            queryRow.widthAnchor.constraint(equalTo: stack.widthAnchor),
            statusLabel.widthAnchor.constraint(equalTo: stack.widthAnchor),
            scroll.widthAnchor.constraint(equalTo: stack.widthAnchor),
            resultsStack.widthAnchor.constraint(equalTo: scroll.contentView.widthAnchor),
            footer.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
    }
}
