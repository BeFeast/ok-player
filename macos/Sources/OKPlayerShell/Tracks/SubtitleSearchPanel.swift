import AppKit

/// Non-modal sheet/panel for searching cues in a supported external SRT/LRC subtitle track.
/// All parsing, matching, and delay-compensated seeking stay in the Rust session.
@MainActor
final class SubtitleSearchPanel: NSPanel, NSSearchFieldDelegate {
    let queryField = NSSearchField()
    let searchButton = NSButton(title: "Search", target: nil, action: nil)
    let closeButton = NSButton(title: "Close", target: nil, action: nil)
    let statusLabel = NSTextField(wrappingLabelWithString: "Enter subtitle text")
    private let resultsStack = NSStackView()
    private(set) var resultButtons: [NSButton] = []
    private(set) var matches: [SubtitleCueMatchView] = []

    var performSearch: ((String) -> SubtitleSearchView?)?
    var onSelectMatch: ((SubtitleCueMatchView) -> Void)?
    var onClose: (() -> Void)?

    init() {
        super.init(
            contentRect: NSRect(x: 0, y: 0, width: 460, height: 320),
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
        matches = []
        rebuildResults(status: "Enter subtitle text", matches: [])
        if let initial = performSearch?("") {
            rebuildResults(status: initial.status, matches: initial.matches)
        }
        makeFirstResponder(queryField)
    }

    @objc func runSearch() {
        let query = queryField.stringValue
        guard let result = performSearch?(query) else {
            rebuildResults(status: "Subtitle search is unavailable", matches: [])
            return
        }
        rebuildResults(status: result.status, matches: result.matches)
    }

    @objc func closePanel() {
        if let parent = sheetParent {
            parent.endSheet(self)
        } else {
            orderOut(nil)
        }
        onClose?()
    }

    override func cancelOperation(_ sender: Any?) {
        closePanel()
    }

    private func rebuildResults(status: String, matches: [SubtitleCueMatchView]) {
        self.matches = matches
        statusLabel.stringValue = status
        for view in resultsStack.arrangedSubviews {
            resultsStack.removeArrangedSubview(view)
            view.removeFromSuperview()
        }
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
            button.setAccessibilityLabel("\(match.timestampLabel) \(match.text)")
            resultsStack.addArrangedSubview(button)
            button.widthAnchor.constraint(equalTo: resultsStack.widthAnchor).isActive = true
            return button
        }
    }

    @objc private func selectMatch(_ sender: NSButton) {
        guard sender.tag >= 0, sender.tag < matches.count else { return }
        onSelectMatch?(matches[sender.tag])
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

        let footer = NSStackView(views: [NSView(), closeButton])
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
            resultsStack.widthAnchor.constraint(equalTo: scroll.widthAnchor),
            footer.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
    }
}
