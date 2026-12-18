import Foundation
import XCTest
@testable import OKPlayerShell

final class UnifiedZIPVerificationTests: XCTestCase {
    func testOnlyPrivateRelocatedZIPInputsCanReachSignatureValidation() throws {
        let files = FileManager.default
        let temporary = try XCTUnwrap(VerificationOptions.userTemporaryDirectory)
        let work = temporary.appendingPathComponent("okp-verify-" + UUID().uuidString)
        let app = work.appendingPathComponent("relocated/OK Player.app")
        let executable = app.appendingPathComponent("Contents/MacOS/ok-player")
        let run = work.appendingPathComponent("dark")
        let profile = run.appendingPathComponent("profile")
        let home = run.appendingPathComponent("home")
        let output = run.appendingPathComponent("evidence")
        let media = run.appendingPathComponent("media")
        let movie = media.appendingPathComponent("Midnight.mp4")
        let scenario = run.appendingPathComponent("jellyfin-history.json")
        let source = String(repeating: "a", count: 40)
        let permissions: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        try files.createDirectory(at: work, withIntermediateDirectories: false, attributes: permissions)
        defer { try? files.removeItem(at: work) }
        for directory in [run, profile, home, output, media, executable.deletingLastPathComponent()] {
            try files.createDirectory(at: directory, withIntermediateDirectories: true, attributes: permissions)
        }
        try Data("movie".utf8).write(to: movie)
        try Data("test".utf8).write(to: executable)
        try Data(#"{"schema_version":1,"id":"jellyfin-history","steps":[{"action":"open"}]}"#.utf8)
            .write(to: scenario)
        let args = [executable.path, "--verify-scenario=" + scenario.path, "--verify-profile=" + profile.path,
                    "--verify-appearance=dark", "--verify-output=" + output.path, "--verify-fixture=" + movie.path]
        let options = try XCTUnwrap(VerificationOptions(arguments: args))
        var environment = ["HOME": home.path, "CFFIXED_USER_HOME": home.path,
                           "TMPDIR": temporary.path, "OKP_VERIFY_JELLYFIN_PORT": "40123"]
        var info = ["CFBundleIdentifier": "uk.oklabs.ok-player", "CFBundleExecutable": "ok-player",
                    "OKPSourceSHA": source, "OKPPackageKind": "ZIP preview", "OKPUpdateSigningMode": "ad-hoc"]
        func allowed(_ bundle: URL) -> Bool {
            options.validUnifiedLayout(source: source, info: info, bundle: bundle, executable: executable,
                                       temporary: temporary, environment: environment)
        }
        XCTAssertTrue(allowed(app))
        info["OKPUpdateSigningMode"] = "self-signed"
        XCTAssertTrue(allowed(app))
        // A layout check alone cannot authorize the test process as a signed app.
        XCTAssertFalse(options.hostedUnified)
        XCTAssertNil(VerificationOptions(arguments: args + ["--verify-zip-source=" + source]))
        XCTAssertFalse(allowed(work.appendingPathComponent("OK Player.app")))
        for key in info.keys.sorted() {
            let saved = info[key]
            info[key] = "wrong"
            XCTAssertFalse(allowed(app), key)
            info[key] = saved
        }
        for key in environment.keys.sorted() {
            let saved = environment.removeValue(forKey: key)
            XCTAssertFalse(allowed(app), key)
            environment[key] = saved
        }
        environment["OKP_VERIFY_JELLYFIN_PORT"] = "0"
        XCTAssertFalse(allowed(app))
        environment["OKP_VERIFY_JELLYFIN_PORT"] = "40123"
        try files.setAttributes([.posixPermissions: 0o755], ofItemAtPath: profile.path)
        XCTAssertFalse(allowed(app))
        try files.setAttributes(permissions, ofItemAtPath: profile.path)
        try Data().write(to: profile.appendingPathComponent("history.json"))
        XCTAssertFalse(allowed(app))
        try files.removeItem(at: profile)
        try files.createSymbolicLink(at: profile, withDestinationURL: home)
        XCTAssertFalse(allowed(app))
    }
}
