import AppKit
import MediaPlayer

@MainActor
extension VerifyRun {
    func performIntegrationStep(_ step: VerificationScenario.Step) async throws {
        let fixtureDir = options.fixture.deletingLastPathComponent()
        let secondFixture = fixtureDir.appendingPathComponent("second.mp4")
        let episodeTen = fixtureDir.appendingPathComponent("Episodes/Episode 10.mp4")
        let episodeTwo = fixtureDir.appendingPathComponent("Episodes/Episode 2.mp4")
        let notesFile = fixtureDir.appendingPathComponent("notes.txt")

        func encodeComponent(_ raw: String) -> String {
            var allowed = CharacterSet.alphanumerics
            allowed.insert(charactersIn: "-._~")
            return raw.addingPercentEncoding(withAllowedCharacters: allowed) ?? raw
        }

        func sendAppleEventURL(_ uri: String) {
            let descriptor = NSAppleEventDescriptor(
                eventClass: AppleEventCodes.internetEventClass,
                eventID: AppleEventCodes.getURL,
                targetDescriptor: nil,
                returnID: AppleEventCodes.autoGenerateReturnID,
                transactionID: AppleEventCodes.anyTransactionID
            )
            descriptor.setParam(NSAppleEventDescriptor(string: uri), forKeyword: AppleEventCodes.directObject)
            app.handleGetURLEvent(descriptor, withReplyEvent: NSAppleEventDescriptor.null())
        }

        switch step.action {
        // MARK: - Scenario 1: ok-player-links
        case .integrationLinkOpen:
            let beforePresents = app.windowPresentCount
            let beforeSwaps = swaps
            let uri = "ok-player://open?path=\(encodeComponent(options.fixture.path))&t=4"
            sendAppleEventURL(uri)
            try await wait("ok-player://open played fixture near t=4", timeout: 15) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .local, location: self.options.fixture.path)
                    && (self.snapshot.timePos ?? 0) >= 3.0
                    && self.swaps > beforeSwaps
            }
            if app.windowPresentCount <= beforePresents {
                failures.append("ok_player_links:open_presents_window")
            }

        case .integrationLinkQueue:
            let presentsBefore = app.windowPresentCount
            let addURI = URL(string: "ok-player://add?path=\(encodeComponent(episodeTen.path))")!
            let nextURI = URL(string: "ok-player://next?path=\(encodeComponent(episodeTwo.path))")!
            app.application(NSApp, open: [addURI])
            app.application(NSApp, open: [nextURI])
            try await wait("ok-player://add and next queued both items in order", timeout: 10) {
                guard case .playlist(let playlist)? = self.app.client?.query(.playlist),
                      let current = playlist.currentIndex,
                      current + 1 < playlist.items.count else { return false }
                let hasAppended = playlist.items.contains { $0.source.location == episodeTen.path }
                let nextIsEpisode = playlist.items[current + 1].source.location == episodeTwo.path
                return hasAppended && nextIsEpisode
            }
            if app.windowPresentCount != presentsBefore {
                failures.append("ok_player_links:queue_focus_leak")
            }
            if !app.upNext.isShown {
                _ = app.upNext.toggle()
                try await wait("Up Next panel shown after ok-player:// queue", timeout: 5) {
                    self.app.upNext.isShown
                }
            }

        case .integrationLinkReject:
            let activeBefore = snapshot.source
            let nonMediaURI = "ok-player://open?path=\(encodeComponent(notesFile.path))"
            sendAppleEventURL(nonMediaURI)
            let sawRejectionToast = try await waitUntil(timeout: 3.0) {
                let text = self.app.statusLayer.toastView.label.stringValue
                return !self.app.statusLayer.toastView.isHidden
                    && text.hasPrefix("Link ignored:")
                    && !text.contains("notes.txt")
            }
            // Wait briefly for any accidental open to show up under negative control.
            if options.control == "ok_player_link_validation_disabled" {
                _ = try await waitUntil(timeout: 1.5) {
                    self.snapshot.source != activeBefore
                }
            }
            let fileSchemeURI = "ok-player://open?url=\(encodeComponent("file:///etc/passwd"))"
            let badActionURI = "ok-player://exec?cmd=rm"
            sendAppleEventURL(fileSchemeURI)
            sendAppleEventURL(badActionURI)
            let toastAfter = app.statusLayer.toastView.label.stringValue
            let leaked = toastAfter.contains("notes.txt") || toastAfter.contains("/etc/passwd") || toastAfter.contains("exec")
            if !sawRejectionToast || leaked || snapshot.source != activeBefore {
                failures.append("ok_player_links:reject_unsafe")
            }

        case .integrationLinkDisable:
            let activeBefore = snapshot.source
            guard app.client?.dispatch(.setUriSchemeHandling(enabled: false)) == .applied else {
                throw VerifyError("Could not disable ok-player:// link handling")
            }
            sendAppleEventURL("ok-player://open?path=\(encodeComponent(secondFixture.path))")
            let sawDisabledToast = try await waitUntil(timeout: 3.0) {
                let text = self.app.statusLayer.toastView.label.stringValue
                return !self.app.statusLayer.toastView.isHidden && text.contains("disabled in Settings")
            }
            if !sawDisabledToast || snapshot.source != activeBefore {
                failures.append("ok_player_links:disable_toggle")
            }
            _ = app.client?.dispatch(.setUriSchemeHandling(enabled: true))

        // MARK: - Scenario 2: system-media-controls
        case .integrationMediaPlaying:
            var revealedPaths: [String] = []
            app.fileReveal = FileReveal(revealURLs: { urls in
                revealedPaths.append(contentsOf: urls.map(\.path))
            })
            let beforeSwaps = swaps
            app.application(NSApp, open: [options.fixture])
            try await wait("fixture playing for system media controls", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source?.location == self.options.fixture.path
                    && self.snapshot.video != nil
                    && self.swaps > beforeSwaps
            }
            try await wait("folder siblings populated for remote Next/Previous", timeout: 8) {
                self.app.playlist.canStep(.next)
            }
            let nowPlayingOk: Bool
            if app.system.isStarted,
               let (info, state) = app.system.currentNowPlayingCenter(),
               let title = info?[MPMediaItemPropertyTitle] as? String, !title.isEmpty,
               (info?[MPNowPlayingInfoPropertyMediaType] as? NSNumber)?.uintValue == MPNowPlayingInfoMediaType.video.rawValue {
                nowPlayingOk = state == .playing
            } else {
                nowPlayingOk = false
            }
            // What Control Center draws: artwork that serves an image, and a known length.
            do {
                try await wait("live Now Playing carries artwork and duration", timeout: 8) {
                    guard let (info, _) = self.app.system.currentNowPlayingCenter(),
                          let artwork = info?[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork,
                          artwork.image(at: CGSize(width: 64, height: 64)) != nil,
                          let duration = (info?[MPMediaItemPropertyPlaybackDuration] as? NSNumber)?.doubleValue else {
                        return false
                    }
                    return duration > 0
                }
            } catch {
                failures.append("system_media_controls:now_playing_artwork")
            }
            let offer = RemoteCommandOffer.read()
            let remoteOk = app.system.isStarted
                && offer.enabled.contains("play")
                && offer.enabled.contains("pause")
                && offer.enabled.contains("togglePlayPause")
                && offer.enabled.contains("changePlaybackPosition")
                && offer.enabled.contains("nextTrack")
            let sleepOk = app.system.displaySleepAssertionID != nil
            let dockMenu = app.applicationDockMenu(NSApp)
            let dockTitles = dockMenu?.items.map(\.title) ?? []
            let dockOk = dockTitles.contains("Pause") && dockTitles.contains("Next")
            if !nowPlayingOk || !remoteOk || !sleepOk || !dockOk {
                failures.append("system_media_controls:now_playing_and_remote")
            }
            // Exercise File > Open File Location command via registry.
            app.commands.invalidate()
            _ = app.commands.run("open-file-location")
            if revealedPaths != [options.fixture.path] {
                failures.append("system_media_controls:file_reveal")
            }
            // Verify negative reveal case (non-local source) produces a fixed user-safe toast.
            if case .failure(let revealErr) = app.fileReveal.reveal(
                source: MediaSource(kind: .url, location: "https://example.com/clip.mp4")
            ) {
                if revealErr != .notLocalFile { failures.append("system_media_controls:file_reveal_url") }
            } else {
                failures.append("system_media_controls:file_reveal_url")
            }

        case .integrationMediaRemoteControl:
            if !app.system.isStarted {
                failures.append("system_media_controls:now_playing_and_remote")
                return
            }
            guard app.system.deliverRemoteCommand(MPRemoteCommandCenter.shared().pauseCommand) == .success else {
                failures.append("system_media_controls:remote_pause")
                return
            }
            try await wait("remote pause paused playback and updated Now Playing", timeout: 8) {
                guard self.snapshot.status == .paused,
                      let (info, state) = self.app.system.currentNowPlayingCenter() else { return false }
                let rate = (info?[MPNowPlayingInfoPropertyPlaybackRate] as? NSNumber)?.doubleValue
                return state == .paused && rate == 0 && self.app.system.displaySleepAssertionID == nil
            }
            guard app.system.deliverRemote(.changePlaybackPosition(seconds: 6.0)) == .success else {
                failures.append("system_media_controls:remote_seek")
                return
            }
            try await wait("remote position seek moved playhead to ~6s", timeout: 8) {
                abs((self.snapshot.timePos ?? -1) - 6.0) < 0.75
            }
            let beforeResumeSwaps = swaps
            guard app.system.deliverRemoteCommand(MPRemoteCommandCenter.shared().playCommand) == .success else {
                failures.append("system_media_controls:remote_play")
                return
            }
            try await wait("remote play resumed playback and restored Now Playing", timeout: 8) {
                guard self.snapshot.status == .playing,
                      self.swaps > beforeResumeSwaps,
                      let (_, state) = self.app.system.currentNowPlayingCenter() else { return false }
                return state == .playing && self.app.system.displaySleepAssertionID != nil
            }

        case .integrationMediaModes:
            // #1017: the system's repeat and shuffle commands set the session's modes,
            // and the system shows what the Up Next buttons show.
            let center = MPRemoteCommandCenter.shared()
            let list = { self.app.upNext.panel.list }
            if !center.changeRepeatModeCommand.isEnabled || !center.changeShuffleModeCommand.isEnabled {
                failures.append("system_repeat_shuffle:offered")
            }
            for mode in [RepeatMode.all, .one, .off] {
                let status = app.system.deliverRemote(.changeRepeatMode(mode))
                let applied = try await waitUntil(timeout: 4) {
                    list().repeat == mode
                        && center.changeRepeatModeCommand.currentRepeatType == SystemRemoteCommandSource.repeatType(mode)
                }
                if status != .success || !applied { failures.append("system_repeat_shuffle:repeat_\(mode.rawValue)") }
            }
            for enabled in [true, false] {
                let status = app.system.deliverRemote(.changeShuffle(enabled: enabled))
                let applied = try await waitUntil(timeout: 4) {
                    list().shuffle == enabled
                        && center.changeShuffleModeCommand.currentShuffleType == (enabled ? .items : .off)
                }
                if status != .success || !applied { failures.append("system_repeat_shuffle:shuffle_\(enabled)") }
            }
            // Up Next's own repeat button is reflected back to the system.
            app.upNext.panel.repeatButton.performClick(nil)
            let reflected = try await waitUntil(timeout: 4) {
                list().repeat == .one && center.changeRepeatModeCommand.currentRepeatType == .one
            }
            if !reflected { failures.append("system_repeat_shuffle:reflects_up_next") }
            observations.append(["name": "remote-modes", "repeat": list().repeat.rawValue, "shuffle": list().shuffle,
                                 "remote_repeat": center.changeRepeatModeCommand.currentRepeatType.rawValue,
                                 "remote_shuffle": center.changeShuffleModeCommand.currentShuffleType.rawValue])

        // MARK: - Scenario 3: integration-browser-and-companion
        case .integrationCompanionLaunch:
            let beforeSwaps = swaps
            let result = app.handoffRouter.handleLaunchArgs(
                [options.fixture.path, "--resume", "5", "--sub", "off"],
                origin: .commandLine
            )
            if case .rejected = result {
                failures.append("integration_browser_and_companion:companion_launch")
                return
            }
            try await wait("companion CLI launch opened near 5s", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source?.location == self.options.fixture.path
                    && (self.snapshot.timePos ?? 0) >= 4.5
                    && self.swaps > beforeSwaps
            }
            // Verify private-session suppression for companion handoff.
            _ = app.client?.dispatch(.history(action: .setPrivate(enabled: true)))
            let privateSwaps = swaps
            _ = app.handoffRouter.handleLaunchArgs([secondFixture.path, "--resume", "3"], origin: .commandLine)
            try await wait("companion CLI launch played in private session", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source?.location == secondFixture.path
                    && self.swaps > privateSwaps
            }
            if case .history(.welcomeShelf(let isPrivate, let entries))? = app.client?.query(
                .history(query: .welcomeShelf(limit: 10, utcOffsetSeconds: 0))
            ) {
                if !isPrivate || entries.contains(where: { $0.source.location == secondFixture.path }) {
                    failures.append("integration_browser_and_companion:private_suppression")
                }
            }
            app.settings.refreshIntegration()
            if app.settings.integrationStatus.rows.first(where: { $0.id == .companionHandoff })?.value != "Paused (Private)" {
                failures.append("integration_browser_and_companion:private_status")
            }
            _ = app.client?.dispatch(.history(action: .setPrivate(enabled: false)))
            // Return to primary fixture with non-private history active.
            let backSwaps = swaps
            _ = app.handoffRouter.handleLaunchArgs([options.fixture.path, "--resume", "5"], origin: .commandLine)
            try await wait("returned to primary fixture", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source?.location == self.options.fixture.path
                    && self.swaps > backSwaps
            }

        case .integrationBrowserBridge:
            // Stage an isolated Chromium/Helium NativeMessagingHosts manifest inside the verification profile.
            let fm = FileManager.default
            let hostsDir = options.profile.appendingPathComponent("browser-hosts", isDirectory: true)
            let helperDir = options.profile.appendingPathComponent("browser-helper", isDirectory: true)
            try fm.createDirectory(at: hostsDir, withIntermediateDirectories: true)
            try fm.createDirectory(at: helperDir, withIntermediateDirectories: true)
            let helper = helperDir.appendingPathComponent("ok_player_browser_host.py")
            let launcher = Bundle.main.executableURL ?? helper
            try "#!/bin/sh\nexit 0\n".write(to: helper, atomically: true, encoding: .utf8)
            try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: helper.path)
            let cfgBytes = try JSONSerialization.data(withJSONObject: ["player_path": launcher.path])
            try cfgBytes.write(to: helperDir.appendingPathComponent("host-config.json"))
            let manifestBytes = try JSONSerialization.data(withJSONObject: [
                "name": MacIntegrationProbe.browserHostName,
                "description": "OK Player browser bridge",
                "path": helper.path,
                "type": "stdio",
                "allowed_origins": ["chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"],
            ])
            try manifestBytes.write(to: hostsDir.appendingPathComponent("\(MacIntegrationProbe.browserHostName).json"))

            app.integrationProbe = MacIntegrationProbe(browserCandidates: [
                MacIntegrationProbe.BrowserCandidate(name: "Helium", hostsDirectory: hostsDir),
            ])
            // Exercise browser queue handoff via ok-player://add.
            let browserQueueURI = "ok-player://add?path=\(encodeComponent(episodeTen.path))"
            _ = app.handoffRouter.handleLink(browserQueueURI, origin: .browserBridge)
            try await wait("browser bridge queue handoff added item to Up Next", timeout: 8) {
                guard case .playlist(let playlist)? = self.app.client?.query(.playlist) else { return false }
                return playlist.items.contains { $0.source.location == episodeTen.path }
            }

        case .integrationSettingsPage:
            app.settings.show(page: .integration, rememberFrame: false)
            try await wait("Settings → Integration window visible", timeout: 8) {
                self.app.settings.window?.isVisible == true
                    && self.app.settings.window?.selectedPage == .integration
                    && self.app.settings.window?.integrationPane != nil
            }
            guard let settingsWindow = app.settings.window,
                  let pane = settingsWindow.integrationPane else {
                throw VerifyError("Settings → Integration pane did not appear")
            }
            // Verify Settings search finds Integration entries.
            if case .settingsSearch(let hits)? = app.client?.query(.settingsSearch(text: "ok-player")) {
                if !hits.contains(where: { $0.destination.id == .integration }) {
                    failures.append("integration_browser_and_companion:settings_search")
                }
            }
            pane.refreshButton.performClick(nil)
            let rows = Dictionary(uniqueKeysWithValues: pane.shownStatus.rows.map { ($0.id, $0) })
            if rows[.uriScheme]?.value == "Missing" || rows[.uriScheme] == nil {
                failures.append("integration_browser_and_companion:uri_scheme_status")
            }
            if rows[.fileAssociations]?.value == "Default" {
                failures.append("integration_browser_and_companion:truthful_file_associations")
            }
            if rows[.mediaControls]?.value != "Operational" {
                failures.append("integration_browser_and_companion:media_controls_status")
            }
            if rows[.fileReveal]?.value != "Ready" {
                failures.append("integration_browser_and_companion:file_reveal_status")
            }
            if rows[.browserBridge]?.value != "Operational" {
                failures.append("integration_browser_and_companion:browser_bridge_status")
            }
            if rows[.companionHandoff]?.value != "Operational" {
                failures.append("integration_browser_and_companion:companion_status")
            }
            // Copy Diagnostics and assert no raw file paths leak.
            pane.copyDiagnosticsButton.performClick(nil)
            let copied = NSPasteboard.general.string(forType: .string) ?? ""
            if !copied.contains("OK Player Integration Diagnostics")
                || copied.contains(options.fixture.path)
                || copied.contains(secondFixture.path) {
                failures.append("integration_browser_and_companion:copy_diagnostics_sanitized")
            }

        case .integrationToggleSchemeUi:
            guard let settingsWindow = app.settings.window,
                  let pane = settingsWindow.integrationPane else {
                throw VerifyError("Settings → Integration pane disappeared")
            }
            pane.uriSchemeSwitch.state = .off
            guard NSApp.sendAction(pane.uriSchemeSwitch.action!, to: pane.uriSchemeSwitch.target, from: pane.uriSchemeSwitch) else {
                throw VerifyError("Could not trigger ok-player:// switch")
            }
            try await wait("Settings → Integration badge updated to Off", timeout: 5) {
                pane.rowBadges[.uriScheme]?.stringValue == "Off"
            }
            let settingsFile = options.profile.appendingPathComponent("config/settings.json")
            if let data = try? Data(contentsOf: settingsFile),
               let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let integration = json["integration"] as? [String: Any],
               (integration["handle_uri_scheme"] as? Bool) == false {
                // Persisted cleanly!
            } else {
                failures.append("integration_browser_and_companion:uri_toggle_persistence")
            }
            // Toggle back on so the final screenshot shows active status cleanly.
            pane.uriSchemeSwitch.state = .on
            _ = NSApp.sendAction(pane.uriSchemeSwitch.action!, to: pane.uriSchemeSwitch.target, from: pane.uriSchemeSwitch)
            try await wait("Settings → Integration badge restored after re-enabling", timeout: 5) {
                pane.rowBadges[.uriScheme]?.stringValue != "Off"
            }

        case .capture:
            guard let name = step.name, let expect = step.expect else {
                throw VerifyError("Missing integration capture name or expectation")
            }
            if expect == .integrationSettings {
                guard let settingsWindow = app.settings.window, settingsWindow.isVisible else {
                    throw VerifyError("Settings window not visible for \(name)")
                }
                settingsWindow.contentView?.layoutSubtreeIfNeeded()
                settingsWindow.displayIfNeeded()
                let mode = try await captureSettingsImage(settingsWindow, name: name)
                observations.append([
                    "name": name,
                    "png": "\(name).png",
                    "capture": mode,
                    "appearance": options.appearance,
                    "window_id": settingsWindow.windowNumber,
                    "render_scale": 2,
                ])
                print("OKP_VERIFY captured \(name) via \(mode)")
            } else {
                try await captureIntegrationPlayback(name)
            }

        default:
            throw VerifyError("Unsupported integration action \(step.action.rawValue)")
        }
    }

    private func captureIntegrationPlayback(_ name: String) async throws {
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("Integration evidence lost the window or video plane")
        }
        root.layoutSubtreeIfNeeded()
        var frame: VideoEvidence?
        if snapshot.video != nil && snapshot.status != .ended {
            let width = Int((video.bounds.width * 2).rounded())
            let height = Int((video.bounds.height * 2).rounded())
            frame = try await captureVideoFrame(video, width: width, height: height)
        }
        guard let image = windowComposite(root: root, video: video, frame: frame?.image) else {
            throw VerifyError("Could not capture integration playback window for \(name)", blocked: true)
        }
        guard let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode PNG for \(name)", blocked: true)
        }
        let file = name + ".png"
        try png.write(to: options.output.appendingPathComponent(file))
        observations.append([
            "name": name,
            "png": file,
            "appearance": options.appearance,
            "playback": snapshot.status.rawValue,
            "source": snapshot.source?.location ?? "",
            "render_scale": 2,
        ])
        print("OKP_VERIFY captured \(name)")
    }
}
