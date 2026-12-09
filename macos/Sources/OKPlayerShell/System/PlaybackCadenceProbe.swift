import AppKit

/// A presentation-cadence log for the hosted `playback-cadence` scenario and for
/// acceptance runs on a real Mac (#1000).
///
/// With `OKP_CADENCE_LOG=<file>` in the environment, the player appends one JSON
/// line per second: the uptime, the frames the video layer presented and the swaps
/// libmpv was told about, libmpv's VO and decoder drop counters as Media
/// information › Statistics shows them, and the playback position. Two lines are
/// enough to derive the presented frame rate and the drop growth over a window.
///
/// `OKP_CADENCE_STATISTICS=1` keeps Media information open on Statistics while
/// the player samples, as the acceptance run does; `OKP_CADENCE_MAIN_STALL_MS=<n>`
/// also blocks the main thread for n ms every half second, a stand-in for a busy
/// main thread. Without `OKP_CADENCE_LOG` none of this runs.
@MainActor
final class PlaybackCadenceProbe {
    static let logVariable = "OKP_CADENCE_LOG"
    static let statisticsVariable = "OKP_CADENCE_STATISTICS"
    static let mainStallVariable = "OKP_CADENCE_MAIN_STALL_MS"

    private unowned let app: PlayerApp
    private let output: FileHandle
    private let showStatistics: Bool
    private let mainStall: TimeInterval
    private var timers: [Timer] = []
    private var statisticsShown = false

    static func startIfRequested(app: PlayerApp,
                                 environment: [String: String] = ProcessInfo.processInfo.environment)
        -> PlaybackCadenceProbe? {
        guard let path = environment[logVariable], !path.isEmpty else { return nil }
        let url = URL(fileURLWithPath: path)
        guard FileManager.default.createFile(atPath: url.path, contents: nil),
              let output = try? FileHandle(forWritingTo: url) else {
            fputs("OK Player: cannot write the cadence log at \(path)\n", stderr)
            return nil
        }
        let stall = Double(environment[mainStallVariable] ?? "") ?? 0
        let probe = PlaybackCadenceProbe(app: app, output: output,
                                         showStatistics: environment[statisticsVariable] == "1",
                                         mainStall: max(0, min(stall, 400)) / 1000)
        probe.start()
        return probe
    }

    private init(app: PlayerApp, output: FileHandle, showStatistics: Bool, mainStall: TimeInterval) {
        self.app = app
        self.output = output
        self.showStatistics = showStatistics
        self.mainStall = mainStall
    }

    private func start() {
        let sampler = Timer(timeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.sample() }
        }
        RunLoop.main.add(sampler, forMode: .common)
        timers.append(sampler)
        if mainStall > 0 {
            let stall = mainStall
            let staller = Timer(timeInterval: 0.5, repeats: true) { _ in Thread.sleep(forTimeInterval: stall) }
            RunLoop.main.add(staller, forMode: .common)
            timers.append(staller)
        }
    }

    func stop() {
        timers.forEach { $0.invalidate() }
        timers = []
        try? output.close()
    }

    private func sample() {
        guard let client = app.client else { return }
        // Counters and clock first, so the frame count and the time belong together.
        let uptime = ProcessInfo.processInfo.systemUptime
        let counts = app.video?.videoLayer.counts ?? (renders: 0, swaps: 0)
        let snapshot = client.store.snapshot
        if showStatistics && !statisticsShown && snapshot.status == .playing { openStatistics() }
        var line: [String: Any] = [
            "uptime": uptime, "status": snapshot.status.rawValue,
            "presented_frames": counts.renders, "swaps": counts.swaps,
            "statistics_open": app.mediaInformationPanel?.isVisible == true,
            "main_stall_ms": Int((mainStall * 1000).rounded()),
        ]
        if let position = snapshot.timePos { line["time_pos"] = position }
        if let speed = snapshot.speed { line["speed"] = speed }
        let identity = MediaInfoSheet.clipboardIdentity()
        if case .mediaInformation(_, _, let information)? =
            client.query(.mediaInformation(appBuild: identity.appBuild, platform: identity.platform)),
           let rows = information?.stats.flatMap(\.rows) {
            func row(_ label: String) -> String? { rows.first { $0.label == label }?.value }
            if let value = row("Dropped Frames").flatMap(Int.init) { line["vo_drops"] = value }
            if let value = row("Decoder Dropped Frames").flatMap(Int.init) { line["decoder_drops"] = value }
            if let value = row("Hardware Decode") { line["hwdec"] = value }
            if let value = row("Video Output") { line["video_output"] = value }
            if let value = row("Display FPS") { line["display_fps"] = value }
        }
        if let screen = app.window?.screen { line["screen_max_fps"] = screen.maximumFramesPerSecond }
        guard var bytes = try? JSONSerialization.data(withJSONObject: line, options: [.sortedKeys]) else { return }
        bytes.append(0x0A)
        try? output.write(contentsOf: bytes)
    }

    private func openStatistics() {
        statisticsShown = true
        app.showMediaInformation()
        guard let panel = app.mediaInformationPanel, let action = panel.tabs.action else { return }
        panel.tabs.selectedSegment = MediaInformationTab.stats.rawValue
        NSApp.sendAction(action, to: panel.tabs.target, from: panel.tabs)
    }
}
