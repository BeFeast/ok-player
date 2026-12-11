import AppKit

/// Settings → Integration → YouTube (#1117): the player's own YouTube sign-in,
/// used only when YouTube asks to confirm the player is not a bot.
final class YouTubeAccountPane: NSView {
    let statusLabel = NSTextField(labelWithString: "")
    let signInButton = NSButton(title: "Sign in to YouTube…", target: nil, action: nil)
    let signOutButton = NSButton(title: "Sign Out", target: nil, action: nil)
    let model: YouTubeAccountModel

    init(model: YouTubeAccountModel) {
        self.model = model
        super.init(frame: .zero)
        build()
        model.onChange = { [weak self] _ in self?.render() }
        render()
        model.refresh()
    }

    required init?(coder: NSCoder) { fatalError("Use init(model:)") }

    func render() {
        statusLabel.stringValue = model.statusText
        signInButton.isEnabled = model.canSignIn
        signOutButton.isEnabled = model.canSignOut
    }

    @objc private func signInClicked() { model.signIn() }

    @objc private func signOutClicked() { model.signOut() }

    private func build() {
        let panel = PalettePanel(radius: 8)
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        let title = label("YouTube", size: 11, weight: .semibold, muted: true)
        let intro = label(
            "When YouTube asks OK Player to confirm it is not a bot, OK Player first tries without an account. If that fails, it can use a YouTube sign-in kept in its own web view. OK Player never reads Safari, Chrome or any other browser's data, and never uses the sign-in in a Private session. YouTube may limit or flag accounts used by downloaders.",
            muted: true
        )
        statusLabel.font = .systemFont(ofSize: 12, weight: .medium)
        statusLabel.textColor = PaletteRole.text.color
        statusLabel.setAccessibilityLabel("YouTube sign-in status")

        signInButton.bezelStyle = .rounded
        signInButton.target = self
        signInButton.action = #selector(signInClicked)
        signOutButton.bezelStyle = .rounded
        signOutButton.target = self
        signOutButton.action = #selector(signOutClicked)
        signOutButton.setAccessibilityLabel("Sign out of YouTube and clear OK Player's YouTube web data")

        let row = NSStackView(views: [statusLabel, NSView(), signInButton, signOutButton])
        row.alignment = .centerY
        row.spacing = 10

        let sections: [NSView] = [title, intro, row]
        let stack = NSStackView(views: sections)
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.edgeInsets = NSEdgeInsets(top: 14, left: 17, bottom: 18, right: 17)
        panel.addSubview(stack)
        NSLayoutConstraint.activate([
            panel.leadingAnchor.constraint(equalTo: leadingAnchor),
            panel.trailingAnchor.constraint(equalTo: trailingAnchor),
            panel.topAnchor.constraint(equalTo: topAnchor),
            panel.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: panel.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: panel.trailingAnchor),
            stack.topAnchor.constraint(equalTo: panel.topAnchor),
            stack.bottomAnchor.constraint(equalTo: panel.bottomAnchor),
        ])
        for section in sections {
            section.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -34).isActive = true
        }
    }

    private func label(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                       muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: size, weight: weight)
        label.textColor = (muted ? PaletteRole.textMuted : .text).color
        return label
    }
}
