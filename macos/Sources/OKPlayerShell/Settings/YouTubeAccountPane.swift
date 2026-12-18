import AppKit

/// The existing recovery-only sign-in can be connected without another login.
final class YouTubeAccountPane: NSView {
    let statusLabel = NSTextField(labelWithString: "")
    let signInButton = NSButton(title: "Sign In for Playback…", target: nil, action: nil)
    let connectButton = NSButton(title: "Use for Playback", target: nil, action: nil)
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
        signInButton.isHidden = model.canSignOut
        connectButton.isHidden = !model.canConnect
        signOutButton.isEnabled = model.canSignOut
    }

    @objc private func signInClicked() { model.signIn() }

    @objc private func connectClicked() { model.connect() }

    @objc private func signOutClicked() { model.signOut() }

    private func build() {
        let title = SettingsStyle.heading("YouTube")
        let intro = label(
            "Connect your account to open YouTube videos with it immediately. If you signed in for recovery only, choose Use for Playback to extend that permission. Private sessions stay signed out. OK Player uses its own sign-in and keeps history locally. YouTube may restrict accounts used with third-party tools.",
            muted: true
        )
        statusLabel.font = .systemFont(ofSize: 12, weight: .medium)
        statusLabel.textColor = .labelColor
        statusLabel.setAccessibilityLabel("YouTube sign-in status")

        signInButton.bezelStyle = .rounded
        signInButton.target = self
        signInButton.action = #selector(signInClicked)
        connectButton.bezelStyle = .rounded
        connectButton.target = self
        connectButton.action = #selector(connectClicked)
        signOutButton.bezelStyle = .rounded
        signOutButton.target = self
        signOutButton.action = #selector(signOutClicked)
        signOutButton.setAccessibilityLabel("Sign out of YouTube and clear OK Player's YouTube web data")

        let row = NSStackView(views: [statusLabel, NSView(), signInButton, connectButton, signOutButton])
        row.alignment = .centerY
        row.spacing = 10

        let sections: [NSView] = [title, intro, row]
        SettingsStyle.column([SettingsStyle.form(sections)], in: self)
    }

    private func label(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                       muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: muted ? size : max(13, size), weight: weight)
        label.textColor = muted ? .secondaryLabelColor : .labelColor
        return label
    }
}
