import AppKit

@MainActor
extension VerifyRun {
    /// `karaoke-live-progress`: job progress over the karaoke service's per-job WebSocket, with
    /// the 2 s status polling only as a fallback. The loopback fake
    /// (scripts/verify-macos-local.py, `karaoke_fixture(live=True)`) counts status polls and
    /// socket connections per job; while the socket is healthy a job must see no status poll.
    func performKaraokeLiveStep(_ step: VerificationScenario.Step) async throws {
        guard app.window != nil, app.client != nil, app.video != nil,
              let baseURL = options.httpFixture else {
            throw VerifyError("Karaoke live progress verification needs the player window, session, and loopback service",
                              blocked: true)
        }
        let music = app.music
        let controls = music.view
        let karaoke = app.karaoke
        let strip = karaoke.strip
        let dropping = options.fixture.deletingLastPathComponent()
            .appendingPathComponent("extras").appendingPathComponent("karaoke-drop.mp3")

        switch step.action {
        case .open:
            app.application(NSApp, open: [options.fixture])
            try await wait("audio track is playing in Compact Music with an idle Karaoke button") {
                self.snapshot.status == .playing && music.isActive && music.audioMetadata != nil &&
                    karaoke.displayed.state == .idle && controls.karaoke.isEnabled && strip.isHidden
            }

        case .karaokeLiveProgress:
            if options.control == "karaoke_live_ws_refused" {
                // Negative control: the service refuses the socket, so the player polls.
                try await triggerKaraokeControl(baseURL.appendingPathComponent("control/refuse-ws"))
            }
            guard case .applied = karaoke.configure(serviceUrl: baseURL.absoluteString, token: "verify-token") else {
                throw VerifyError("Failed to configure the loopback karaoke service")
            }
            controls.karaoke.performClick(nil)
            try await wait("job uploaded and the service stage shown with progress and Cancel") {
                karaoke.displayed.state == .processing && !strip.isHidden &&
                    strip.titleLabel.stringValue == "Separating vocals and instruments" &&
                    !strip.progressBar.isHidden && abs(strip.progressBar.doubleValue - 0.4) < 0.01 &&
                    strip.actionButton.title == "Cancel" && !strip.actionButton.isHidden
            }
            // Two heartbeat periods on a healthy socket: still no status poll.
            try await Task.sleep(nanoseconds: 2_200_000_000)
            let job = try await karaokeLiveStats()["1"]
            print("OKP_VERIFY karaoke live job 1 while running: \(job ?? [:])")
            if (job?["polls"] as? Int) != 0 || (job?["ws_connections"] as? Int ?? 0) < 1 {
                recordKaraokeFailure("karaoke_live:progress_over_ws")
            }

        case .karaokeLiveCancel:
            strip.actionButton.performClick(nil)
            try await wait("running job cancelled over live progress; the original keeps playing") {
                karaoke.displayed.state == .cancelled && strip.titleLabel.stringValue == "Karaoke cancelled" &&
                    strip.actionButton.title == "Try Again" && self.snapshot.status == .playing
            }
            // The UI switches to Cancelled at once; the job's worker notices the flag within one
            // live-progress read slice (250 ms) and only then posts the remote cancel. Give that
            // request a bounded window to reach the loopback service before asserting.
            var job = try await karaokeLiveStats()["1"]
            let limit = ProcessInfo.processInfo.systemUptime + 3
            while (job?["cancelled"] as? Bool) != true, ProcessInfo.processInfo.systemUptime < limit {
                try await Task.sleep(nanoseconds: 50_000_000)
                job = try await karaokeLiveStats()["1"]
            }
            print("OKP_VERIFY karaoke live job 1 after cancel: \(job ?? [:])")
            if (job?["cancelled"] as? Bool) != true {
                recordKaraokeFailure("karaoke_live:cancel_reached_service")
            }
            if (job?["polls"] as? Int) != 0 { recordKaraokeFailure("karaoke_live:progress_over_ws") }

        case .karaokeLiveReady:
            try await triggerKaraokeControl(baseURL.appendingPathComponent("control/release"))
            strip.actionButton.performClick(nil)
            try await wait("second job completed over live progress: instrumental selected", timeout: 25) {
                karaoke.displayed.state == .ready && karaoke.displayed.mode == .instrumental &&
                    self.instrumentalTrack?.selected == true
            }
            let job = try await karaokeLiveStats()["2"]
            print("OKP_VERIFY karaoke live job 2 at ready: \(job ?? [:])")
            if (job?["polls"] as? Int) != 0 || (job?["ws_connections"] as? Int ?? 0) < 1 {
                recordKaraokeFailure("karaoke_live:progress_over_ws")
            }

        case .karaokeLiveDrop:
            // The socket of this job dies mid-job; polling must finish it without an error.
            try await triggerKaraokeControl(baseURL.appendingPathComponent("control/accept-ws"))
            app.application(NSApp, open: [dropping])
            try await wait("second file loaded with karaoke reset") {
                self.snapshot.source?.location == dropping.path && self.snapshot.status == .playing &&
                    karaoke.displayed.state == .idle && strip.isHidden
            }
            controls.karaoke.performClick(nil)
            var sawFailure = false
            try await wait("job finished by status polling after the socket dropped", timeout: 30) {
                if karaoke.displayed.state == .failed { sawFailure = true }
                return karaoke.displayed.state == .ready && self.instrumentalTrack?.selected == true
            }
            let job = try await karaokeLiveStats()["3"]
            print("OKP_VERIFY karaoke live job 3 at ready: \(job ?? [:])")
            if sawFailure || (job?["ws_dropped"] as? Bool) != true || (job?["polls"] as? Int ?? 0) < 1 {
                recordKaraokeFailure("karaoke_live:drop_falls_back_to_polling")
            }

        case .capture:
            guard let window = app.window, let video = app.video, let name = step.name, let expected = step.expect else {
                throw VerifyError("Missing Karaoke live progress checkpoint")
            }
            try await captureKaraoke(name, expected: expected, window: window, video: video)

        case .closeMedia:
            try await performWindowStep(step)
            try await wait("karaoke cleared after close") {
                karaoke.displayed.state == .unavailable && strip.isHidden
            }

        default:
            throw VerifyError("Unsupported Karaoke live progress step \(step.action.rawValue)")
        }
    }

    /// Per-job counters of the loopback service, keyed by job id.
    private func karaokeLiveStats() async throws -> [String: [String: Any]] {
        guard let baseURL = options.httpFixture else { return [:] }
        var request = URLRequest(url: baseURL.appendingPathComponent("control/stats"))
        request.timeoutInterval = 5
        let (data, _) = try await URLSession.shared.data(for: request)
        return (try JSONSerialization.jsonObject(with: data) as? [String: [String: Any]]) ?? [:]
    }
}
