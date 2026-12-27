import AppKit

/// Runs the bundled updater and renders the Rust lifecycle's decisions.
///
/// A download runs the updater's install operation up to its `ready` line: the
/// verified bundle is staged next to the app and the updater waits on stdin.
/// Restart Now sends `confirm`: the updater re-checks the signed channel and
/// answers `confirmed` (the app sends `commit` and quits; the updater installs
/// only after that `commit`, or after `quit`), `superseded` or
/// `withdrawn` (it drops the stage), or `retry <reason>` (it keeps the stage).
/// An ordinary quit sends `quit`: the updater waits for the end of the app, makes
/// the same check, has the new build prove that it starts, and installs it without
/// opening anything, unless the installed app is in quarantine. Anything else (a crash, a log out, a superseded offer) closes
/// stdin, and the updater exits without touching the app.
final class PlayerUpdates {
    struct Fixture {
        let port: UInt16
        let key: String
        let allowsInstall: Bool
    }

    /// A running updater and the pipe that tells it to relaunch.
    private final class Helper {
        let process: Process
        let input: FileHandle
        let output: FileHandle
        /// Set on the main queue once the process has ended.
        var exited = false

        init(process: Process, input: FileHandle, output: FileHandle) {
            self.process = process
            self.input = input
            self.output = output
        }

        func discard() { try? input.close() }
    }

    private let source: String
    private let bundle: URL
    private let helper: URL
    private let defaults: UserDefaults?
    private var configuration: ZipUpdateConfiguration
    private var bridge: ZipUpdateState?
    private var fixture: Fixture?
    private var timer: Timer?
    private var started = false
    private var downloading: Helper?
    private var staged: Helper?
    private var confirming: Helper?
    /// The app is on its way out. What becomes of the update is said by `appEnds` alone.
    private var quits = false
    private(set) var view: ZipUpdateView
    var changed: (() -> Void)?
    /// A one-shot message from okp-core for outside Settings, e.g. an update is ready.
    var notice: ((String) -> Void)?
    var willRelaunch: (() -> Void)?
    /// How long Restart Now waits for the updater's verdict. Generous: the updater
    /// fetches and verifies the signed channel again.
    var confirmationTimeout: TimeInterval = 120
    /// After a timeout the updater gets this long to remove its stage on EOF
    /// before it is terminated.
    var cleanupGrace: TimeInterval = 5
    private var confirmationAttempt = 0
    /// Runs the confirmation timeout; tests replace it to fire timers by hand.
    var confirmationTimer: (TimeInterval, @escaping () -> Void) -> Void = { delay, fire in
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: fire)
    }

    init(bundle: Bundle = .main, defaults: UserDefaults? = .standard,
         makeState: (ZipUpdateConfiguration) -> ZipUpdateState? = ZipUpdatesBridge.init(configuration:)) {
        let info = bundle.infoDictionary ?? [:]
        self.defaults = defaults
        let bundleURL = bundle.bundleURL.resolvingSymlinksInPath()
        self.bundle = bundleURL
        let helperURL = bundleURL.appendingPathComponent("Contents/MacOS/okp-updater")
        helper = helperURL
        source = info["OKPSourceSHA"] as? String ?? ""
        let home = FileManager.default.homeDirectoryForCurrentUser.resolvingSymlinksInPath()
        let parent = bundleURL.deletingLastPathComponent()
        let readOnly = (try? parent.resourceValues(forKeys: [.volumeIsReadOnlyKey]).volumeIsReadOnly) == true
            || !FileManager.default.isWritableFile(atPath: parent.path)
            || !FileManager.default.isWritableFile(atPath: bundleURL.path)
        let configuration = ZipUpdateConfiguration(
            version: info["CFBundleShortVersionString"] as? String ?? "Unavailable",
            build: info["CFBundleVersion"] as? String ?? "Unavailable",
            install: .init(bundle: bundleURL.path, home: home.path,
                           packaged: info["OKPPackageKind"] as? String == "ZIP preview",
                           persistentIdentity: info["OKPUpdateSigningMode"] as? String == "self-signed",
                           readOnly: readOnly,
                           updaterPresent: FileManager.default.isExecutableFile(atPath: helperURL.path),
                           quarantined: getxattr(bundleURL.path, "com.apple.quarantine", nil, 0, 0, XATTR_NOFOLLOW) >= 0
                               // What cannot be read counts as yes, as the updater has it.
                               || errno != ENOATTR,
                           takenBack: defaults?.string(forKey: UpdateFirstStart.takenBackKey)),
            preferences: .init(
                channel: defaults?.string(forKey: "signedUpdateChannel")
                    .flatMap(ZipUpdateChannel.init(rawValue:)) ?? .beta,
                mode: defaults?.string(forKey: "signedUpdateMode").flatMap(ZipUpdateMode.init(rawValue:)),
                automatic: defaults?.object(forKey: "signedUpdateAutoCheck") as? Bool,
                skippedBeta: defaults?.string(forKey: "signedUpdateSkipped.beta"),
                skippedStable: defaults?.string(forKey: "signedUpdateSkipped.stable")))
        self.configuration = configuration
        let state = makeState(configuration)
        if let initial = state?.view() {
            bridge = state
            view = initial
            // Keep the mode okp-core resolved from the legacy switch, so removing
            // that key later does not change it.
            if defaults?.string(forKey: "signedUpdateMode") == nil, let mode = initial.preferences.mode {
                defaults?.set(mode.rawValue, forKey: "signedUpdateMode")
            }
        } else {
            NSLog("OK Player: could not initialize ZIP update status.")
            view = .unavailable(configuration)
        }
    }

    deinit {
        timer?.invalidate()
        downloading?.discard()
        staged?.discard()
    }

    func configureFixture(_ fixture: Fixture) {
        guard !started, view.phase == .idle || view.phase == .unavailable else { return }
        self.fixture = fixture
        configuration.install.fixturePort = fixture.port
        configuration.install.fixtureInstall = fixture.allowsInstall
        configuration.preferences = ZipUpdatePreferences()
        bridge = ZipUpdatesBridge(configuration: configuration)
        refreshView()
    }

    func start() {
        guard view.canConfigure, !started else { return }
        started = true
        // An updater that was ended in the middle may have left its folder next to the app.
        run("clean") { _ in }
        automaticallyCheck()
        schedule()
    }

    /// okp-core gives the timer's bounds, or none when the mode makes no automatic checks.
    private func schedule() {
        timer?.invalidate()
        timer = nil
        guard started, let bounds = view.checkInterval, bounds.count == 2, bounds[0] <= bounds[1] else { return }
        timer = Timer.scheduledTimer(withTimeInterval: Double.random(in: bounds[0]...bounds[1]), repeats: false) {
            [weak self] _ in
            self?.automaticallyCheck()
            self?.schedule()
        }
    }

    func automaticallyCheck() {
        if started { check(automatic: true) }
    }

    @discardableResult
    private func dispatch(_ action: String, _ fields: [String: Any] = [:]) -> Bool {
        guard bridge?.apply(action, fields) == true, refreshView() else { return false }
        if view.discardStage {
            staged?.discard()
            staged = nil
        }
        if view.startDownload { download(view.offer) }
        let recheck = view.recheck
        if let text = view.notice { notice?(text) }
        if recheck { check() }
        return true
    }

    @discardableResult
    private func refreshView() -> Bool {
        if let next = bridge?.view() ?? bridge?.view() {
            configuration.preferences = next.preferences
            view = next
            changed?()
            return true
        }
        NSLog("OK Player: could not read ZIP update status. Update checks are disabled for this session.")
        bridge = nil
        timer?.invalidate()
        view = .unavailable(configuration)
        changed?()
        return false
    }

    func setMode(_ mode: ZipUpdateMode) {
        guard dispatch("mode", ["mode": mode.rawValue]) else { return }
        if fixture == nil { defaults?.set(view.preferences.mode?.rawValue, forKey: "signedUpdateMode") }
        schedule()
        automaticallyCheck()
    }

    func choose(_ selected: ZipUpdateChannel) {
        guard dispatch("choose", ["channel": selected.rawValue]) else { return }
        if fixture == nil { defaults?.set(view.preferences.channel.rawValue, forKey: "signedUpdateChannel") }
        check()
    }

    func skip() {
        guard dispatch("skip"), fixture == nil else { return }
        defaults?.set(view.preferences.skippedBeta, forKey: "signedUpdateSkipped.beta")
        defaults?.set(view.preferences.skippedStable, forKey: "signedUpdateSkipped.stable")
    }

    func check(automatic: Bool = false) {
        guard dispatch("check", ["now": Date().timeIntervalSince1970, "automatic": automatic]) else { return }
        if case .failure(let error) = run("check", finish: { [weak self] result in self?.finishCheck(result) }) {
            finishCheck(.failure(error))
        }
    }

    func finishCheck(_ result: Result<Data, Error>) {
        let now = Date().timeIntervalSince1970
        do {
            let offer = try JSONSerialization.jsonObject(with: result.get(), options: .fragmentsAllowed)
            if !dispatch("checked", ["now": now, "offer": offer]) && view.phase == .checking {
                dispatch("check_failed", ["now": now, "detail": "The updater returned an invalid offer."])
            }
        } catch {
            dispatch("check_failed", ["now": now, "detail": error.localizedDescription])
        }
    }

    /// The user's Download Update; in Background mode okp-core starts the download itself.
    func download() { dispatch("download") }

    private func download(_ offer: ZipUpdateOffer?) {
        guard let offer else { return }
        var launched: Helper?
        let launch = run("install", extra: [offer.sha256, String(ProcessInfo.processInfo.processIdentifier)]) {
            [weak self] result in
            // `run` reports only on the main queue, after it returned the helper.
            guard let self, let current = launched, self.downloading === current else { return }
            self.downloading = nil
            switch result {
            case .success:
                current.process.terminationHandler = { [weak self, weak current] _ in
                    DispatchQueue.main.async { self?.stagedUpdaterExited(current) }
                }
                self.staged = current
                if !self.dispatch("staged") { self.discardStaged() }
                // It may have ended before the handler was installed.
                if !current.process.isRunning { self.stagedUpdaterExited(current) }
            case .failure(let error):
                self.dispatch("install_failed", ["detail": error.localizedDescription])
            }
        }
        switch launch {
        case .success(let helper):
            launched = helper
            downloading = helper
        case .failure(let error):
            dispatch("install_failed", ["detail": error.localizedDescription])
        }
    }

    private func discardStaged() {
        staged?.discard()
        staged = nil
    }

    /// The updater holding the stage exited on its own. While a confirmation is
    /// pending, its reply (or the end of it) decides instead.
    private func stagedUpdaterExited(_ helper: Helper?) {
        helper?.exited = true
        guard let helper, staged === helper, confirming !== helper else { return }
        staged = nil
        dispatch("stage_lost", ["detail": "The updater stopped before the restart."])
    }

    /// Nothing stops the quit any more, but the last seconds of a film may still be reported.
    func quitIsAccepted() { quits = true }

    /// The app ends now, for certain. An ordinary quit installs what is staged, also
    /// while Restart Now waits for its verdict. Nobody waits here: the updater does its
    /// work after the end of the app. When the Mac ends the app, nothing is installed.
    func appEnds(ordinary: Bool) {
        guard let helper = staged else { return }
        staged = nil
        confirming = nil
        if ordinary, view.installsAtQuit { try? helper.input.write(contentsOf: Data("quit\n".utf8)) }
        helper.discard()
    }

    /// Restart Now: replaces the installed app at once and opens the new one, but only
    /// after the updater confirms the channel still offers the staged build.
    func restart() {
        guard view.canRestart, let helper = staged, dispatch("restart") else { return }
        do {
            try helper.input.write(contentsOf: Data("confirm\n".utf8))
        } catch {
            staged = nil
            dispatch("stage_lost", ["detail": error.localizedDescription])
            return
        }
        confirming = helper
        // Each attempt owns its timer: after a `retry`, the next Restart Now uses
        // the same updater, and the earlier timer must not end it.
        confirmationAttempt += 1
        let attempt = confirmationAttempt
        DispatchQueue.global(qos: .userInitiated).async {
            let reply = Self.readLine(helper.output)
            DispatchQueue.main.async { [weak self] in self?.finishConfirmation(reply, helper) }
        }
        confirmationTimer(confirmationTimeout) { [weak self] in
            self?.confirmationTimedOut(helper, attempt: attempt)
        }
    }

    /// No verdict in time: close the updater's input without `commit`. It then
    /// removes its stage and exits, installing nothing; it is terminated only if
    /// it is still running after a grace period. okp-core drops the stage.
    private func confirmationTimedOut(_ helper: Helper, attempt: Int) {
        guard confirming === helper, confirmationAttempt == attempt else { return }
        confirming = nil
        staged = nil
        helper.discard()
        DispatchQueue.main.asyncAfter(deadline: .now() + cleanupGrace) {
            if helper.process.isRunning { helper.process.terminate() }
        }
        dispatch("stage_lost", ["detail": "The updater did not answer in time."])
    }

    private func finishConfirmation(_ reply: String?, _ helper: Helper) {
        guard confirming === helper else { return }
        // With `commit` the closed player would open again.
        if quits, reply == "confirmed" { return }
        confirming = nil
        switch reply {
        case "confirmed"?:
            staged = nil
            do {
                try helper.input.write(contentsOf: Data("commit\n".utf8))
                try helper.input.close()
            } catch {
                dispatch("stage_lost", ["detail": error.localizedDescription])
                return
            }
            dispatch("confirmed")
            willRelaunch?()
            NSApp.terminate(nil)
        case "superseded"?, "withdrawn"?:
            staged = nil
            dispatch("restart_refused", ["withdrawn": reply == "withdrawn"])
        case let line? where line.hasPrefix("retry "):
            // The stage survives a failed re-check only while its updater still runs.
            // If the process already ended (whichever callback came first), the
            // stage is gone and Restart Now must not come back.
            if helper.exited || !helper.process.isRunning {
                staged = nil
                dispatch("stage_lost", ["detail": "The updater stopped before the restart."])
            } else {
                dispatch("confirm_failed", ["detail": String(line.dropFirst("retry ".count))])
            }
        default:
            staged = nil
            dispatch("stage_lost", ["detail": "The updater stopped before the restart."])
        }
    }

    /// One line from the updater, without its newline; nil at the end of output.
    private static func readLine(_ handle: FileHandle) -> String? {
        var line = Data()
        while let byte = try? handle.read(upToCount: 1), !byte.isEmpty {
            if byte == Data([10]) { return String(decoding: line, as: UTF8.self) }
            line.append(byte)
        }
        return nil
    }

    func relaunchFailed(_ error: String) {
        dispatch("relaunch_failed", ["detail": error, "now": Date().timeIntervalSince1970])
    }

    /// Start the updater. A launch failure is returned; `finish` is called only
    /// for a started updater, always later on the main queue.
    @discardableResult
    private func run(_ action: String, extra: [String] = [],
                     finish: @escaping (Result<Data, Error>) -> Void) -> Result<Helper, Error> {
        let process = Process()
        let output = Pipe.forProcess()
        let input = Pipe.forProcess()
        process.executableURL = helper
        var args = [action, view.preferences.channel.rawValue, view.build, source, bundle.path]
        if let fixture {
            args[0] = "fixture-" + action
            args += [String(fixture.port), fixture.key]
        }
        process.arguments = args + extra
        process.standardOutput = output
        process.standardError = output
        process.standardInput = input
        do {
            try process.run()
        } catch { return .failure(error) }
        DispatchQueue.global(qos: .utility).async {
            let result = Result<Data, Error> {
                let reader = output.fileHandleForReading
                if action == "install" {
                    var line = Data()
                    while let byte = try reader.read(upToCount: 1), !byte.isEmpty {
                        line.append(byte)
                        if byte == Data([10]) { break }
                    }
                    // The updater now holds the verified bundle and waits for `relaunch`.
                    if line == Data("ready\n".utf8) { return line }
                    line.append(try reader.readToEnd() ?? Data())
                    throw UpdateError(line)
                }
                let bytes = try reader.readToEnd() ?? Data()
                process.waitUntilExit()
                guard process.terminationStatus == 0 else { throw UpdateError(bytes) }
                return bytes
            }
            DispatchQueue.main.async {
                finish(result)
            }
        }
        return .success(Helper(process: process, input: input.fileHandleForWriting,
                               output: output.fileHandleForReading))
    }

    private struct UpdateError: LocalizedError {
        let errorDescription: String?
        init(_ bytes: Data) {
            let message = String(decoding: bytes, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            errorDescription = message.isEmpty ? "The updater stopped unexpectedly." : message
        }
    }

    static var restartedFixture: URL? {
        let environment = ProcessInfo.processInfo.environment
        guard environment["OKP_UPDATE_RESTART_RECEIPT"] != nil || environment["OKP_UPDATE_RESTART_ERROR"] != nil,
              let profile = environment["OKP_VERIFY_UPDATE_RESTART_PROFILE"] else { return nil }
        let temporary = URL(fileURLWithPath: NSTemporaryDirectory()).resolvingSymlinksInPath().path
        guard Bundle.main.bundleURL.resolvingSymlinksInPath().path.hasPrefix(temporary + "/") else { return nil }
        return URL(fileURLWithPath: profile, isDirectory: true)
    }

    /// Whether this is the disposable app of a check, in a temporary folder.
    static var isTemporaryFixture: Bool {
        guard ProcessInfo.processInfo.environment["OKP_VERIFY_UPDATE_RESTART_PROFILE"] != nil else { return false }
        let temporary = URL(fileURLWithPath: NSTemporaryDirectory()).resolvingSymlinksInPath().path
        return Bundle.main.bundleURL.resolvingSymlinksInPath().path.hasPrefix(temporary + "/")
    }

    static func confirmStartup(of firstStart: UpdateFirstStart = UpdateFirstStart()) {
        let environment = ProcessInfo.processInfo.environment
        let fixture = restartedFixture
        let path = environment["OKP_UPDATE_RESTART_RECEIPT"]
        let rollback = environment["OKP_UPDATE_RESTART_ERROR"]
        let crash = fixture != nil && path != nil && environment["OKP_VERIFY_UPDATE_FAIL_STARTUP"] == "1"
        // Without this every healthy build would be taken back at its second start.
        if !crash { firstStart.succeeded() }
        guard let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String,
              let source = Bundle.main.object(forInfoDictionaryKey: "OKPSourceSHA") as? String else { return }
        if let path, !crash {
            try? Data("\(build)\n\(source)\n".utf8).write(
                to: URL(fileURLWithPath: path), options: [.withoutOverwriting]
            )
        }
        if let fixture {
            var result: [String: Any] = ["pid": getpid(), "build": build, "source_sha": source]
            result["error"] = rollback
            let filename = crash ? "startup-refusal.json" : (rollback == nil ? "restarted.json" : "rollback.json")
            if let bytes = try? JSONSerialization.data(withJSONObject: result) {
                try? bytes.write(to: fixture.appendingPathComponent(filename), options: .atomic)
            }
            if crash { exit(42) }
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { NSApp.terminate(nil) }
        }
    }
}
