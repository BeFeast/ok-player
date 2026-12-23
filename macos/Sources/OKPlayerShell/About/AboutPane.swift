import AppKit

final class AboutPane: NSView {
    let diagnostics: AboutDiagnostics
    let mark = AboutMark()
    let copyButton = NSButton()
    let githubButton = NSButton()
    let licenseButton = NSButton()
    private(set) var footer: NSStackView!
    private(set) var cards: [NSView] = []
    private(set) var specRows: [NSStackView] = []
    var openURL: (URL) -> Void = { NSWorkspace.shared.open($0) }
    private var copyNotice: Timer?

    init(diagnostics: AboutDiagnostics) {
        self.diagnostics = diagnostics
        super.init(frame: .zero)

        cards = [
            SettingsStyle.form([SettingsStyle.heading("App"), column(diagnostics.app)]),
            SettingsStyle.form([SettingsStyle.heading("Engine"), column(diagnostics.engine)]),
            SettingsStyle.form([SettingsStyle.heading("Host"), column(diagnostics.host)]),
        ]
        configureFooter()
        SettingsStyle.column([makeHero()] + cards + [footer], in: self)
    }

    required init?(coder: NSCoder) { fatalError("Use init(diagnostics:)") }

    private func makeHero() -> NSView {
        let name = label(diagnostics.name, size: 26, weight: .semibold)
        let version = diagnostics.version ?? "Unavailable"
        let build = diagnostics.app.first { $0.name == "Build" }?.value ?? "Unavailable"
        let identity = label("\(version) · Build \(build)", size: 13, weight: .medium)
        let byline = label("Open-source media player by Oleg Kossoy", muted: true)
        let test = diagnostics.testBuild.map { [TestBuildMark($0, centered: true)] } ?? []
        let header = NSStackView(views: [mark, name, identity] + test + [byline])
        header.orientation = .vertical
        header.alignment = .centerX
        header.spacing = 4
        header.setCustomSpacing(0, after: mark)
        for note in test {
            header.setCustomSpacing(8, after: identity)
            header.setCustomSpacing(8, after: note)
        }
        mark.setAccessibilityElement(false)
        mark.widthAnchor.constraint(equalToConstant: 96).isActive = true
        mark.heightAnchor.constraint(equalToConstant: 72).isActive = true
        return header
    }

    private func column(_ rows: [AboutDiagnostics.Row]) -> NSStackView {
        let labels = rows.map { row in
            let key = label(row.name, muted: true)
            key.widthAnchor.constraint(equalToConstant: 109).isActive = true
            let value = label(row.value, monospaced: row.name == "Revision")
            value.isSelectable = true
            value.alignment = .right
            value.lineBreakMode = .byCharWrapping
            let line = NSStackView(views: [key, value])
            line.alignment = .firstBaseline
            line.distribution = .fill
            line.spacing = 8
            return line
        }
        specRows.append(contentsOf: labels)
        let stack = NSStackView(views: labels)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 9
        for line in labels { line.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true }
        return stack
    }

    private func configureFooter() {
        copyButton.title = "Copy diagnostics"
        copyButton.image = NSImage(systemSymbolName: "document.on.document", accessibilityDescription: nil)
        copyButton.imagePosition = .imageLeading
        copyButton.bezelStyle = .rounded
        copyButton.controlSize = .regular
        copyButton.target = self
        copyButton.action = #selector(copyDiagnostics)
        copyButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 145).isActive = true
        configureLink(githubButton, title: "GitHub", action: #selector(openProject))
        configureLink(licenseButton, title: "License", action: #selector(openLicense))
        footer = NSStackView(views: [copyButton, NSView(), githubButton, licenseButton])
        footer.alignment = .centerY
        footer.spacing = 12
    }

    private func configureLink(_ button: NSButton, title: String, action: Selector) {
        button.title = "\(title) ↗"
        button.attributedTitle = NSAttributedString(string: button.title, attributes: [
            .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
            .foregroundColor: PaletteRole.link.color,
        ])
        button.isBordered = false
        button.setAccessibilityLabel(title)
        button.setAccessibilityRole(.link)
        button.target = self
        button.action = action
    }

    @objc private func openProject() { openURL(AboutDiagnostics.projectURL) }
    @objc private func openLicense() { openURL(AboutDiagnostics.licenseURL) }

    @objc private func copyDiagnostics() {
        let board = NSPasteboard.general
        board.clearContents()
        guard board.setString(diagnostics.plainText, forType: .string) else { return }
        copyButton.title = "Diagnostics copied"
        NSAccessibility.post(element: NSApplication.shared, notification: .announcementRequested,
                             userInfo: [.announcement: "Diagnostics copied", .priority: NSAccessibilityPriorityLevel.medium.rawValue])
        copyNotice?.invalidate()
        copyNotice = Timer.scheduledTimer(withTimeInterval: 2, repeats: false) { [weak self] _ in
            self?.copyButton.title = "Copy diagnostics"
        }
    }

    private func label(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                       muted: Bool = false, monospaced: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = monospaced ? .monospacedSystemFont(ofSize: size, weight: weight)
                               : .systemFont(ofSize: size, weight: weight)
        label.textColor = muted ? .secondaryLabelColor : .labelColor
        label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        label.setContentCompressionResistancePriority(.required, for: .vertical)
        return label
    }
}
