import AppKit

@MainActor
extension VerifyRun {
    /// `karaoke-history`: the karaoke badge on Welcome and History rows follows the cache, and
    /// Open in Karaoke plays the cached result without a new upload (the harness counts the
    /// loopback fake's uploads).
    func performKaraokeHistoryStep(_ step: VerificationScenario.Step) async throws {
        guard let window = app.window, let video = app.video, let baseURL = options.httpFixture else {
            throw VerifyError("Karaoke history verification needs the player window and loopback service",
                              blocked: true)
        }
        let karaoke = app.karaoke
        let controls = app.music.view
        let history = app.history
        let fixtureID = "local:\(options.fixture.path)"

        switch step.action {
        case .open:
            initialFrame = window.frame
            app.application(NSApp, open: [options.fixture])
            try await wait("audio file playing with an idle Karaoke button") {
                self.snapshot.status == .playing && self.app.music.isActive && karaoke.displayed.state == .idle &&
                    controls.karaoke.isEnabled
            }

        case .karaokeHistoryReady:
            guard case .applied = karaoke.configure(serviceUrl: baseURL.absoluteString, token: "verify-token") else {
                throw VerifyError("Failed to configure the loopback karaoke service")
            }
            var request = URLRequest(url: baseURL.appendingPathComponent("control/release"))
            request.timeoutInterval = 5
            _ = try await URLSession.shared.data(for: request)
            controls.karaoke.performClick(nil)
            try await wait("first karaoke job completed and cached", timeout: 25) {
                karaoke.displayed.state == .ready && self.karaokeInstrumental?.selected == true
            }

        case .closeMedia:
            try await performWindowStep(step)
            try await wait("karaoke cleared after close") { karaoke.displayed.state == .unavailable }

        case .karaokeHistoryBadge:
            do {
                try await wait("Welcome card shows the karaoke badge") {
                    history.welcome.entries.first { $0.id == fixtureID }?.hasKaraoke == true &&
                        history.shelfBounds["karaoke-badge:\(fixtureID)"] != nil
                }
            } catch {
                recordKaraokeHistoryFailure("karaoke_history:badge_shown")
            }
            history.showHistory()
            do {
                try await wait("History row shows the karaoke badge") {
                    self.karaokeHistoryRow(fixtureID)?.hasKaraoke == true &&
                        history.pageBounds["karaoke-badge:\(fixtureID)"] != nil
                }
            } catch {
                recordKaraokeHistoryFailure("karaoke_history:badge_shown")
            }
            history.hideHistory()
            try await wait("back on the Welcome shelf") { history.showsWelcome && !history.showsInlineHistory }

        case .karaokeHistoryOpen:
            guard let entry = history.welcome.entries.first(where: { $0.id == fixtureID }) else {
                throw VerifyError("The karaoke fixture is not on the Welcome shelf")
            }
            let started = ProcessInfo.processInfo.systemUptime
            if entry.hasKaraoke {
                history.welcome.openInKaraoke(entry)
            } else {
                // Negative control: no badge, so reach the same action without it.
                history.welcome.onOpenInKaraoke(entry.source, nil)
            }
            try await wait("Open in Karaoke plays the cached instrumental", timeout: 10) {
                self.snapshot.source?.location == self.options.fixture.path && self.snapshot.status == .playing &&
                    karaoke.displayed.state == .ready && karaoke.displayed.mode == .instrumental &&
                    self.karaokeInstrumental?.selected == true
            }
            print("OKP_VERIFY open in karaoke took \(ProcessInfo.processInfo.systemUptime - started) s")

        case .karaokeHistoryStale:
            let later = Date().addingTimeInterval(120)
            try FileManager.default.setAttributes([.modificationDate: later], ofItemAtPath: options.fixture.path)
            history.showHistory()
            try await wait("a changed file loses the badge on History") {
                guard let row = self.karaokeHistoryRow(fixtureID) else { return false }
                return !row.hasKaraoke && history.pageBounds["karaoke-badge:\(fixtureID)"] == nil
            }
            history.hideHistory()
            try await wait("and on the Welcome shelf") {
                history.showsWelcome && !history.showsInlineHistory &&
                    history.welcome.entries.first { $0.id == fixtureID }?.hasKaraoke == false &&
                    history.shelfBounds["karaoke-badge:\(fixtureID)"] == nil
            }

        case .karaokeHistoryCacheMiss:
            guard let entry = history.welcome.entries.first(where: { $0.id == fixtureID }) else {
                throw VerifyError("The karaoke fixture is not on the Welcome shelf")
            }
            // An already-open menu can dispatch the action after its cached result became stale.
            history.welcome.onOpenInKaraoke(entry.source, nil)
            try await wait("stale karaoke action plays the original and reports a cache miss") {
                self.snapshot.source?.location == self.options.fixture.path &&
                    self.snapshot.status == .playing &&
                    karaoke.displayed.state == .failed && karaoke.displayed.mode == .original &&
                    karaoke.displayed.message == "Cached karaoke is no longer available" &&
                    self.karaokeInstrumental == nil
            }

        case .capture:
            guard let name = step.name else { throw VerifyError("Missing karaoke history checkpoint") }
            try await Task.sleep(nanoseconds: 330_000_000)
            guard let root = window.contentView else { throw VerifyError("Lost the window", blocked: true) }
            root.layoutSubtreeIfNeeded()
            guard let image = windowComposite(root: root, video: video, frame: nil),
                  let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
                throw VerifyError("Could not encode karaoke history evidence", blocked: true)
            }
            let file = options.output.appendingPathComponent(name + ".png")
            try png.write(to: file)
            let entry = history.welcome.entries.first { $0.id == fixtureID }
            observations.append([
                "name": name, "png": file.lastPathComponent, "frame_points": dimensions(window.frame),
                "capture": "app_composite_2x",
                "shelf_badge": history.shelfBounds["karaoke-badge:\(fixtureID)"] != nil,
                "entry_karaoke": entry?.karaoke ?? false,
            ])
            print("OKP_VERIFY captured \(name)")

        default:
            throw VerifyError("Unsupported karaoke history step \(step.action.rawValue)")
        }
    }

    private var karaokeInstrumental: Track? {
        snapshot.tracks.first { $0.kind == .audio && $0.external && $0.title == "Karaoke instrumental" }
    }

    private func karaokeHistoryRow(_ id: String) -> HistoryEntry? {
        guard case .sections(let sections) = app.history.page.content else { return nil }
        return sections.flatMap(\.entries).first { $0.id == id }
    }

    private func recordKaraokeHistoryFailure(_ code: String) {
        if !failures.contains(code) { failures.append(code) }
    }
}
