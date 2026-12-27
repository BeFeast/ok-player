import AppKit

/// Progress sharing and adult content reflect the active Jellyfin profile. Only
/// progress sharing persists across launches, in the core's per-profile viewing
/// store. Who is on screen belongs to this Mac and needs no sign-in.
final class JellyfinSettingsPane: NSView {
    let showAdultSwitch = NSSwitch()
    let syncSwitch = NSSwitch()
    let scenesSwitch = NSSwitch()
    private let syncNote = NSTextField(wrappingLabelWithString: "")
    private let note = NSTextField(wrappingLabelWithString: "")
    private let library: JellyfinLibrary

    init(library: JellyfinLibrary) {
        self.library = library
        super.init(frame: .zero)
        let label = NSTextField(labelWithString: "Show adult content")
        showAdultSwitch.setAccessibilityLabel(label.stringValue)
        showAdultSwitch.target = self
        showAdultSwitch.action = #selector(toggleVisibility)
        note.font = .systemFont(ofSize: 12)
        note.textColor = .secondaryLabelColor
        let row = SettingsStyle.row([label, note], control: showAdultSwitch)
        let syncLabel = NSTextField(labelWithString: JellyfinSharing.label)
        syncSwitch.identifier = NSUserInterfaceItemIdentifier("jellyfin.sync")
        syncSwitch.setAccessibilityLabel(syncLabel.stringValue)
        syncSwitch.target = self
        syncSwitch.action = #selector(toggleSync)
        syncNote.font = note.font
        syncNote.textColor = .secondaryLabelColor
        let syncRow = SettingsStyle.row([syncLabel, syncNote], control: syncSwitch)
        let scenesLabel = NSTextField(labelWithString: "Show who is on screen")
        let scenesNote = NSTextField(wrappingLabelWithString: Self.scenesNote)
        scenesSwitch.identifier = NSUserInterfaceItemIdentifier("jellyfin.scenes")
        scenesSwitch.setAccessibilityLabel(scenesLabel.stringValue)
        scenesSwitch.setAccessibilityHelp(scenesNote.stringValue)
        scenesSwitch.target = self
        scenesSwitch.action = #selector(toggleScenes)
        scenesNote.font = note.font
        scenesNote.textColor = .secondaryLabelColor
        let scenesRow = SettingsStyle.row([scenesLabel, scenesNote], control: scenesSwitch)
        SettingsStyle.column([SettingsStyle.form([SettingsStyle.heading("Jellyfin"), syncRow, scenesRow, row])], in: self)
        library.visibilityChanged = { [weak self] in self?.render() }
        render()
    }

    required init?(coder: NSCoder) { fatalError("Use init(library:)") }

    static let scenesNote = "In Focus names the actors in the scene. Faces are compared on this Mac. "
        + "This needs a 39 MB model, downloaded once from GitHub."

    @objc private func toggleScenes() {
        library.setNamesScenes(scenesSwitch.state == .on)
        render()
    }

    @objc private func toggleVisibility() {
        library.setShowAdult(showAdultSwitch.state == .on)
        render()
    }

    @objc private func toggleSync() {
        let enabling = syncSwitch.state == .on
        // The core is authoritative. Never show consent before it is saved.
        render()
        guard library.canChangeSync, !library.revokePending else { return }
        let epoch = library.consentEpoch
        guard enabling else {
            library.setSyncEnabled(false, for: epoch)
            render()
            return
        }
        guard let window, window.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = JellyfinSharing.title
        alert.informativeText = JellyfinSharing.detail
        alert.addButton(withTitle: "Allow")
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self, response == .alertFirstButtonReturn else { return }
            self.library.setSyncEnabled(true, for: epoch)
            self.render()
        }
    }

    private func render() {
        scenesSwitch.state = library.namesScenes ? .on : .off
        syncSwitch.state = library.syncEnabled ? .on : .off
        syncSwitch.isEnabled = library.canChangeSync && !library.revokePending
        syncNote.stringValue = library.user == nil
            ? "Sign in to Jellyfin in Library (⌘J) to sync progress."
            : library.reportingSummary
        syncSwitch.setAccessibilityHelp(syncNote.stringValue)
        showAdultSwitch.state = library.showAdult ? .on : .off
        showAdultSwitch.isEnabled = library.canChangeVisibility
        if library.applyingVisibility {
            note.stringValue = "Applying content filter…"
        } else if library.user == nil {
            note.stringValue = "Sign in to Jellyfin Library (⌘J) to enable this for one session."
        } else if let problem = library.policyProblem {
            note.stringValue = problem
        } else {
            note.stringValue = "Resets when you sign out or quit. Turning this off stops Jellyfin playback."
        }
    }
}
