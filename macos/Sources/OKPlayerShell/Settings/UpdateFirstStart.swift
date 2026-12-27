import Foundation

/// The first start of a build that was installed at a quit. The updater keeps the previous
/// bundle in its folder next to the app, with a note which build has to start once. That
/// build writes `.tried` beside it at the very beginning. When its start is through, it takes
/// the note away, and the clean-up removes the folder. A start that finds `.tried` and the
/// note knows that the attempt before never got that far, and goes back.
struct UpdateFirstStart {
    static let takenBackKey = "signedUpdateTakenBack"
    private struct Note: Decodable {
        let build, source, previousBuild: String
    }

    let app: URL
    let build, source: String
    /// The folder with the previous bundle. Nil when nothing waits for this build.
    private let folder: URL?
    private let note: Note?

    /// Only the installed app looks, or the disposable one of a check. Next to any other copy,
    /// as in Downloads, a look at its neighbours would make macOS ask for permission.
    init(bundle: Bundle = .main, home: URL = FileManager.default.homeDirectoryForCurrentUser,
         isFixture: Bool = PlayerUpdates.isTemporaryFixture, arguments: [String] = CommandLine.arguments) {
        app = bundle.bundleURL.resolvingSymlinksInPath()
        build = bundle.infoDictionary?["CFBundleVersion"] as? String ?? ""
        source = bundle.infoDictionary?["OKPSourceSHA"] as? String ?? ""
        let installed = home.resolvingSymlinksInPath().appendingPathComponent("Applications/OK Player.app")
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        var found: (URL, Note)?
        // A check with a profile of its own is no start of the viewer. It proves nothing about
        // that, and a call that is refused is no attempt.
        let isCheck = arguments.contains { $0.hasPrefix("--verify-") || $0 == "--smoke-test" }
        if !isCheck, app.path == installed.path || isFixture {
            let place = app.deletingLastPathComponent()
            let names = (try? FileManager.default.contentsOfDirectory(atPath: place.path)) ?? []
            for name in names where name.hasPrefix(".okp-update-") {
                let folder = place.appendingPathComponent(name, isDirectory: true)
                if let data = try? Data(contentsOf: folder.appendingPathComponent(".previous")),
                   let note = try? decoder.decode(Note.self, from: data), note.build == build, note.source == source {
                    found = (folder, note)
                    break
                }
            }
        }
        folder = found?.0
        note = found?.1
    }

    /// At the very beginning, before the process becomes an app. Returns only when this build
    /// goes on: at its first attempt, or when it cannot go back. A player that opens with a
    /// fault is better than one that does not open.
    func begin(defaults: UserDefaults? = PlayerUpdates.isTemporaryFixture ? nil : .standard,
               goBack: (URL, [String]) -> Bool = Self.askUpdater,
               become: (URL, [String: String]) -> Void = Self.become) {
        guard let folder, let note else { return }
        // Fails when the file is there, and for no other reason that would mean an attempt.
        let tried = open(folder.appendingPathComponent(".tried").path, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0o600)
        guard tried < 0 else {
            fsync(tried)
            close(tried)
            return
        }
        guard errno == EEXIST else { return }
        // First, so that not even an interrupted way back lets the next quit install it again.
        defaults?.set(build, forKey: Self.takenBackKey)
        defaults?.synchronize()
        let updater = app.appendingPathComponent("Contents/MacOS/okp-updater")
        guard goBack(updater, ["beta", build, source, app.path, String(getpid())]) else {
            NSLog("OK Player: could not go back to the previous build. This one starts again.")
            return
        }
        become(app.appendingPathComponent("Contents/MacOS/ok-player"), [
            "OKP_UPDATE_RESTART_ERROR": "Build \(build) did not start. OK Player is back at build \(note.previousBuild).",
        ])
        // Only a program that could not be replaced gets here. It runs from the folder now.
        NSLog("OK Player: could not become the previous build. This one starts again.")
    }

    /// The start is through. The next clean-up removes the folder.
    func succeeded() {
        guard let folder else { return }
        unlink(folder.appendingPathComponent(".previous").path)
    }

    private static func askUpdater(_ updater: URL, _ arguments: [String]) -> Bool {
        let process = Process()
        process.executableURL = updater
        process.arguments = ["back"] + arguments
        let environment = ProcessInfo.processInfo.environment
        if PlayerUpdates.isTemporaryFixture, let port = environment["OKP_VERIFY_UPDATE_PORT"],
           let key = environment["OKP_VERIFY_UPDATE_KEY"] {
            process.arguments = ["fixture-back"] + arguments.dropLast() + [port, key] + arguments.suffix(1)
        }
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        do { try process.run() } catch { return false }
        process.waitUntilExit()
        return process.terminationReason == .exit && process.terminationStatus == 0
    }

    /// The same process goes on as another program. A file that the viewer opened reaches that
    /// one: Launch Services delivers it only when the process has become an app.
    private static func become(_ program: URL, _ environment: [String: String]) {
        unsetenv("OKP_UPDATE_RESTART_RECEIPT")
        for (name, value) in environment { setenv(name, value, 1) }
        var arguments = CommandLine.arguments.map { strdup($0) }
        arguments.append(nil)
        execv(program.path, arguments)
        for name in environment.keys { unsetenv(name) }
    }
}
