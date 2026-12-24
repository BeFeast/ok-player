import AppKit

// The menu bar and the window keys in the app (#880): the registry commands this
// shell carries out, the connection to the session, and the smoke's checks.

extension JellyfinLibrary {
    func albumRoute(_ id: String) -> RemoteRoute? {
        guard musicTrack != nil else { return nil }
        switch id {
        case "play-pause": return .session(.togglePause)
        case "next-item": return .playlist(.next)
        case "previous-item": return .playlist(.previous)
        case "seek-back", "seek-forward":
            // Match the registry's five-second keyboard step.
            return .session(.seek(seconds: id == "seek-back" ? -5 : 5, mode: .relative, precision: .exact))
        default: return nil
        }
    }

    func projectAlbum(_ command: RegistryCommand) -> RegistryCommand {
        guard musicTrack != nil else { return command }
        var row = command
        if command.id == UpNextController.commandID {
            row.label = "Up Next"
        } else if let route = albumRoute(command.id) {
            if route == .session(.togglePause) { row.label = musicPaused ? "Play" : "Pause" }
        } else { return command }
        row.available = true
        row.enabled = row.id != "next-item" || canStepMusic(.next)
        row.checked = false
        return row
    }
}

extension PlayerApp: PlayerCommandResponder, NSMenuItemValidation {
    private func allowsPlayerCommand(_ item: NSMenuItem) -> Bool {
        guard window?.attachedSheet == nil else { return false }
        guard isBrowsingLibrary, let id = item.playerCommandID else { return true }
        if jellyfinLibrary.musicTrack != nil,
           jellyfinLibrary.albumRoute(id) != nil || id == UpNextController.commandID { return true }
        return ["open-file", "open-folder", "open-url", "open-settings", "send-feedback"].contains(id)
    }

    /// A registry item of the menu bar, reached through the responder chain.
    @objc func performPlayerCommand(_ sender: Any?) {
        // AppKit can still offer application key equivalents while the player
        // owns a modal sheet. That sheet owns its interaction until it closes.
        guard let item = sender as? NSMenuItem, allowsPlayerCommand(item) else { return }
        if let id = item.playerCommandID, let event = NSApp.currentEvent,
           let press = KeyPress(event: event),
           commands.keys.match(press, includeCommand: true) == .heldRepeat(id) { return }
        commands.perform(sender)
    }

    @objc func openSubtitleTool(_ sender: NSMenuItem) {
        guard let action = sender.representedObject as? TrackMenuAction,
              validateMenuItem(sender) else { return }
        tracks.choose(action)
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(markClipFromMenu(_:)) {
            return MainActor.assumeIsolated { canMarkClip && (menuItem.tag == 0 || hasClipStart) }
        }
        if menuItem.action == #selector(toggleFocus) {
            menuItem.state = MainActor.assumeIsolated { focus.isVisible ? .on : .off }
            return MainActor.assumeIsolated { canShowFocus }
        }
        if menuItem.action == #selector(openSubtitleTool(_:)) {
            guard !isBrowsingLibrary, window?.attachedSheet == nil, let view = tracks.querySubtitles?(),
                  let action = menuItem.representedObject as? TrackMenuAction else { return false }
            return action == .openSearch ? view.search.available : view.hasMedia
        }
        if menuItem.action == #selector(findInPicture), isBrowsingLibrary { return false }
        if menuItem.action == #selector(toggleJellyfinLibrary) {
            menuItem.title = navigation.section == .library ? "Back to Player" : "Jellyfin Library…"
            return window?.attachedSheet == nil && client != nil
        }
        if menuItem.action == #selector(findInPicture) {
            return window?.attachedSheet == nil && client != nil
        }
        if menuItem.action == #selector(closeKeyWindow(_:)) {
            return NSApp.keyWindow.map { $0 !== window || $0.attachedSheet == nil } ?? false
        }
        if menuItem === pinItem { return windowBehaviour?.canTogglePin == true }
        if menuItem.playerCommandID != nil, !allowsPlayerCommand(menuItem) { return false }
        if let id = menuItem.playerCommandID, let row = commands.row(id),
           let chord = commands.keys.menuChord(for: row), PlayerInputRouter.reservesForEditing(chord.key),
           PlayerInputRouter.isTextInput(NSApp.keyWindow?.firstResponder) { return false }
        return commands.validate(menuItem)
    }

    /// Space in Settings, About, History and Media Information plays and pauses
    /// (`CompanionSpace`). A local monitor sees the press before the window does,
    /// so a focused button there does not take it.
    func installCompanionSpace() {
        companionSpace.enabled = verification?.control != "companion_space_disabled"
        companionSpace.isCompanion = { [weak self] window in
            guard let self else { return false }
            return window is SettingsWindow || window is MediaInformationPanel || (window === self.window && self.navigation.inCorner)
        }
        guard companionSpaceMonitor == nil else { return }
        companionSpaceMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self else { return event }
            // Album playback has its own decoder. Do not send Space to
            // the paused video behind the browser, or take it from a field.
            if jellyfinLibrary.musicTrack != nil, let responder = event.window?.firstResponder,
               PlayerInputRouter.isTextInput(responder) || responder is NSButton { return event }
            if let window, event.window === window, window.attachedSheet == nil,
               jellyfinLibrary.musicTrack != nil,
               let press = KeyPress(event: event), press.modifiers == ShortcutModifiers() {
                if press.key == "Escape", browser.nowPlaying.showingQueue {
                    if !press.isRepeat { browser.nowPlaying.setQueue(false) }
                    return nil
                }
                if press.key == "Escape", browser.nowPlaying.showingDetail {
                    if !press.isRepeat { browser.nowPlaying.setDetail(false) }
                    return nil
                }
                if press.key == "space" {
                    if !press.isRepeat { jellyfinLibrary.toggleMusic() }
                    return nil
                }
            }
            return self.companionSpace.handle(event, in: event.window) ? nil : event
        }
    }

    /// The registry commands this shell carries out. Call it before the session
    /// starts: the session config lists them, and the registry reports every
    /// command neither the session nor this shell runs as unavailable.
    func registerPlayerCommands() {
        commands.isFullscreen = { [weak self] in self?.windowBehaviour?.window.isInFullscreen ?? false }
        // A command from the menu bar brings the transport controls back like a
        // key press does (keys already count through the window's key hook), and
        // a subtitle delay or size step shows its readout.
        commands.onRun = { [weak self] invocation in
            self?.notePlayerActivity()
            self?.tracks.commandRan(invocation)
        }
        commands.register("open-file") { [weak self] in self?.openFile() }
        commands.register("media-info") { [weak self] in
            MainActor.assumeIsolated { self?.showMediaInformation() }
        }
        commands.register("open-file-location") { [weak self] in self?.revealCurrentFileInFinder() }
        commands.register("open-folder") { [weak self] in self?.openFolder() }
        commands.register("open-url") { [weak self] in
            MainActor.assumeIsolated { self?.openURLSheet() }
        }
        commands.register("private-session") { [weak self] in
            guard let self, self.verification?.control != "private_session_toggle_disabled" else { return }
            let next = !(self.client?.store.privateSession ?? false)
            _ = self.client?.dispatch(.history(action: .setPrivate(enabled: next)))
        }
        commands.register("clear-history") { [weak self] in self?.history.requestClearHistory() }
        commands.register("send-feedback") { [weak self] in
            MainActor.assumeIsolated { self?.showFeedback() }
        }
        commands.register("open-settings") { [weak self] in self?.showSettings() }
        commands.register("fullscreen") { [weak self] in _ = self?.windowBehaviour?.perform(.toggleFullscreen) }
        commands.register("escape-fullscreen") { [weak self] in _ = self?.windowBehaviour?.perform(.exitFullscreen) }
        commands.register("fit-window-to-media") { [weak self] in
            guard let self, case .snapshot(let snapshot)? = client?.query(.snapshot), let video = snapshot.video else {
                return
            }
            if miniPlayer.isActive { miniPlayer.restore() }
            windowBehaviour?.fitWindow(to: video)
        }
        commands.register("mini-player") { [weak self] in self?.miniPlayer.toggle() }
        commands.register(CompactMusic.commandID) { [weak self] in self?.music.toggle() }
        commands.register("previous-item") { [weak self] in _ = self?.playlist.step(.previous) }
        commands.register("next-item") { [weak self] in _ = self?.playlist.step(.next) }
        commands.register("frame-forward") { [weak self] in self?.stepFrame(forward: true) }
        commands.register("frame-back") { [weak self] in self?.stepFrame(forward: false) }
        commands.register("go-to-time") { [weak self] in
            MainActor.assumeIsolated { self?.openGoToTimeSheet() }
        }
        commands.register("copy-current-time") { [weak self] in self?.copyCurrentTimeToPasteboard() }
        commands.register("save-frame") { [weak self] in self?.screenshots.saveClean() }
        commands.register("save-frame-with-subtitles") { [weak self] in self?.screenshots.saveWithSubtitles() }
        commands.register("copy-frame") { [weak self] in self?.screenshots.copyFrame() }
        commands.register("save-video") { [weak self] in self?.saveVideo.saveCurrentVideo() }
        commands.register("ab-loop") { [weak self] in self?.toggleAbLoop() }
        commands.register("export-clip") { [weak self] in
            MainActor.assumeIsolated { self?.openClipExportSheet() }
        }
        commands.register("show-commands") { [weak self] in
            guard let context = self?.commandPopover else { return }
            if !context.dismiss() { context.show() }
        }
        commands.register(PlaybackSpeedMenu(
            transport: { [weak self] in
                guard case .transport(let view)? = self?.client?.query(.transport(at: nil)) else { return nil }
                return view
            },
            dispatch: { [weak self] command in _ = self?.client?.dispatch(command) }))
        // Add Subtitle File… and the Audio and Subtitles submenus (Tracks/).
        tracks.register(with: commands)
        // Playback > Chapters & Up Next shows and hides the Up Next panel (UpNext/).
        upNext.register(with: commands)
        // Audio > Lyrics toggles local sidecar lyrics (Lyrics/).
        lyrics.register(with: commands)
    }

    /// Read the shortcut table from `client`, rebuild the menu bar from its
    /// registry and take the player window's keys.
    func connectPlayerCommands(_ client: SessionClient) {
        var table: [ShortcutRow] = []
        if case .shortcutTable(let rows)? = client.query(.shortcutTable) { table = rows }
        var repeating: [String] = []
        if case .repeatingShortcuts(let actions)? = client.query(.repeatingShortcuts) { repeating = actions }
        system.library = jellyfinLibrary
        jellyfinLibrary.musicSession.onTransportChange = { [weak self] in
            guard let self else { return }
            self.commands.invalidate()
            self.prepareScenes()
            if self.system.isStarted { self.system.refreshTransport() }
            self.remote.publish()
        }
        commands.connect(
            session: { [weak self, weak client] command in
                if let self, case .invokeCommand(let id) = command, self.jellyfinLibrary.musicTrack != nil {
                    if id == UpNextController.commandID {
                        let panel = self.browser.nowPlaying
                        panel.setQueue(!panel.showingQueue)
                        return .applied
                    }
                    if let route = self.jellyfinLibrary.albumRoute(id) {
                        return self.jellyfinLibrary.runMusicTransport(route) ?? .noOp
                    }
                }
                if self?.verification?.control == "video_rotation_disabled",
                   command == .invokeCommand(id: "rotate-clockwise") { return .applied }
                return client?.dispatch(command) ?? .rejected(reason: .noActiveMedia, message: "No playback session")
            },
            registry: { [weak self, weak client] fullscreen in
                guard case .commandRegistry(let rows)? = client?.query(.commandRegistry(
                    fullscreen: fullscreen, miniPlayer: self?.miniPlayer.isActive == true)) else {
                    return []
                }
                return self.map { app in rows.map { app.jellyfinLibrary.projectAlbum(app.lyrics.project(app.music.project($0))) } } ?? rows
            },
            keys: ShortcutKeyMap(table: table, repeating: repeating))
        menuBar?.install()
        windowBehaviour?.window.inputRouter = inputRouter
    }

    func refreshPlayerShortcuts(_ rows: [ShortcutRow]) {
        commands.replaceShortcuts(rows)
        if verification?.control != "shortcut_menu_refresh_disabled" || verification?.phase != "edit" {
            menuBar?.refreshShortcuts()
        }
        commandPopover.refresh(shortcutsChanged: true)
    }
}

// The smoke's checks (`--smoke-test`, run by the macOS workflows).
extension PlayerApp {
    /// What is wrong with the menu bar and the window keys while the smoke's file
    /// plays, or nil: the bar has its nine menus with AppKit's window list and
    /// help menu, Play/Pause from the registry validates enabled through the
    /// responder chain, and a held Space's auto-repeat is taken without toggling,
    /// with the scrubber focused as after a click on it and with the video focused.
    func smokeMenuFailure() -> String? {
        guard let menuBar, let window, let video else { return "The menu bar was not installed" }
        let titles = NSApp.mainMenu?.items.map(\.title) ?? []
        let expected = MenuBarMenu.allCases.map(\.title)
        guard titles == expected else { return "The menu bar is \(titles), not \(expected)" }
        guard let windows = menuBar.menus[.window], NSApp.windowsMenu === windows,
              let help = menuBar.menus[.help], NSApp.helpMenu === help else {
            return "The Window and Help menus are not AppKit's window list and help menu"
        }
        guard let playback = menuBar.menus[.playback],
              let playPause = playback.items.first(where: { $0.playerCommandID == "play-pause" }) else {
            return "The Playback menu has no Play/Pause item from the registry"
        }
        commands.invalidate()
        playback.update()
        guard playPause.isEnabled, playPause.title == commands.row("play-pause")?.label else {
            return "Play/Pause validated \(playPause.isEnabled ? "enabled" : "disabled") as \"\(playPause.title)\" "
                + "while playing"
        }
        guard let space = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                                           timestamp: ProcessInfo.processInfo.systemUptime,
                                           windowNumber: window.windowNumber, context: nil, characters: " ",
                                           charactersIgnoringModifiers: " ", isARepeat: true, keyCode: 49) else {
            return "Could not make a Space key event"
        }
        let heldSpace = PlayerCommands.Invocation(id: "play-pause", outcome: .heldRepeat)
        // No registry command has run yet, so the scrubber's press is the first one
        // recorded: it has to reach the shortcut table, not toggle pause itself.
        guard commands.lastInvocation == nil else {
            return "\(String(describing: commands.lastInvocation)) ran before the held Space was pressed"
        }
        osc.noteActivity()
        guard window.makeFirstResponder(osc.scrubber) else { return "The scrubber did not take keyboard focus" }
        window.sendEvent(space)
        guard commands.lastInvocation == heldSpace else {
            return "A held Space on the focused scrubber came out as \(String(describing: commands.lastInvocation))"
        }
        guard window.makeFirstResponder(video) else { return "Could not press Space on the video" }
        window.sendEvent(space)
        guard commands.lastInvocation == heldSpace else {
            return "A held Space's auto-repeat came out as \(String(describing: commands.lastInvocation))"
        }
        print("OKP_SMOKE menu_bar=\(titles.count) play_pause=validated held_space=ignored scrubber_keys=shortcut_table")
        return nil
    }
}

extension PlayerCommands {
    /// What is wrong with how F and Escape reached their commands since
    /// `before` (`performedCounts` then), or nil when each ran its registry
    /// command once through the shortcut table.
    func smokeFullscreenKeysFailure(since before: [String: Int]) -> String? {
        let ran = ["fullscreen", "escape-fullscreen"].map { (performedCounts[$0] ?? 0) - (before[$0] ?? 0) }
        guard ran == [1, 1] else {
            return "F and Escape ran fullscreen \(ran[0]) and escape-fullscreen \(ran[1]) times through the shortcut table"
        }
        return nil
    }
}
