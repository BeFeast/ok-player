import AppKit

/// Space in the long-lived companion windows (Settings with its About page,
/// History, Media Information) plays and pauses as it does in the player window,
/// unless a text input or the shortcut recorder owns the key. The press goes
/// through the shortcut table, so a held Space does not repeat. Linux reference:
/// `keyboard.rs` `connect_companion_play_pause_space` (#378, #380).
final class CompanionSpace {
    let commands: PlayerCommands
    /// Whether `window` is one of the companions.
    var isCompanion: (NSWindow) -> Bool = { _ in false }
    /// Off only for the hosted negative control.
    var enabled = true

    init(commands: PlayerCommands) {
        self.commands = commands
    }

    /// Handle a key press for `window`; true when the press was taken.
    func handle(_ event: NSEvent, in window: NSWindow?) -> Bool {
        guard enabled, let window, isCompanion(window), window.attachedSheet == nil,
              let press = KeyPress(event: event), press.key == "space", press.modifiers == ShortcutModifiers(),
              !Self.ownsSpace(window) else { return false }
        return commands.handle(press)
    }

    /// A text input or the recording shortcut recorder keeps Space. An empty
    /// single-line field does not: a leading space means nothing there, and
    /// Settings opens with its search field focused.
    static func ownsSpace(_ window: NSWindow) -> Bool {
        if (window as? SettingsWindow)?.shortcutsPane?.isRecording == true { return true }
        switch window.firstResponder {
        case let text as NSTextView: return text.isEditable && !(text.isFieldEditor && text.string.isEmpty)
        case let field as NSTextField: return field.isEditable && !field.stringValue.isEmpty
        default: return false
        }
    }
}
