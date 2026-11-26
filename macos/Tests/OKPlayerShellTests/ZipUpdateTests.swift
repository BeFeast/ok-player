import Foundation
import XCTest
@testable import OKPlayerShell

final class ZipUpdateTests: XCTestCase {
    private func bridge(path: String, preferences: ZipUpdatePreferences = .init()) throws -> ZipUpdatesBridge {
        try XCTUnwrap(ZipUpdatesBridge(configuration: .init(
            version: "0.11.0", build: "42.7",
            install: .init(bundle: path, home: "/Users/test", packaged: true,
                           persistentIdentity: true, readOnly: false, updaterPresent: true, fixturePort: 43123),
            preferences: preferences)))
    }

    func testOfflineRefreshProjectsFailureAndKeepsTheSameRunningBuildInAbout() throws {
        let lifecycle = try bridge(path: "/Users/test/Downloads/OK Player.app")
        let checking = try XCTUnwrap(lifecycle.dispatch("check", ["now": 100.0, "automatic": false]))
        XCTAssertEqual(checking.phase, .checking)
        XCTAssertFalse(checking.canCheck)
        let offer: [String: Any] = [
            "version": "0.11.0", "build": "42.8", "sha256": String(repeating: "a", count: 64),
            "key": "ok-player/macos/builds/42.8/ok-player-macos-arm64.zip",
        ]
        let available = try XCTUnwrap(lifecycle.dispatch("checked", ["now": 101.0, "offer": offer]))
        XCTAssertEqual(available.downloadUrl?.host, "127.0.0.1")
        XCTAssertEqual(available.downloadUrl?.path, "/ok-player/macos/builds/42.8/ok-player-macos-arm64.zip")
        XCTAssertFalse(available.canInstall)
        XCTAssertNil(lifecycle.dispatch("install"))

        XCTAssertNotNil(lifecycle.dispatch("check", ["now": 102.0, "automatic": false]))
        let failed = try XCTUnwrap(lifecycle.dispatch("check_failed", ["now": 103.0, "detail": "Offline"]))
        XCTAssertEqual(failed.phase, .checkFailed)
        XCTAssertEqual(failed.problem, "Could not check for updates. Offline")
        XCTAssertEqual(failed.lastCheck, Date(timeIntervalSince1970: 103))
        XCTAssertNil(failed.downloadUrl)
        XCTAssertEqual(failed.installKind, "Relocated ZIP preview")

        let about = AboutDiagnostics(runtime: nil, updates: failed)
        XCTAssertEqual(about.version, "0.11.0")
        XCTAssertEqual(about.app.first { $0.name == "Build" }?.value, "42.7")
        XCTAssertEqual(about.app.first { $0.name == "Update channel" }?.value, "Beta")
        XCTAssertEqual(about.host.first { $0.name == "Install" }?.value, failed.installKind)
    }

    func testInitialPreferencesAndNullOfferDecodeAcrossTheBridge() throws {
        let lifecycle = try bridge(path: "/Users/test/Applications/OK Player.app", preferences: .init(
            channel: .stable, automatic: false, skippedStable: "42.8"))
        let initial = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(initial.feedUrl.path, "/ok-player/macos/stable/latest.json")
        XCTAssertEqual(initial.preferences.skippedStable, "42.8")
        XCTAssertNil(lifecycle.dispatch("check", ["now": 100.0, "automatic": true]))
        XCTAssertNotNil(lifecycle.dispatch("check", ["now": 100.0, "automatic": false]))
        let current = try XCTUnwrap(lifecycle.dispatch("checked", ["now": 101.0, "offer": NSNull()]))
        XCTAssertEqual(current.phase, .current)
        XCTAssertNil(current.offer)
    }

    func testUpdatesVerificationControlsParseFromCLI() throws {
        for (scenario, control) in [
            ("updates-status", "bad_manifest_signature"),
            ("settings-updates-route", "updates_search_route_disabled"),
        ] {
            let arguments = [
                "--verify-scenario=\(scenario).json", "--verify-fixture=open-preview.mp4",
                "--verify-output=evidence", "--verify-profile=profile", "--verify-appearance=dark"
            ]
            XCTAssertEqual(try XCTUnwrap(VerificationOptions(arguments: arguments)).control, "none")
            XCTAssertEqual(try XCTUnwrap(VerificationOptions(
                arguments: arguments + ["--verify-negative-control"])).control, control)
        }
    }
}
