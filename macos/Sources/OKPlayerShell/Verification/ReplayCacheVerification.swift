import AppKit

private struct ReplayLoopbackStats: Decodable {
    let clipSize: UInt64
    let counts: [String: Int]
}

@MainActor
extension VerifyRun {
    func performReplayCacheStep(_ step: VerificationScenario.Step) async throws {
        guard let base = options.httpFixture else {
            throw VerifyError("Replay cache scenario requires --verify-http-fixture")
        }
        func endpoint(_ path: String) -> String {
            base.appendingPathComponent(path).absoluteString
        }
        func fetchStats() async throws -> ReplayLoopbackStats {
            let (data, response) = try await URLSession.shared.data(from: base.appendingPathComponent("stats.json"))
            guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
                throw VerifyError("Loopback replay-cache stats endpoint failed")
            }
            return try SessionJSON.makeDecoder().decode(ReplayLoopbackStats.self, from: data)
        }
        func queryReplayCache() -> ReplayCacheView? {
            if case .replayCache(let view)? = app.client?.query(.replayCache) {
                return view
            }
            return nil
        }
        func hasCompletedReplay(bytes: UInt64) -> Bool {
            guard let view = queryReplayCache() else { return false }
            return view.entryCount == 1 && view.usedBytes == bytes && view.stagedBytes == 0
                && (view.activeSourceState == .cachedReady || view.activeSourceState == .playingCached)
        }
        // Replays are saved through yt-dlp, as on Linux; the loopback fake fetches the clip.
        func useFakeYtDlp() throws {
            guard let ytDlp = options.ytDlpExecutable else {
                throw VerifyError("Replay cache scenario requires --verify-yt-dlp")
            }
            guard app.client?.dispatch(.configureUrlResolver(
                mode: .executable,
                executable: ytDlp.path,
                timeoutMs: 10_000
            )) == .applied else {
                throw VerifyError("Could not configure fake yt-dlp executable")
            }
        }

        switch step.action {
        // MARK: - Scenario 1: settings-integration
        case .settingsIntegrationPrepare:
            try useFakeYtDlp()
            let clipA = endpoint("clip-a.mp4")
            let beforeSwaps = swaps
            app.openURL(clipA)
            try await wait("direct online item playing for Settings → Integration", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: clipA)
                    && self.swaps > beforeSwaps
            }
            try await wait("replay cache stored disposable online item", timeout: 10) {
                guard let view = queryReplayCache() else { return false }
                // The clip is short. Once it has ended nothing is active, and the copy is there.
                return view.entryCount == 1 && view.usedBytes > 0
                    && (view.activeSourceState == .cachedReady || self.snapshot.source == nil)
            }
            // Add a local file to Up Next so the scenario has a known queue and history entry.
            _ = app.client?.dispatch(.playlist(action: .queue(
                sources: [MediaSource(kind: .local, location: options.fixture.path)],
                mode: .append
            )))
            app.settings.show(page: .integration, rememberFrame: false)
            try await wait("Settings → Integration window visible with Replay Cache card", timeout: 8) {
                self.app.settings.window?.isVisible == true
                    && self.app.settings.window?.selectedPage == .integration
                    && self.app.settings.window?.integrationPane != nil
                    && self.app.settings.window?.replayCachePane != nil
            }
            // Verify Settings search routes replay-cache and history-retention queries to Integration.
            if case .settingsSearch(let replayHits)? = app.client?.query(.settingsSearch(text: "replay cache")),
               case .settingsSearch(let retentionHits)? = app.client?.query(.settingsSearch(text: "history retention")) {
                if !replayHits.contains(where: { $0.destination.id == .integration })
                    || !retentionHits.contains(where: { $0.destination.id == .integration }) {
                    failures.append("settings_integration:search_routing")
                }
            }

        case .settingsIntegrationInspectAndToggle:
            guard let settingsWindow = app.settings.window,
                  let integrationPane = settingsWindow.integrationPane,
                  let replayPane = settingsWindow.replayCachePane else {
                throw VerifyError("Settings → Integration cards did not appear")
            }

            // 1. Inspect truthful system integration capabilities.
            integrationPane.refreshButton.performClick(nil)
            let rows = Dictionary(uniqueKeysWithValues: integrationPane.shownStatus.rows.map { ($0.id, $0) })
            if rows[.fileAssociations]?.value == "Default" {
                failures.append("settings_integration:truthful_file_associations")
            }
            if rows[.uriScheme]?.value == "Missing" || rows[.uriScheme] == nil {
                failures.append("settings_integration:uri_scheme_status")
            }
            if rows[.mediaControls]?.value != "Operational" {
                failures.append("settings_integration:media_controls_status")
            }

            // 2. Toggle Private Session ON -> replay cache immediately pauses; toggle OFF -> restores.
            settingsWindow.privateSessionSwitch.state = .on
            guard NSApp.sendAction(settingsWindow.privateSessionSwitch.action!,
                                   to: settingsWindow.privateSessionSwitch.target,
                                   from: settingsWindow.privateSessionSwitch) else {
                throw VerifyError("Could not trigger Private session switch")
            }
            try await wait("Replay cache paused for private session", timeout: 5) {
                replayPane.shownView.privateSession
                    && replayPane.shownView.status == .private
                    && replayPane.statusBadgeLabel.stringValue == "Paused for private session"
            }
            settingsWindow.privateSessionSwitch.state = .off
            _ = NSApp.sendAction(settingsWindow.privateSessionSwitch.action!,
                                 to: settingsWindow.privateSessionSwitch.target,
                                 from: settingsWindow.privateSessionSwitch)
            try await wait("Replay cache restored after private session off", timeout: 5) {
                !replayPane.shownView.privateSession && replayPane.shownView.status != .private
            }

            // 3. Change History retention to 30 days and check persisted value.
            if let days30Index = settingsWindow.shownRetentionOptions.firstIndex(where: { $0.retention == .days30 }) {
                settingsWindow.retentionPopUp.selectItem(at: days30Index)
                _ = NSApp.sendAction(settingsWindow.retentionPopUp.action!,
                                     to: settingsWindow.retentionPopUp.target,
                                     from: settingsWindow.retentionPopUp)
            }
            try await wait("History retention updated to 30 days", timeout: 5) {
                settingsWindow.shownRetention == .days30
            }

            // 4. Exercise Clear Watch History confirmation (cancel preserves, confirm clears).
            let countBeforeClear = settingsWindow.shownHistoryEntryCount
            settingsWindow.clearHistoryButton.performClick(nil)
            try await wait("Clear Watch History confirmation shown", timeout: 5) {
                self.app.history.activeAlert != nil
            }
            if let alert = app.history.activeAlert, let cancelBtn = alert.buttons.first(where: { $0.title == "Cancel" }) {
                cancelBtn.performClick(nil)
            }
            try await wait("Clear Watch History cancel dismissed alert", timeout: 5) {
                self.app.history.activeAlert == nil
            }
            app.settings.refreshPrivacy()
            if settingsWindow.shownHistoryEntryCount != countBeforeClear {
                failures.append("settings_integration:clear_history_cancel")
            }
            settingsWindow.clearHistoryButton.performClick(nil)
            try await wait("Clear Watch History confirmation re-opened", timeout: 5) {
                self.app.history.activeAlert != nil
            }
            if let alert = app.history.activeAlert, let confirmBtn = alert.buttons.first(where: { $0.title == "Clear History" }) {
                confirmBtn.performClick(nil)
            }
            try await wait("Watch history cleared after confirmation", timeout: 5) {
                self.app.history.activeAlert == nil && settingsWindow.shownHistoryEntryCount == 0
            }

            // 5. Select 1 GiB replay-cache limit and verify persistence & usage readout.
            if options.control == "replay_cache_limit_persistence_disabled" {
                app.settings.writeReplayCacheLimit = { _ in .success(replayPane.shownView) }
            }
            let oneGiB: UInt64 = 1_073_741_824
            replayPane.limitPopUp.selectItem(withTitle: "1 GiB")
            guard NSApp.sendAction(replayPane.limitPopUp.action!,
                                   to: replayPane.limitPopUp.target,
                                   from: replayPane.limitPopUp) else {
                throw VerifyError("Could not trigger Replay cache limit popup")
            }
            let persistedOk = try await waitUntil(timeout: 3.0) {
                let settingsFile = self.options.profile.appendingPathComponent("config/settings.json")
                guard let data = try? Data(contentsOf: settingsFile),
                      let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                      let online = json["online_video"] as? [String: Any],
                      let limit = online["replay_cache_max_bytes"] as? NSNumber else {
                    return false
                }
                return limit.uint64Value == oneGiB
                    && replayPane.shownView.capacityBytes == oneGiB
                    && replayPane.usageLabel.stringValue.contains("1 GiB")
            }
            if !persistedOk {
                failures.append("settings_integration:limit_persistence")
            }

        // MARK: - Scenario 2: integration-replay-cache
        case .replayCacheCaptureAndHit:
            // Without yt-dlp nothing is saved and the status says so from the start (Linux).
            guard app.client?.dispatch(.configureUrlResolver(mode: .missing)) == .applied else {
                throw VerifyError("Could not switch session url resolver to missing mode")
            }
            let missingView = queryReplayCache()
            if missingView?.status != .toolUnavailable
                || missingView?.statusLabel != "yt-dlp is not installed" {
                failures.append("integration_replay_cache:missing_yt_dlp_status")
            }
            try useFakeYtDlp()
            let readyView = queryReplayCache()
            if readyView?.status != .idle
                || readyView?.statusLabel != "Ready for eligible public videos" {
                failures.append("integration_replay_cache:ready_status_label")
            }
            let initialStats = try await fetchStats()
            let clipSize = initialStats.clipSize
            let tinyBudget = clipSize + max(1, clipSize / 2)
            guard app.client?.dispatch(.replayCache(action: .setLimit(maxBytes: tinyBudget))) == .applied else {
                throw VerifyError("Could not configure tiny replay cache budget")
            }

            let clipA = endpoint("clip-a.mp4")
            let beforeFirstSwaps = swaps
            app.openURL(clipA)
            try await wait("clip-a playing over direct HTTP", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: clipA)
                    && self.swaps > beforeFirstSwaps
            }
            try await wait("clip-a cached locally within tiny budget", timeout: 10) {
                guard let view = queryReplayCache() else { return false }
                return view.status == .ready
                    && view.entryCount == 1
                    && view.usedBytes == clipSize
                    && view.activeSourceState == .cachedReady
            }
            let statsAfterCache = try await fetchStats()
            let hitsAfterCache = statsAfterCache.counts["clip-a.mp4"] ?? 0

            // Reopen clip-a the ordinary way (Open URL): any open of a saved page plays
            // the copy, with no new HTTP fetch. The negative control clears the cache
            // first, so the reopen has to stream and the check must catch it.
            _ = app.client?.dispatch(.close)
            try await wait("closed before plain reopen", timeout: 5) {
                self.snapshot.source == nil
            }
            if options.control == "replay_cache_cleared_before_reopen" {
                guard app.client?.dispatch(.replayCache(action: .clear)) == .applied else {
                    throw VerifyError("Could not clear the replay cache for the negative control")
                }
                try await wait("replay cache cleared for the negative control", timeout: 5) {
                    queryReplayCache()?.entryCount == 0
                }
            }
            let beforePlainSwaps = swaps
            app.openURL(clipA)
            try await wait("clip-a playing on plain reopen", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: clipA)
                    && self.swaps > beforePlainSwaps
            }
            let plainView = queryReplayCache()
            let statsAfterPlain = try await fetchStats()
            let hitsAfterPlain = statsAfterPlain.counts["clip-a.mp4"] ?? 0
            if plainView?.activeSourceState != .playingCached
                || plainView?.pinnedCount != 1
                || hitsAfterPlain != hitsAfterCache {
                failures.append("integration_replay_cache:plain_reopen_plays_copy")
            }

            if options.control == "replay_cache_cleared_before_reopen" {
                // The intentional miss starts a new save. Restore the cached hit that the
                // History and eviction checks need before closing or opening another clip.
                try await wait("clip-a cached again after the negative control", timeout: 10) {
                    hasCompletedReplay(bytes: clipSize)
                }
            }

            // Close and reopen clip-a from the History page: must play from the local replay
            // cache with ZERO new HTTP fetches.
            _ = app.client?.dispatch(.close)
            try await wait("closed before cached replay reopen", timeout: 5) {
                self.snapshot.source == nil
            }
            let statsBeforeHit = try await fetchStats()
            let hitsBeforeHit = statsBeforeHit.counts["clip-a.mp4"] ?? 0
            app.history.page.refresh()
            guard case .sections(let sections) = app.history.page.content,
                  let entry = sections.flatMap(\.entries).first(where: {
                      $0.source == MediaSource(kind: .url, location: clipA)
                  }) else {
                throw VerifyError("clip-a is missing from the History page")
            }
            let beforeHitSwaps = swaps
            app.history.page.open(entry, .fromStart)
            try await wait("clip-a playing on History reopen", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: clipA)
                    && self.swaps > beforeHitSwaps
            }
            let hitView = queryReplayCache()
            let statsAfterHit = try await fetchStats()
            let hitsAfterReopen = statsAfterHit.counts["clip-a.mp4"] ?? 0
            if hitView?.activeSourceState != .playingCached
                || hitView?.status != .playingCached
                || hitView?.pinnedCount != 1
                || hitsAfterReopen != hitsBeforeHit {
                failures.append("integration_replay_cache:cached_hit_and_coverage")
            }
            app.settings.show(page: .integration, rememberFrame: false)
            try await wait("Settings → Integration showing active cached replay", timeout: 8) {
                self.app.settings.window?.isVisible == true
                    && self.app.settings.window?.selectedPage == .integration
                    && self.app.settings.window?.replayCachePane != nil
            }
            app.settings.refreshReplayCache()

        case .replayCacheEvictMissPrivacyClear:
            guard let settingsWindow = app.settings.window,
                  let replayPane = settingsWindow.replayCachePane else {
                throw VerifyError("Settings → Integration replay pane missing")
            }
            let statsBeforeEvict = try await fetchStats()
            let clipSize = statsBeforeEvict.clipSize
            let clipAHitsBeforeEvict = statsBeforeEvict.counts["clip-a.mp4"] ?? 0

            // 1. Wait for clip-a's last reader. A pin at download admission would
            // reserve clip-a's bytes and give clip-b only half the space it needs.
            _ = app.client?.dispatch(.close)
            try await wait("clip-a closed and unpinned before eviction", timeout: 5) {
                self.snapshot.source == nil && queryReplayCache()?.pinnedCount == 0
            }
            let clipB = endpoint("clip-b.mp4")
            let clipBSource = MediaSource(kind: .url, location: clipB)
            let beforeBSwaps = swaps
            let deadline = ProcessInfo.processInfo.systemUptime + 12
            app.openURL(clipB)
            try await wait("clip-b playing", timeout: deadline - ProcessInfo.processInfo.systemUptime) {
                self.snapshot.status == .playing
                    && self.snapshot.source == clipBSource
                    && self.swaps > beforeBSwaps
            }
            try await wait("clip-b cached and clip-a evicted", timeout: deadline - ProcessInfo.processInfo.systemUptime) {
                self.snapshot.source == clipBSource && hasCompletedReplay(bytes: clipSize)
            }

            // 2. Reopen evicted clip-a from History -> cache miss falls back cleanly to streaming
            //    (HTTP count increases).
            let clipA = endpoint("clip-a.mp4")
            let beforeMissSwaps = swaps
            app.playFromHistory(MediaSource(kind: .url, location: clipA))
            try await wait("evicted clip-a fell back to streaming", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: clipA)
                    && self.swaps > beforeMissSwaps
            }
            let statsAfterMiss = try await fetchStats()
            if (statsAfterMiss.counts["clip-a.mp4"] ?? 0) <= clipAHitsBeforeEvict {
                failures.append("integration_replay_cache:miss_fallback_to_streaming")
            }

            // 3. Private session must never write to the replay cache.
            _ = app.client?.dispatch(.history(action: .setPrivate(enabled: true)))
            try await wait("Private session paused replay cache", timeout: 5) {
                queryReplayCache()?.status == .private
            }
            let clipC = endpoint("clip-c.mp4")
            let entriesBeforePrivate = queryReplayCache()?.entryCount ?? 0
            let beforeCSwaps = swaps
            app.openURL(clipC)
            try await wait("clip-c playing under private session", timeout: 12) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: clipC)
                    && self.swaps > beforeCSwaps
            }
            _ = try await waitUntil(timeout: 0.35) {
                (queryReplayCache()?.entryCount ?? 0) > entriesBeforePrivate
            }
            let privateView = queryReplayCache()
            if privateView?.status != .private
                || privateView?.activeSourceState != .excludedPrivate
                || (privateView?.entryCount ?? 0) > entriesBeforePrivate {
                failures.append("integration_replay_cache:private_no_writes")
            }
            _ = app.client?.dispatch(.history(action: .setPrivate(enabled: false)))

            // 4. Plant an unowned file inside the cache directory, disable replay cache, and Clear Cache.
            let filesDir = options.profile.appendingPathComponent("cache/replay-cache/files", isDirectory: true)
            let sentinel = filesDir.appendingPathComponent("user-sentinel.txt")
            try FileManager.default.createDirectory(at: filesDir, withIntermediateDirectories: true)
            try "keep-me".write(to: sentinel, atomically: true, encoding: .utf8)

            _ = app.client?.dispatch(.close)
            try await wait("closed media before disable and clear", timeout: 5) {
                self.snapshot.source == nil
            }
            app.settings.refreshReplayCache()
            replayPane.enabledSwitch.state = .off
            _ = NSApp.sendAction(replayPane.enabledSwitch.action!,
                                 to: replayPane.enabledSwitch.target,
                                 from: replayPane.enabledSwitch)
            try await wait("Replay cache disabled via Settings switch", timeout: 5) {
                replayPane.shownView.status == .disabled && !replayPane.shownView.enabled
            }
            replayPane.clearButton.performClick(nil)
            try await wait("Clear Cache removed all owned replay files", timeout: 5) {
                replayPane.shownView.entryCount == 0 && replayPane.shownView.usedBytes == 0
            }
            if !FileManager.default.fileExists(atPath: sentinel.path) {
                failures.append("integration_replay_cache:clear_preserves_unowned")
            }

        case .capture:
            guard let name = step.name, step.expect == .integrationSettings else {
                throw VerifyError("Missing replay cache capture name or expectation")
            }
            guard let settingsWindow = app.settings.window, settingsWindow.isVisible else {
                throw VerifyError("Settings window not visible for \(name)")
            }
            settingsWindow.contentView?.layoutSubtreeIfNeeded()
            if let replayPane = settingsWindow.replayCachePane,
               let documentView = settingsWindow.content.documentView {
                let frameInDoc = documentView.convert(replayPane.bounds, from: replayPane)
                let targetY = max(0, frameInDoc.minY - 24)
                settingsWindow.content.contentView.scroll(to: NSPoint(x: 0, y: targetY))
                settingsWindow.content.reflectScrolledClipView(settingsWindow.content.contentView)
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

        default:
            throw VerifyError("Unsupported replay cache action \(step.action.rawValue)")
        }
    }
}
