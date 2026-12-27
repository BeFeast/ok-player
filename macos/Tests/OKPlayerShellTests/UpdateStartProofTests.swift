import XCTest
@testable import OKPlayerShell

/// The run that proves a new build after a quit, before it is put in place.
final class UpdateStartProofTests: XCTestCase {
    private let argument = UpdateStartProof.argument

    private func folder() throws -> URL {
        // The sandbox knows real paths only, and `resolvingSymlinksInPath` drops /private.
        let temporary = try XCTUnwrap(realpath(NSTemporaryDirectory(), nil))
        defer { free(temporary) }
        let folder = URL(fileURLWithPath: String(cString: temporary)).appendingPathComponent("okp-proof-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: folder) }
        return folder
    }

    func testOnlyTheUpdatersRequestIsAnswered() throws {
        let info = ["CFBundleVersion": "42.8", "OKPSourceSHA": "abc"]
        XCTAssertNil(UpdateStartProof.runIfRequested(["ok-player"], info: info))
        XCTAssertNil(UpdateStartProof.runIfRequested(["ok-player", "/film.mkv"], info: info))
        XCTAssertEqual(UpdateStartProof.runIfRequested(["ok-player", argument], info: info), 64)
        XCTAssertEqual(UpdateStartProof.runIfRequested(["ok-player", argument + "relative"], info: info), 64)
        let folder = try folder()
        XCTAssertEqual(UpdateStartProof.runIfRequested(["ok-player", argument + folder.path, "/film.mkv"], info: info), 64)
        XCTAssertEqual(UpdateStartProof.runIfRequested(["ok-player", argument + folder.path], info: [:]), 64)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: folder.path), [])
        XCTAssertEqual(UpdateStartProof.runIfRequested(["ok-player", argument + folder.path], info: info), 0)
        XCTAssertEqual(try String(contentsOf: folder.appendingPathComponent("started"), encoding: .utf8), "42.8\nabc\n")
        // A receipt that is there already was not written by this build.
        XCTAssertEqual(UpdateStartProof.runIfRequested(["ok-player", argument + folder.path], info: info), 1)
    }

    /// The program itself, with the identity of the installed player. macOS ends it at the first
    /// attempt to reach what is not its own: the network, the window server, the Dock, Now Playing,
    /// the Keychain, the settings and files of the viewer, or any write outside its folder.
    func testTheProofReachesNothingOfTheViewer() throws {
        let program = Bundle(for: Self.self).bundleURL.deletingLastPathComponent().appendingPathComponent("ok-player")
        try XCTSkipUnless(FileManager.default.isExecutableFile(atPath: program.path), "ok-player was not built")
        let root = try folder()
        let contents = root.appendingPathComponent("OK Player.app/Contents")
        let executable = contents.appendingPathComponent("MacOS/ok-player")
        try FileManager.default.createDirectory(at: executable.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.copyItem(at: program, to: executable)
        try PropertyListSerialization.data(fromPropertyList: [
            "CFBundleIdentifier": "uk.oklabs.ok-player", "CFBundleExecutable": "ok-player", "CFBundlePackageType": "APPL",
            "CFBundleVersion": "42.8", "OKPSourceSHA": "abc",
        ], format: .xml, options: 0).write(to: contents.appendingPathComponent("Info.plist"))
        // A viewer with a profile, whose files must be the same afterwards.
        let home = root.appendingPathComponent("home")
        let mine = ["Library/Application Support/uk.oklabs.ok-player/history.json",
                    "Library/Application Support/uk.oklabs.ok-player/settings.json",
                    "Library/Application Support/uk.oklabs.ok-player/remote/identity.json",
                    "Library/Caches/uk.oklabs.ok-player/poster", "Library/Preferences/uk.oklabs.ok-player.plist"]
        for name in mine {
            let file = home.appendingPathComponent(name)
            try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data(name.utf8).write(to: file)
        }
        func files() throws -> [String: Data] {
            let all = FileManager.default.enumerator(at: home, includingPropertiesForKeys: nil)?.allObjects as? [URL] ?? []
            return try all.filter { !$0.hasDirectoryPath }.reduce(into: [:]) { $0[$1.path] = try Data(contentsOf: $1) }
        }
        let before = try files()
        XCTAssertEqual(before.count, mine.count)
        let output = root.appendingPathComponent("proof")
        try FileManager.default.createDirectory(at: output, withIntermediateDirectories: true)
        let end = "(with send-signal SIGKILL)"
        let real = FileManager.default.homeDirectoryForCurrentUser.path
        let homes = [home.path, real].flatMap { home in
            ["Application Support/uk.oklabs.ok-player", "Caches/uk.oklabs.ok-player", "Keychains",
             "Preferences/uk.oklabs.ok-player.plist"].map { "(subpath \"\(home)/Library/\($0)\")" }
        }
        let services = ["com.apple.windowserver", "com.apple.dock", "com.apple.mediaremoted", "com.apple.SecurityServer",
                        "com.apple.securityd", "com.apple.cfprefsd", "com.apple.coreservices.launchservicesd",
                        "com.apple.usernotifications"].map { "(global-name-prefix \"\($0)\")" }
        let rules = """
            (version 1)
            (allow default)
            (deny network* \(end))
            (deny process-fork \(end))
            (deny mach-lookup \(services.joined(separator: " ")) \(end))
            (deny file-read* \(homes.joined(separator: " ")) \(end))
            (deny file-write* \(end))
            (allow file-write* (subpath "\(output.path)") (literal "/dev/null") (literal "/dev/dtracehelper"))
            """
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/sandbox-exec")
        process.arguments = ["-p", rules, executable.path, argument + output.path]
        process.environment = ["HOME": home.path, "CFFIXED_USER_HOME": home.path, "TMPDIR": output.path]
        let errors = Pipe.forProcess()
        process.standardError = errors
        try process.run()
        let said = String(decoding: errors.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        process.waitUntilExit()
        XCTAssertEqual(process.terminationReason, .exit, "it reached for something: signal \(process.terminationStatus) \(said)")
        XCTAssertEqual(process.terminationStatus, 0, said)
        XCTAssertEqual(try String(contentsOf: output.appendingPathComponent("started"), encoding: .utf8), "42.8\nabc\n")
        XCTAssertEqual(try files(), before)
    }
}
