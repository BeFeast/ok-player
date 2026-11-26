import AppKit

/// Runs the bundled updater and renders the Rust lifecycle's decisions.
final class PlayerUpdates {
    struct Fixture {
        let port: UInt16
        let key: String
        let allowsInstall: Bool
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
    private(set) var view: ZipUpdateView
    var changed: (() -> Void)?
    var available: ((ZipUpdateOffer) -> Void)?
    var willRelaunch: (() -> Void)?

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
                           updaterPresent: FileManager.default.isExecutableFile(atPath: helperURL.path)),
            preferences: .init(
                channel: defaults?.string(forKey: "signedUpdateChannel")
                    .flatMap(ZipUpdateChannel.init(rawValue:)) ?? .beta,
                automatic: defaults?.object(forKey: "signedUpdateAutoCheck") as? Bool,
                skippedBeta: defaults?.string(forKey: "signedUpdateSkipped.beta"),
                skippedStable: defaults?.string(forKey: "signedUpdateSkipped.stable")))
        self.configuration = configuration
        let state = makeState(configuration)
        if let initial = state?.view() {
            bridge = state
            view = initial
        } else {
            NSLog("OK Player: could not initialize ZIP update status.")
            view = .unavailable(configuration)
        }
    }

    deinit { timer?.invalidate() }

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
        automaticallyCheck()
        schedule()
    }

    private func schedule() {
        guard view.canConfigure else { return }
        timer = Timer.scheduledTimer(withTimeInterval: Double.random(in: 28 * 60...30 * 60), repeats: false) {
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
        if view.notify, let offer = view.offer { available?(offer) }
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

    func setAutomatic(_ enabled: Bool) {
        guard dispatch("automatic", ["enabled": enabled]) else { return }
        if fixture == nil { defaults?.set(view.preferences.automatic, forKey: "signedUpdateAutoCheck") }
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
        run("check") { [weak self] result in self?.finishCheck(result) }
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

    func install() {
        guard let offer = view.offer, dispatch("install") else { return }
        run("install", extra: [offer.sha256, String(ProcessInfo.processInfo.processIdentifier)]) { [weak self] result in
            guard let self else { return }
            switch result {
            case .success:
                self.dispatch("ready_to_relaunch")
                self.willRelaunch?()
                NSApp.terminate(nil)
            case .failure(let error):
                self.dispatch("install_failed", ["detail": error.localizedDescription])
            }
        }
    }

    func relaunchFailed(_ error: String) {
        dispatch("relaunch_failed", ["detail": error, "now": Date().timeIntervalSince1970])
    }

    private func run(_ action: String, extra: [String] = [],
                     finish: @escaping (Result<Data, Error>) -> Void) {
        let process = Process()
        let output = Pipe()
        let input = Pipe()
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
        } catch { finish(.failure(error)); return }
        DispatchQueue.global(qos: .utility).async {
            let result = Result<Data, Error> {
                let reader = output.fileHandleForReading
                if action == "install" {
                    var line = Data()
                    while let byte = try reader.read(upToCount: 1), !byte.isEmpty {
                        line.append(byte)
                        if byte == Data([10]) { break }
                    }
                    if line == Data("ready\n".utf8) {
                        try input.fileHandleForWriting.write(contentsOf: Data("relaunch\n".utf8))
                        try input.fileHandleForWriting.close()
                        return line
                    }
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

    static func confirmStartup() {
        let environment = ProcessInfo.processInfo.environment
        guard let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String,
              let source = Bundle.main.object(forInfoDictionaryKey: "OKPSourceSHA") as? String else { return }
        let fixture = restartedFixture
        let path = environment["OKP_UPDATE_RESTART_RECEIPT"]
        let rollback = environment["OKP_UPDATE_RESTART_ERROR"]
        let crash = fixture != nil && path != nil && environment["OKP_VERIFY_UPDATE_FAIL_STARTUP"] == "1"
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
