import AppKit

/// Settings → Integration → Remote Control: the switch, the player's name, where phones
/// find it and the phones that may use it.
final class RemoteSettingsPane: NSView, NSTextFieldDelegate {
    let enabledSwitch = NSSwitch()
    let statusLabel = NSTextField(wrappingLabelWithString: "")
    let nameField = NSTextField()
    let phonesStack = NSStackView()
    let feedbackLabel = NSTextField(wrappingLabelWithString: "")
    private(set) var removeButtons: [String: NSButton] = [:]
    private let remote: RemoteControl
    private var shownPhones: [PairedPhone]?

    init(remote: RemoteControl) {
        self.remote = remote
        super.init(frame: .zero)
        build()
        remote.onChange = { [weak self] in self?.refresh() }
        refresh()
    }

    required init?(coder: NSCoder) { fatalError("Use init(remote:)") }

    func refresh() {
        enabledSwitch.state = remote.settings.enabled ? .on : .off
        let text = Self.text(remote.status)
        if statusLabel.stringValue != text { statusLabel.stringValue = text }
        if nameField.currentEditor() == nil { nameField.stringValue = remote.settings.name ?? "" }
        let phones = remote.phones
        if phones != shownPhones {
            shownPhones = phones
            show(phones)
        }
    }

    static func text(_ status: RemoteControl.Status) -> String {
        switch status {
        case .off:
            return "Browse and control this player from a paired phone on your network. "
                + "Traffic is not encrypted, so turn it on only in a network you trust."
        case .privateSession:
            return "Off during a Private Session."
        case .problem(let problem):
            return problem
        case .on(let announcement, let addresses):
            let at = addresses.isEmpty ? "This computer has no address on a private network."
                : "Address: \(addresses.joined(separator: ", "))."
            switch announcement {
            case .starting:
                return "On. \(at)"
            case .published(let name):
                return "On. Phones on this network find it as “\(name)”. \(at)"
            case .denied:
                return "On. macOS keeps OK Player off the local network, so phones cannot find this player by "
                    + "themselves: allow it in System Settings → Privacy & Security → Local Network, or enter "
                    + "the address on the phone. \(at)"
            case .unavailable:
                return "On. Bonjour is not available, so phones cannot find this player by themselves: "
                    + "enter the address on the phone. \(at)"
            }
        }
    }

    static func lastSeen(_ seconds: Double) -> String {
        "Last seen \(Date(timeIntervalSince1970: seconds).formatted(date: .long, time: .shortened))"
    }

    func controlTextDidEndEditing(_ notification: Notification) {
        guard nameField.stringValue != remote.settings.name ?? "" else { return }
        showFeedback(remote.setName(nameField.stringValue))
        nameField.stringValue = remote.settings.name ?? ""
    }

    @objc private func toggle() {
        showFeedback(remote.setEnabled(enabledSwitch.state == .on))
        refresh()
    }

    @objc private func remove(_ sender: NSButton) {
        guard let id = sender.identifier?.rawValue, let phone = shownPhones?.first(where: { $0.id == id }) else { return }
        showFeedback(remote.removePhone(id) ?? "Removed \(phone.name)")
        refresh()
    }

    private func showFeedback(_ message: String?) {
        feedbackLabel.stringValue = message ?? ""
        feedbackLabel.isHidden = message == nil
    }

    private func build() {
        enabledSwitch.target = self
        enabledSwitch.action = #selector(toggle)
        enabledSwitch.setAccessibilityLabel("Control from a phone")
        statusLabel.font = .systemFont(ofSize: 12)
        statusLabel.textColor = .secondaryLabelColor
        // An address is there to be typed on a phone or copied.
        statusLabel.isSelectable = true
        let switchRow = SettingsStyle.row([label("Control from a phone"), statusLabel], control: enabledSwitch)

        nameField.placeholderString = RemoteNetwork.computerName
        nameField.delegate = self
        nameField.setAccessibilityLabel("Player name")
        nameField.widthAnchor.constraint(equalToConstant: 200).isActive = true
        let nameRow = SettingsStyle.row([label("Player name")], control: nameField)

        phonesStack.orientation = .vertical
        phonesStack.alignment = .leading
        phonesStack.spacing = 12
        feedbackLabel.font = .systemFont(ofSize: 12)
        feedbackLabel.textColor = .secondaryLabelColor
        feedbackLabel.isHidden = true
        SettingsStyle.column([SettingsStyle.form([
            SettingsStyle.heading("Remote Control"), switchRow, nameRow, phonesStack, feedbackLabel,
        ])], in: self)
    }

    private func show(_ phones: [PairedPhone]) {
        for view in phonesStack.arrangedSubviews { view.removeFromSuperview() }
        removeButtons = [:]
        phonesStack.isHidden = phones.isEmpty
        for phone in phones {
            let button = NSButton(title: "Remove", target: self, action: #selector(remove(_:)))
            button.bezelStyle = .rounded
            button.identifier = NSUserInterfaceItemIdentifier(phone.id)
            button.toolTip = "Stop \(phone.name) from using this player"
            button.setAccessibilityLabel("Remove \(phone.name)")
            removeButtons[phone.id] = button
            let seen = label(Self.lastSeen(phone.lastSeen), muted: true)
            let row = SettingsStyle.row([label(phone.name), seen], control: button)
            phonesStack.addArrangedSubview(row)
            row.widthAnchor.constraint(equalTo: phonesStack.widthAnchor).isActive = true
        }
    }

    private func label(_ text: String, muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: muted ? 12 : 13)
        label.textColor = muted ? .secondaryLabelColor : .labelColor
        return label
    }
}
