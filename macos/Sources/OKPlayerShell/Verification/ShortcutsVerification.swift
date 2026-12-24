import AppKit

/// Decides when a Play/Pause toggle has landed in the engine rather than only in
/// the core's optimistic status. `TogglePause` sets the snapshot status at once
/// and sends mpv an async `cycle pause`; the `pause` echo of an earlier toggle can
/// still arrive afterwards and flip the status back for a moment (#1290).
///
/// Playing is settled once the media clock advances by `advance` seconds and
/// `frames` new frames swap while the status stays playing. Paused is settled once
/// the clock holds still for `hold` seconds while the status stays paused. Any
/// other status, a missing clock, or (for paused) a clock that still moves starts
/// the measurement again.
struct PlaybackSettle {
    let target: Status
    let advance: Double
    let frames: Int
    let hold: TimeInterval
    private var anchor: (time: Double, swaps: Int, at: TimeInterval)?

    init(target: Status, advance: Double = 0.25, frames: Int = 3, hold: TimeInterval = 0.5) {
        self.target = target
        self.advance = advance
        self.frames = frames
        self.hold = hold
    }

    mutating func observe(status: Status, timePos: Double?, swaps: Int, now: TimeInterval) -> Bool {
        guard status == target, let time = timePos else {
            anchor = nil
            return false
        }
        guard let start = anchor else {
            anchor = (time, swaps, now)
            return false
        }
        if target == .playing {
            if time < start.time { anchor = (time, swaps, now); return false }
            return time >= start.time + advance && swaps >= start.swaps + frames
        }
        if time != start.time {
            anchor = (time, swaps, now)
            return false
        }
        return now - start.at >= hold
    }
}

@MainActor
extension VerifyRun {
    private var playPauseID: String { "play-pause" }

    func performShortcutsStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .settingsShortcut:
            try await performSettingsStep(step)
            guard let window = app.settings.window,
                  let section = window.railButtons.first(where: { $0.page == .shortcuts }) else {
                throw VerifyError("The Shortcuts section is unavailable")
            }
            let appearance = NSAppearance(named: options.appearance == "light" ? .aqua : .darkAqua)
            window.appearance = appearance
            app.window.appearance = appearance
            section.performClick(nil)
        case .shortcutsEdit:
            try editShortcutBindings()
        case .shortcutsRoute:
            try await verifyShortcutRoutes()
        case .shortcutsReset:
            try await resetShortcutBindings()
        case .capture:
            guard let name = step.name else { throw VerifyError("Missing Shortcuts checkpoint name") }
            switch step.expect {
            case .settingsShortcuts:
                let (window, pane) = try shortcutsPage()
                window.contentView?.layoutSubtreeIfNeeded()
                let mode = try await captureSettingsImage(window, name: name)
                let appearance = window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
                checkShortcut(appearance == (options.appearance == "light" ? .aqua : .darkAqua), "settings_appearance")
                observations.append([
                    "name": name, "png": "\(name).png", "capture": mode,
                    "effective_appearance": appearance?.rawValue ?? "unknown",
                    "conflict": pane.rowProblem(for: playPauseID) ?? "",
                ])
            case .contextVideo:
                let appearance = app.window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
                checkShortcut(appearance == (options.appearance == "light" ? .aqua : .darkAqua), "player_appearance")
                try await captureCommands(name, expected: .contextVideo)
                app.commandPopover.dismiss()
            default:
                throw VerifyError("Unknown Shortcuts checkpoint")
            }
        default:
            throw VerifyError("Unsupported Shortcuts action \(step.action.rawValue)")
        }
    }

    private func editShortcutBindings() throws {
        let (window, pane) = try shortcutsPage()
        let mediaInfo = app.menuBar?.menus[.file]?.items.first { $0.playerCommandID == "media-info" }
        checkShortcut(pane.recordButton(for: "media-info", slot: .primary)?.title == "⌘I"
                      && mediaInfo?.keyEquivalent == "i" && mediaInfo?.keyEquivalentModifierMask == .command,
                      "media_information_default")
        guard window.makeFirstResponder(pane.searchField),
              let editor = pane.searchField.currentEditor() as? NSTextView else {
            throw VerifyError("Shortcut search could not take focus")
        }
        editor.insertText("play-pause", replacementRange: editor.selectedRange())
        checkShortcut(pane.visibleActions == [playPauseID], "search_by_action")
        try recordShortcut(.primary, "r", code: 15, modifiers: .command, window: window, pane: pane)
        try recordShortcut(.secondary, "u", code: 32, window: window, pane: pane)
        let (_, menuItem) = try playPauseMenu()
        checkPlayPauseMenuKey(menuItem, "live_menu_equivalent")
        checkShortcut(app.commands.keys.match(KeyPress(key: "u")) == .run(playPauseID), "live_secondary")

        guard let button = pane.recordButton(for: playPauseID, slot: .primary) else {
            throw VerifyError("The primary shortcut recorder is missing")
        }
        button.performClick(nil)
        window.sendEvent(try shortcutEvent("q", code: 12, modifiers: .command, window: window))
        checkShortcut(pane.rowProblem(for: playPauseID)?.contains("reserved by macOS") == true, "reserved")
        window.sendEvent(try shortcutEvent("y", code: 16, modifiers: .command, window: window))
        let history = app.menuBar?.menus[.file]?.items.first { $0.title == "History…" }
        checkShortcut(pane.rowProblem(for: playPauseID)?.contains("History command") == true
                      && history?.keyEquivalent == "y" && history?.keyEquivalentModifierMask == .command,
                      "history_shortcut_reserved")
        window.sendEvent(try shortcutEvent("m", code: 46, window: window))
        checkShortcut(pane.rowProblem(for: playPauseID)?.contains("Mute already uses M") == true
                      && app.commands.keys.match(KeyPress(key: "r", modifiers: ShortcutModifiers(cmd: true)),
                                                 includeCommand: true) == .run(playPauseID),
                      "conflict_preserves_binding")
    }

    private func verifyShortcutRoutes() async throws {
        let (window, pane) = try shortcutsPage()
        checkShortcut(pane.recordButton(for: playPauseID, slot: .primary)?.title == "⌘R"
                      && pane.recordButton(for: playPauseID, slot: .secondary)?.title == "U", "persisted_slots")
        window.close()
        app.window.makeKeyAndOrderFront(nil)
        app.application(NSApp, open: [options.fixture])
        try await wait("fixture playback after relaunch", timeout: 10) {
            self.snapshot.status == .playing && self.swaps > 0
        }
        try verifyShortcutInvocation("primary") {
            try pressKey("r", code: 15, modifiers: .command)
        }
        try await waitForPlayback("primary shortcut pauses playback", .paused)
        try verifyShortcutInvocation("secondary") { try pressKey("u", code: 32) }
        try await waitForPlayback("secondary shortcut resumes playback", .playing)

        let (menu, item) = try playPauseMenu()
        menu.update()
        checkPlayPauseMenuKey(item, "relaunch_menu_equivalent")
        try verifyShortcutInvocation("menu_equivalent") {
            let event = try shortcutEvent("r", code: 15, modifiers: .command, window: app.window)
            checkShortcut(NSApp.mainMenu?.performKeyEquivalent(with: event) == true, "menu_takes_key")
        }
        try await waitForPlayback("AppKit menu pauses playback", .paused)

        let context = app.commandPopover
        guard context.show() else { throw VerifyError("Could not open the player command menu") }
        try pressKey("u", code: 32, focusVideo: false)
        checkShortcut(context.searchText == "u" && snapshot.status == .paused, "search_keeps_text_input")
        context.dismiss()
        guard context.show(), let button = context.commandButton(for: playPauseID) else {
            throw VerifyError("The context menu is missing Play/Pause")
        }
        checkShortcut(button.accessibilityHelp() == "Cmd+R or U", "context_hints")
        try verifyShortcutInvocation("context") { button.performClick(nil) }
        try await waitForPlayback("context command resumes playback", .playing)
        guard context.show() else { throw VerifyError("Could not reopen the context menu for capture") }
    }

    /// Wait until the engine itself has applied the last Play/Pause toggle.
    /// The snapshot flips at once while mpv receives an async `cycle pause`, so a
    /// status check alone can pass before the engine reports back (#1290).
    private func waitForPlayback(_ step: String, _ target: Status, timeout: TimeInterval = 5) async throws {
        var settle = PlaybackSettle(target: target)
        try await wait(step, timeout: timeout) {
            settle.observe(status: self.snapshot.status, timePos: self.snapshot.timePos, swaps: self.swaps,
                           now: ProcessInfo.processInfo.systemUptime)
        }
    }

    private func resetShortcutBindings() async throws {
        let (window, pane) = try shortcutsPage()
        guard let reset = pane.resetButton(for: playPauseID) else { throw VerifyError("No row reset") }
        reset.performClick(nil)
        let (_, item) = try playPauseMenu()
        checkShortcut(item.keyEquivalent.isEmpty && app.commands.keys.match(KeyPress(key: "space")) == .run(playPauseID)
                      && app.commands.keys.match(KeyPress(key: "k")) == .run(playPauseID), "reset_row")
        try recordShortcut(.primary, "r", code: 15, modifiers: .command, window: window, pane: pane)
        pane.resetAllButton.performClick(nil)
        try await wait("Reset All asks first") { window.attachedSheet != nil && pane.resetAlert != nil }
        checkShortcut(app.commands.keys.match(KeyPress(key: "r", modifiers: ShortcutModifiers(cmd: true)),
                                              includeCommand: true) == .run(playPauseID), "reset_all_asks")
        pane.resetAlert?.buttons.last?.performClick(nil)
        try await wait("Reset All confirmed") { window.attachedSheet == nil && pane.resetAlert == nil }
        checkShortcut(item.keyEquivalent.isEmpty && app.commands.keys.match(KeyPress(key: "space")) == .run(playPauseID)
                      && app.commands.keys.match(KeyPress(key: "r", modifiers: ShortcutModifiers(cmd: true)),
                                                 includeCommand: true) == nil, "reset_all")
    }

    private func recordShortcut(_ slot: ShortcutSlot, _ characters: String, code: UInt16,
                                modifiers: NSEvent.ModifierFlags = [], window: NSWindow,
                                pane: ShortcutsSettingsPane) throws {
        guard let button = pane.recordButton(for: playPauseID, slot: slot) else {
            throw VerifyError("A shortcut recorder is missing")
        }
        button.performClick(nil)
        guard window.firstResponder === button else { throw VerifyError("The recorder could not take focus") }
        NSApp.sendEvent(try shortcutEvent(characters, code: code, modifiers: modifiers, window: window))
    }

    private func shortcutEvent(_ characters: String, code: UInt16, modifiers: NSEvent.ModifierFlags = [],
                               window: NSWindow) throws -> NSEvent {
        guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                           timestamp: ProcessInfo.processInfo.systemUptime,
                                           windowNumber: window.windowNumber, context: nil, characters: characters,
                                           charactersIgnoringModifiers: characters, isARepeat: false, keyCode: code) else {
            throw VerifyError("Could not construct the shortcut key press")
        }
        return event
    }

    private func verifyShortcutInvocation(_ label: String, _ action: () throws -> Void) throws {
        let previous = app.commands.onRun
        var invoked: [String] = []
        app.commands.onRun = { invocation in
            previous?(invocation)
            invoked.append(invocation.id)
        }
        defer { app.commands.onRun = previous }
        try action()
        checkShortcut(invoked == [playPauseID], "\(label)_once")
    }

    private func playPauseMenu() throws -> (NSMenu, NSMenuItem) {
        guard let menu = app.menuBar?.menus[.playback],
              let item = menu.items.first(where: { $0.playerCommandID == playPauseID }) else {
            throw VerifyError("The Playback menu is missing Play/Pause")
        }
        return (menu, item)
    }

    private func checkPlayPauseMenuKey(_ item: NSMenuItem, _ requirement: String) {
        let correct = item.keyEquivalent == "r" && item.keyEquivalentModifierMask == .command
        if !correct {
            print("OKP_VERIFY Play/Pause key equivalent is \(item.keyEquivalent.debugDescription), mask \(item.keyEquivalentModifierMask.rawValue)")
        }
        checkShortcut(correct, requirement)
    }

    private func shortcutsPage() throws -> (SettingsWindow, ShortcutsSettingsPane) {
        guard let window = app.settings.window, window.selectedPage == .shortcuts, let pane = window.shortcutsPane else {
            throw VerifyError("Settings did not show the Shortcut editor")
        }
        return (window, pane)
    }

    private func checkShortcut(_ condition: Bool, _ requirement: String) {
        if !condition { failures.append("settings_shortcuts:\(requirement)") }
    }
}
