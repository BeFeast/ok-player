import AppKit

@MainActor
extension VerifyRun {
    func performLyricsStep(_ step: VerificationScenario.Step) async throws {
        guard let window = app.window, let client = app.client, let video = app.video else {
            throw VerifyError("Local Lyrics verification needs the player window and session", blocked: true)
        }
        let music = app.music
        let controls = music.view
        let lyrics = app.lyrics
        let panel = lyrics.panel
        let extras = options.fixture.deletingLastPathComponent().appendingPathComponent("extras")
        let plain = extras.appendingPathComponent("lyrics-plain.mp3")
        let malformed = extras.appendingPathComponent("lyrics-malformed.mp3")
        let missing = extras.appendingPathComponent("lyrics-missing.mp3")

        switch step.action {
        case .open:
            initialFrame = window.frame
            app.application(NSApp, open: [options.fixture])
            try await wait("synced audio track is playing in Compact Music") {
                self.snapshot.status == .playing && music.isActive &&
                    music.audioMetadata != nil && self.snapshot.timePos != nil
            }
            controls.lyrics.performClick(nil)
            try await wait("local synced LRC sidecar loaded into Lyrics view") {
                lyrics.isShown && controls.lyricsShown && panel.displayedState == .synced &&
                    panel.syncedRowButtons.count == 18 && panel.displayedSource?.location == self.options.fixture.path
            }
            if panel.syncedRowButtons.contains(where: { $0.line.text.contains("ignored malformed") }) ||
                !panel.syncedRowButtons[8].line.isGap || panel.syncedRowButtons[8].line.text != "♪" {
                recordLyricsFailure("lyrics_sidecar:lrc_parsing")
            }
            // Wait for real playback to cross past line 1 (1.0s) so live timing is observed.
            try await wait("playback advanced past the second synced line") {
                self.snapshot.status == .playing && (self.snapshot.timePos ?? 0) >= 1.25
            }
            if lyrics.syncsActiveLine {
                try await wait("live playback highlighted an active lyric line") {
                    guard let active = panel.displayedActiveIndex else { return false }
                    return active >= 1 && panel.syncedRowButtons[active].isActiveLine
                }
            } else if panel.displayedActiveIndex != nil {
                recordLyricsFailure("lyrics_sidecar:active_highlight")
            }

        case .lyricsAdvance:
            guard let target = step.seconds else { throw VerifyError("Missing lyrics_advance timestamp") }
            if snapshot.status == .playing {
                controls.play.performClick(nil)
                try await wait("paused before seeking to later synced lyric line") { self.snapshot.status == .paused }
            }
            client.dispatch(.seek(seconds: target, mode: .absolute, precision: .exact))
            try await wait("playhead reached later lyric line") {
                abs((self.snapshot.timePos ?? -1) - target) < 0.35
            }
            window.contentView?.layoutSubtreeIfNeeded()
            if lyrics.syncsActiveLine {
                try await wait("active line highlighted and scrolled down into viewport") {
                    panel.displayedActiveIndex == 13 &&
                        panel.syncedRowButtons[13].isActiveLine &&
                        panel.scrollOffsetY > 0 &&
                        panel.isRowVisibleInViewport(13)
                }
            }
            if panel.displayedActiveIndex != 13 || !panel.syncedRowButtons[13].isActiveLine ||
                panel.scrollOffsetY <= 0 || !panel.isRowVisibleInViewport(13) {
                recordLyricsFailure("lyrics_sidecar:active_highlight")
            }
            lyricsDeepScrollOffset = panel.scrollOffsetY

        case .lyricsSeekBack:
            guard let target = step.seconds, let duration = snapshot.duration else {
                throw VerifyError("Missing lyrics_seek_back timestamp")
            }
            window.contentView?.layoutSubtreeIfNeeded()
            let seek = controls.seek
            let x = ScrubberView.inset + (seek.bounds.width - 2 * ScrubberView.inset) * target / duration
            let point = seek.convert(CGPoint(x: x, y: seek.bounds.midY), to: nil)
            for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
                try sendLyricsMouse(type, at: point, in: window)
            }
            try await wait("backward seek landed near earlier lyric line") {
                abs((self.snapshot.timePos ?? -1) - target) < 0.35
            }
            if lyrics.syncsActiveLine {
                try await wait("backward seek moved highlight and scroll back up") {
                    panel.displayedActiveIndex == 2 &&
                        panel.syncedRowButtons[2].isActiveLine &&
                        panel.scrollOffsetY < self.lyricsDeepScrollOffset &&
                        panel.isRowVisibleInViewport(2)
                }
            }
            if panel.displayedActiveIndex != 2 || !panel.syncedRowButtons[2].isActiveLine ||
                panel.scrollOffsetY >= lyricsDeepScrollOffset || !panel.isRowVisibleInViewport(2) {
                recordLyricsFailure("lyrics_sidecar:active_highlight")
            }

        case .lyricsClickRow:
            guard panel.syncedRowButtons.indices.contains(10) else {
                throw VerifyError("Expected synced row 10 to click")
            }
            let expectedTime = panel.syncedRowButtons[10].line.timeSeconds
            panel.syncedRowButtons[10].performClick(nil)
            try await wait("clicking timed lyric row sought playback") {
                abs((self.snapshot.timePos ?? -1) - expectedTime) < 0.35
            }
            if lyrics.syncsActiveLine {
                try await wait("clicked lyric row became active and visible") {
                    panel.displayedActiveIndex == 10 &&
                        panel.syncedRowButtons[10].isActiveLine &&
                        panel.isRowVisibleInViewport(10)
                }
            }
            if panel.displayedActiveIndex != 10 || !panel.syncedRowButtons[10].isActiveLine ||
                !panel.isRowVisibleInViewport(10) {
                recordLyricsFailure("lyrics_sidecar:active_highlight")
            }

        case .lyricsSwitchPlain:
            app.application(NSApp, open: [plain])
            try await wait("plain LRC track loaded without stale synced lyrics") {
                self.snapshot.source?.location == plain.path &&
                    panel.displayedSource?.location == plain.path &&
                    panel.displayedState == .plain &&
                    (self.snapshot.status == .playing || self.snapshot.status == .paused)
            }
            if snapshot.status == .playing {
                controls.play.performClick(nil)
                try await wait("plain LRC track paused") { self.snapshot.status == .paused }
            }
            let labels = panel.plainRowLabels.map(\.stringValue)
            if panel.headerText != "LYRICS · NOT SYNCED" || !panel.syncedRowButtons.isEmpty ||
                panel.displayedActiveIndex != nil || labels.count != 6 ||
                labels.first != "Wander down the boulevard" ||
                labels.contains(where: { $0.contains("City lights") || $0.contains("radio on low") }) {
                recordLyricsFailure("lyrics_sidecar:plain_and_no_stale")
            }

        case .lyricsSwitchMalformed:
            app.application(NSApp, open: [malformed])
            try await wait("malformed LRC track resolved to honest invalid fallback") {
                self.snapshot.source?.location == malformed.path &&
                    panel.displayedSource?.location == malformed.path &&
                    panel.displayedState == .invalid
            }
            if !panel.syncedRowButtons.isEmpty || !panel.plainRowLabels.isEmpty ||
                panel.fallbackText != "Local lyrics file could not be read" {
                recordLyricsFailure("lyrics_sidecar:malformed_fallback")
            }

        case .lyricsSwitchMissing:
            app.application(NSApp, open: [missing])
            try await wait("missing LRC track resolved to honest missing fallback") {
                self.snapshot.source?.location == missing.path &&
                    panel.displayedSource?.location == missing.path &&
                    panel.displayedState == .missing &&
                    (self.snapshot.status == .playing || self.snapshot.status == .paused)
            }
            if snapshot.status == .playing {
                controls.play.performClick(nil)
                try await wait("missing LRC track paused") { self.snapshot.status == .paused }
            }
            if !panel.syncedRowButtons.isEmpty || !panel.plainRowLabels.isEmpty ||
                panel.fallbackText != "No lyrics found for this track" {
                recordLyricsFailure("lyrics_sidecar:missing_fallback")
            }

        case .capture:
            guard let name = step.name, let expected = step.expect else {
                throw VerifyError("Missing Lyrics checkpoint")
            }
            try await captureLyrics(name, expected: expected, window: window, video: video, prefix: "lyrics_sidecar")

        case .closeMedia:
            try await performWindowStep(step)
            if lyrics.isShown || !panel.isHidden || panel.displayedState != .unavailable ||
                !panel.syncedRowButtons.isEmpty || !panel.plainRowLabels.isEmpty {
                recordLyricsFailure("lyrics_sidecar:close_cleanup")
            }

        default:
            throw VerifyError("Unsupported Lyrics step \(step.action.rawValue)")
        }
    }

    func performLyricsLookupStep(_ step: VerificationScenario.Step) async throws {
        guard let window = app.window, let client = app.client, let video = app.video,
              let baseURL = options.httpFixture else {
            throw VerifyError("LRCLIB lookup verification needs the player window, session, and loopback fixture", blocked: true)
        }
        let music = app.music
        let controls = music.view
        let lyrics = app.lyrics
        let panel = lyrics.panel
        let extras = options.fixture.deletingLastPathComponent().appendingPathComponent("extras")
        let synced = extras.appendingPathComponent("lyrics-lookup-synced.mp3")
        let fuzzyPlain = extras.appendingPathComponent("lyrics-lookup-fuzzy-plain.mp3")
        let instrumental = extras.appendingPathComponent("lyrics-lookup-instrumental.mp3")
        let miss = extras.appendingPathComponent("lyrics-lookup-miss.mp3")
        let timeout = extras.appendingPathComponent("lyrics-lookup-timeout.mp3")
        let sidecar = extras.appendingPathComponent("lyrics-lookup-sidecar.mp3")

        switch step.action {
        case .open:
            initialFrame = window.frame
            guard case .applied = lyrics.configureLookup(baseUrl: baseURL.absoluteString, timeoutMs: 6000) else {
                throw VerifyError("Failed to configure loopback LRCLIB fixture endpoint")
            }
            app.application(NSApp, open: [options.fixture])
            try await wait("slow audio track is playing in Compact Music") {
                self.snapshot.status == .playing && music.isActive &&
                    music.audioMetadata?.title == "Slow Signal" && self.snapshot.duration != nil
            }
            controls.play.performClick(nil)
            try await wait("slow track paused for deterministic lookup verification") {
                self.snapshot.status == .paused
            }
            controls.lyrics.performClick(nil)
            try await wait("on-demand missing state shown without automatic network lookup") {
                lyrics.isShown && controls.lyricsShown && panel.displayedState == .missing &&
                    panel.displayed.canLookupOnline && !panel.displayed.lookupInFlight &&
                    !panel.lookupButton.isHidden && panel.cancelButton.isHidden
            }

        case .lyricsLookupLoading:
            panel.lookupButton.performClick(nil)
            try await wait("in-flight LRCLIB loading state with Cancel button") {
                panel.displayedState == .loading && panel.displayed.lookupInFlight &&
                    !panel.loadingSpinner.isHidden && !panel.cancelButton.isHidden &&
                    panel.lookupButton.isHidden
            }

        case .lyricsLookupCancelSwitch:
            panel.cancelButton.performClick(nil)
            if lyrics.allowsCancel {
                try await wait("in-flight lookup cancelled cleanly") {
                    !panel.displayed.lookupInFlight && panel.displayedState == .missing &&
                        panel.fallbackText == "Lyrics lookup cancelled" &&
                        !panel.lookupButton.isHidden && panel.cancelButton.isHidden
                }
                // Re-start slow lookup so we also verify cancellation on track switch.
                panel.lookupButton.performClick(nil)
                try await wait("second slow lookup in flight before track switch") {
                    panel.displayedState == .loading && panel.displayed.lookupInFlight
                }
            } else {
                try await Task.sleep(nanoseconds: 200_000_000)
                if panel.displayed.lookupInFlight || panel.displayedState == .loading {
                    recordLyricsFailure("lyrics_lookup:cancel_in_flight")
                }
            }

            // Switch to Track 2 while Track 1 lookup is in flight, then release Track 1 on the server.
            app.application(NSApp, open: [synced])
            try await triggerLoopbackControl(baseURL.appendingPathComponent("control/release-slow"))
            try await wait("Track 2 loaded in on-demand missing state without stale Track 1 lyrics") {
                self.snapshot.source?.location == synced.path &&
                    panel.displayedSource?.location == synced.path &&
                    panel.displayedState == .missing &&
                    panel.displayed.canLookupOnline &&
                    (self.snapshot.status == .playing || self.snapshot.status == .paused)
            }
            if snapshot.status == .playing {
                controls.play.performClick(nil)
                try await wait("Track 2 paused") { self.snapshot.status == .paused }
            }
            try await Task.sleep(nanoseconds: 250_000_000)
            if panel.displayedState != .missing || !panel.syncedRowButtons.isEmpty ||
                panel.displayedSource?.location != synced.path {
                recordLyricsFailure("lyrics_lookup:cancel_on_track_switch")
            }

        case .lyricsLookupSynced:
            panel.lookupButton.performClick(nil)
            try await wait("LRCLIB exact synced lyrics loaded") {
                panel.displayedState == .synced && panel.displayedOrigin == .lrclibExact &&
                    panel.syncedRowButtons.count == 16 && panel.displayedSource?.location == synced.path
            }
            client.dispatch(.seek(seconds: 13.8, mode: .absolute, precision: .exact))
            try await wait("seek highlighted synced LRCLIB line and scrolled into viewport") {
                abs((self.snapshot.timePos ?? -1) - 13.8) < 0.35 &&
                    panel.displayedActiveIndex == 11 &&
                    panel.syncedRowButtons[11].isActiveLine &&
                    panel.scrollOffsetY > 0 &&
                    panel.isRowVisibleInViewport(11)
            }
            if panel.originBadgeLabel.stringValue != "LRCLIB" || panel.originBadgeLabel.isHidden {
                recordLyricsFailure("lyrics_lookup:synced_origin")
            }

        case .lyricsLookupFuzzyPlain:
            app.application(NSApp, open: [fuzzyPlain])
            try await wait("fuzzy plain track ready for on-demand lookup") {
                self.snapshot.source?.location == fuzzyPlain.path &&
                    panel.displayedSource?.location == fuzzyPlain.path &&
                    panel.displayedState == .missing && panel.displayed.canLookupOnline
            }
            panel.lookupButton.performClick(nil)
            try await wait("LRCLIB fuzzy search fallback returned plain lyrics") {
                panel.displayedState == .plain && panel.displayedOrigin == .lrclibSearch &&
                    panel.headerText == "LYRICS · NOT SYNCED" &&
                    panel.plainRowLabels.count == 4 &&
                    panel.plainRowLabels.first?.stringValue == "Fog lifts softly from the pier"
            }

        case .lyricsLookupInstrumental:
            app.application(NSApp, open: [instrumental])
            try await wait("instrumental track ready for on-demand lookup") {
                self.snapshot.source?.location == instrumental.path &&
                    panel.displayedSource?.location == instrumental.path &&
                    panel.displayedState == .missing && panel.displayed.canLookupOnline &&
                    (self.snapshot.status == .playing || self.snapshot.status == .paused)
            }
            if snapshot.status == .playing {
                controls.play.performClick(nil)
                try await wait("instrumental track paused") { self.snapshot.status == .paused }
            }
            panel.lookupButton.performClick(nil)
            try await wait("honest instrumental state rendered") {
                panel.displayedState == .instrumental &&
                    panel.displayedOrigin == .lrclibExact &&
                    panel.fallbackText == "Instrumental track" &&
                    panel.lookupButton.isHidden && panel.cancelButton.isHidden &&
                    panel.syncedRowButtons.isEmpty && panel.plainRowLabels.isEmpty
            }

        case .lyricsLookupUnavailable:
            app.application(NSApp, open: [miss])
            try await wait("miss track ready for on-demand lookup") {
                self.snapshot.source?.location == miss.path &&
                    panel.displayedSource?.location == miss.path &&
                    panel.displayedState == .missing && panel.displayed.canLookupOnline &&
                    (self.snapshot.status == .playing || self.snapshot.status == .paused)
            }
            if snapshot.status == .playing {
                controls.play.performClick(nil)
                try await wait("miss track paused") { self.snapshot.status == .paused }
            }
            panel.lookupButton.performClick(nil)
            try await wait("honest unavailable/not-found state rendered") {
                panel.displayedState == .notFound &&
                    panel.fallbackText == "No lyrics found on LRCLIB" &&
                    !panel.lookupButton.isHidden && panel.lookupButton.title == "Try again"
            }

        case .lyricsLookupTimeout:
            guard case .applied = lyrics.configureLookup(baseUrl: baseURL.absoluteString, timeoutMs: 800) else {
                throw VerifyError("Failed to shorten timeout for timeout step")
            }
            app.application(NSApp, open: [timeout])
            try await wait("timeout track ready for on-demand lookup") {
                self.snapshot.source?.location == timeout.path &&
                    panel.displayedSource?.location == timeout.path &&
                    panel.displayedState == .missing && panel.displayed.canLookupOnline
            }
            panel.lookupButton.performClick(nil)
            try await wait("honest timeout error state rendered") {
                panel.displayedState == .error &&
                    panel.fallbackText == "Lyrics lookup timed out" &&
                    !panel.lookupButton.isHidden && panel.lookupButton.title == "Try again"
            }
            _ = lyrics.configureLookup(baseUrl: baseURL.absoluteString, timeoutMs: 6000)

        case .lyricsLookupCacheSidecar:
            // 1) Reopen Midnight Echo -> instant local disk cache hit, zero extra HTTP calls.
            app.application(NSApp, open: [synced])
            try await wait("reopened track resolved directly from disk cache") {
                self.snapshot.source?.location == synced.path &&
                    panel.displayedSource?.location == synced.path &&
                    panel.displayedState == .synced &&
                    panel.displayedOrigin == .cache &&
                    panel.originBadgeLabel.stringValue == "Cached" &&
                    panel.syncedRowButtons.count == 16
            }

            // 2) Open same-metadata track WITH a local sidecar -> sidecar beats cache & LRCLIB.
            app.application(NSApp, open: [sidecar])
            try await wait("local sidecar won over cached LRCLIB lyrics") {
                self.snapshot.source?.location == sidecar.path &&
                    panel.displayedSource?.location == sidecar.path &&
                    panel.displayedState == .synced &&
                    panel.displayedOrigin == .sidecar &&
                    panel.syncedRowButtons.first?.line.text == "Sidecar always wins over cache"
            }

            // 3) Private Session on the playing track: the lookup in flight is cancelled at once, its late
            //    answer is dropped, and nothing new is asked.
            try await triggerLoopbackControl(baseURL.appendingPathComponent("control/hold-slow"))
            app.application(NSApp, open: [options.fixture])
            try await wait("slow track is open again with the lookup button") {
                self.snapshot.source?.location == self.options.fixture.path &&
                    (self.snapshot.status == .playing || self.snapshot.status == .paused) &&
                    music.isActive && lyrics.isShown &&
                    panel.displayedSource?.location == self.options.fixture.path &&
                    panel.displayedState == .missing && panel.displayed.canLookupOnline && !panel.lookupButton.isHidden
            }
            _ = client.dispatch(.setPaused(paused: false))
            try await wait("slow track is playing again") { self.snapshot.status == .playing }
            panel.lookupButton.performClick(nil)
            try await wait("slow lookup in flight before Private Session") {
                panel.displayedState == .loading && panel.displayed.lookupInFlight && !panel.cancelButton.isHidden
            }
            guard let start = snapshot.timePos else { throw VerifyError("No clock before Private Session") }
            func hidesLookup() -> Bool {
                client.store.privateSession && snapshot.source?.location == options.fixture.path && lyrics.isShown &&
                    controls.lyricsShown && !panel.isHidden && panel.displayedState == .missing &&
                    panel.displayed.privateSession && !panel.displayed.canLookupOnline &&
                    !panel.displayed.lookupInFlight && panel.lookupButton.isHidden && panel.cancelButton.isHidden &&
                    panel.syncedRowButtons.isEmpty && panel.plainRowLabels.isEmpty
            }
            let changed = ProcessInfo.processInfo.systemUptime
            _ = client.dispatch(.history(action: .setPrivate(enabled: true)))
            try await wait("Private Session cancelled the lookup of the playing track") { hidesLookup() }
            let hiddenAfter = ProcessInfo.processInfo.systemUptime - changed
            if hiddenAfter > 0.5 { recordLyricsFailure("lyrics_lookup:private_session_delay") }
            let rejected = lyrics.requestOnlineLookup()
            if case .rejected(let reason, _) = rejected, reason == .unavailable {
                interactionChecks.append(["name": "lyrics-private-lookup", "rejection": reason.rawValue,
                                          "panel_visible": lyrics.isShown, "lookup_hidden": panel.lookupButton.isHidden,
                                          "hidden_after": hiddenAfter])
            } else {
                recordLyricsFailure("lyrics_lookup:private_session_block")
            }
            try await triggerLoopbackControl(baseURL.appendingPathComponent("control/release-slow"))
            try await Task.sleep(nanoseconds: 400_000_000)
            if !hidesLookup() || cachesLyrics("Late stale slow track lyrics") {
                recordLyricsFailure("lyrics_lookup:private_late_answer")
            }
            guard snapshot.status == .playing, let now = snapshot.timePos, now > start, now < start + 8 else {
                throw VerifyError("Private Session interrupted the playing track")
            }

            // 4) The same track, public again: the lookup is offered and answers.
            _ = client.dispatch(.history(action: .setPrivate(enabled: false)))
            try await wait("the lookup is offered again after Private Session") {
                !client.store.privateSession && self.snapshot.source?.location == self.options.fixture.path &&
                    self.snapshot.status == .playing && panel.displayedState == .missing &&
                    !panel.displayed.privateSession && panel.displayed.canLookupOnline && !panel.lookupButton.isHidden
            }
            panel.lookupButton.performClick(nil)
            try await wait("the lookup after Private Session answers") {
                panel.displayedState == .synced && panel.displayedOrigin == .lrclibExact &&
                    panel.syncedRowButtons.first?.line.text == "Late stale slow track lyrics"
            }
            guard cachesLyrics("Late stale slow track lyrics") else {
                throw VerifyError("The cache check does not find lyrics that were just saved")
            }

            // 5) A track opened inside Private Session has no online lookup either.
            _ = client.dispatch(.history(action: .setPrivate(enabled: true)))
            app.application(NSApp, open: [miss])
            try await wait("private session hides online lookup control") {
                client.store.privateSession && self.snapshot.source?.location == miss.path && music.isActive &&
                    lyrics.isShown && controls.lyricsShown && !panel.isHidden &&
                    panel.displayedSource?.location == miss.path && panel.displayedState == .missing &&
                    panel.displayed.privateSession && !panel.displayed.canLookupOnline &&
                    panel.lookupButton.isHidden
            }
            if case .rejected(let reason, _) = lyrics.requestOnlineLookup(), reason == .unavailable {} else {
                recordLyricsFailure("lyrics_lookup:private_session_block")
            }

        case .capture:
            guard let name = step.name, let expected = step.expect else {
                throw VerifyError("Missing Lyrics Lookup checkpoint")
            }
            try await captureLyrics(name, expected: expected, window: window, video: video, prefix: "lyrics_lookup")

        case .closeMedia:
            // File > Close Media on the private track. The public track comes back paused when that
            // session ends, and is closed as well.
            for isPrivate in [true, false] {
                try await performWindowStep(step)
                if lyrics.isShown || !panel.isHidden || panel.displayedState != .unavailable ||
                    !panel.syncedRowButtons.isEmpty || !panel.plainRowLabels.isEmpty {
                    recordLyricsFailure("lyrics_lookup:close_cleanup")
                }
                guard isPrivate else { break }
                _ = client.dispatch(.history(action: .setPrivate(enabled: false)))
                try await wait("the public track is back, paused") {
                    !client.store.privateSession && self.snapshot.status == .paused &&
                        self.snapshot.source?.location == self.options.fixture.path
                }
            }
            try await wait("normal session after Close Media") {
                !client.store.privateSession && self.snapshot.source == nil && self.app.history.showsWelcome
            }

        default:
            throw VerifyError("Unsupported Lyrics Lookup step \(step.action.rawValue)")
        }
    }

    private func cachesLyrics(_ line: String) -> Bool {
        let cache = options.profile.appendingPathComponent("cache")
        let files = FileManager.default.enumerator(at: cache, includingPropertiesForKeys: nil)
        return files?.contains { ($0 as? URL).flatMap { try? Data(contentsOf: $0) }?.range(of: Data(line.utf8)) != nil } ?? false
    }

    private func triggerLoopbackControl(_ url: URL) async throws {
        var request = URLRequest(url: url)
        request.timeoutInterval = 5
        _ = try await URLSession.shared.data(for: request)
    }

    private func recordLyricsFailure(_ code: String) {
        if !failures.contains(code) { failures.append(code) }
    }

    private func sendLyricsMouse(_ type: NSEvent.EventType, at point: NSPoint, in window: NSWindow) throws {
        guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                                             timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                             context: nil, eventNumber: 0, clickCount: 1,
                                             pressure: type == .leftMouseDown ? 1 : 0) else {
            throw VerifyError("Cannot create Lyrics mouse input")
        }
        window.sendEvent(event)
    }

    private func captureLyrics(_ name: String, expected: VerificationScenario.Expectation,
                               window: NSWindow, video: VideoView, prefix: String) async throws {
        try await Task.sleep(nanoseconds: 330_000_000)
        guard let root = window.contentView else { throw VerifyError("Lyrics capture lost its window", blocked: true) }
        root.layoutSubtreeIfNeeded()
        let panel = app.lyrics.panel
        let expectedState: LyricsLookupState = switch expected {
        case .lyricsLoading: .loading
        case .lyricsSynced: .synced
        case .lyricsPlain: .plain
        case .lyricsInstrumental: .instrumental
        case .lyricsNotFound: .notFound
        case .lyricsMissing: .missing
        default: .unavailable
        }
        if !app.music.isActive || !app.lyrics.isShown || panel.isHidden || panel.displayedState != expectedState {
            recordLyricsFailure("\(prefix):checkpoint_\(name)")
        }

        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let compositor = await captureCompositor(width: width, height: height)
        guard let image = compositor ?? windowComposite(root: root, video: video, frame: nil),
              let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode Lyrics evidence", blocked: true)
        }
        let file = options.output.appendingPathComponent(name + ".png")
        try png.write(to: file)
        var observation: [String: Any] = [
            "name": name, "png": file.lastPathComponent, "frame_points": dimensions(window.frame),
            "capture": compositor == nil ? "app_composite_2x" : "window_compositor_2x",
            "lyrics_state": panel.displayedState.rawValue,
            "lyrics_origin": panel.displayedOrigin.rawValue,
            "lyrics_header": panel.headerText,
            "scroll_offset_y": Double(panel.scrollOffsetY),
            "synced_rows": panel.syncedRowButtons.count,
            "plain_rows": panel.plainRowLabels.count,
            "lookup_in_flight": panel.displayed.lookupInFlight,
            "can_lookup_online": panel.displayed.canLookupOnline,
        ]
        if let active = panel.displayedActiveIndex {
            observation["active_index"] = active
        }
        observations.append(observation)
        print("OKP_VERIFY captured \(name)")
    }
}
