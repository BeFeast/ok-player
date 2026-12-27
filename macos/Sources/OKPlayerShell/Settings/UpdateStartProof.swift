import Foundation

/// `ok-player --verify-update-starts=FOLDER`, run by the updater after a quit, before it
/// puts this build in place of the previous one. It loads what the app loads, starts the
/// engine with an empty profile in FOLDER, writes which build it is and ends. All that
/// happens before the process becomes an app, so there is no window, no Dock icon and no
/// sound, and nothing of the viewer is read or written.
enum UpdateStartProof {
    static let argument = "--verify-update-starts="

    static func runIfRequested(_ arguments: [String], info: [String: Any]? = Bundle.main.infoDictionary) -> Int32? {
        guard let folder = arguments.dropFirst().first(where: { $0.hasPrefix(argument) })?.dropFirst(argument.count)
        else { return nil }
        guard arguments.count == 2, folder.hasPrefix("/"), let build = info?["CFBundleVersion"] as? String,
              let source = info?["OKPSourceSHA"] as? String else { return 64 }
        do {
            try prove(build: build, source: source, in: URL(fileURLWithPath: String(folder), isDirectory: true))
            return 0
        } catch {
            fputs("\(error)\n", stderr)
            return 1
        }
    }

    static func prove(build: String, source: String, in folder: URL) throws {
        let profile = folder.appendingPathComponent("profile", isDirectory: true)
        try FileManager.default.createDirectory(at: profile, withIntermediateDirectories: true)
        // With a queue waiting for Play the engine contacts nobody ahead of time. Nothing asks for
        // this one to be restored.
        try Data().write(to: profile.appendingPathComponent("queue-resume.json"))
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos), dataDir: profile.path, configDir: profile.path,
            cacheDir: profile.path,
            // Without them the engine would ask the audio system for its devices.
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
        defer { client.close() }
        guard case .snapshot? = client.query(.snapshot) else {
            throw SessionClientError(description: "The engine did not answer.")
        }
        try Data("\(build)\n\(source)\n".utf8).write(to: folder.appendingPathComponent("started"),
                                                       options: .withoutOverwriting)
    }
}
