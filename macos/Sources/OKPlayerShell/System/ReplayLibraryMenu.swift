import AppKit

extension PlayerApp {
    func replayLibraryMenuItems() -> [NSMenuItem] {
        guard case .replayCache(let state)? = client?.query(.replayCache),
              let copy = state.sharedCopyState, copy == "ready" || copy == "saved" else { return [] }
        let status = NSMenuItem(title: copy == "saved" ? "Saved in YouTube Library" : "On Replay Server",
                                action: nil, keyEquivalent: "")
        let save = NSMenuItem(title: "Save to YouTube Library", action: #selector(saveReplayCopy),
                              keyEquivalent: "")
        save.target = self
        let delete = NSMenuItem(title: "Delete from Replay Server…", action: #selector(deleteReplayCopy),
                                keyEquivalent: "")
        delete.target = self
        return copy == "saved" ? [.separator(), status, delete] : [.separator(), status, save, delete]
    }

    @objc private func saveReplayCopy() {
        _ = client?.dispatch(.replayCache(action: .saveSharedCopy))
    }

    @objc private func deleteReplayCopy() {
        let alert = NSAlert()
        alert.messageText = "Delete this video from the replay server?"
        alert.informativeText = "The shared copy will be removed for every device."
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Delete")
        guard alert.runModal() == .alertSecondButtonReturn else { return }
        _ = client?.dispatch(.replayCache(action: .deleteSharedCopy))
    }
}
