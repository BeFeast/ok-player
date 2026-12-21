import AppKit
import Observation

@Observable
final class QuickConnectCopy {
    private(set) var copied = false
    private let confirmation: HideTimer
    private let expiry: HideTimer
    private var clearPasteboard: (() -> Void)?

    init(confirmation: HideTimer = MainQueueHideTimer(), expiry: HideTimer = MainQueueHideTimer()) {
        self.confirmation = confirmation
        self.expiry = expiry
    }

    func copy(_ code: String, to pasteboard: NSPasteboard) {
        copied = false
        let item = NSPasteboardItem()
        guard item.setString(code, forType: .string),
              item.setData(Data(), forType: .init("org.nspasteboard.TransientType")),
              item.setData(Data(), forType: .init("org.nspasteboard.ConcealedType")) else { return }
        let change = pasteboard.prepareForNewContents(with: .currentHostOnly)
        guard pasteboard.writeObjects([item]) else { return }

        // Retain only the ownership count. A later copy, even of the same text, belongs to the user.
        let clear: () -> Void = {
            if pasteboard.changeCount == change { pasteboard.clearContents() }
        }
        clearPasteboard = clear
        expiry.schedule(after: 60, clear)
        copied = true
        confirmation.schedule(after: 2) { [weak self] in self?.copied = false }
    }

    func dismiss() {
        confirmation.cancel()
        expiry.cancel()
        copied = false
        clearPasteboard?()
        clearPasteboard = nil
    }
}
