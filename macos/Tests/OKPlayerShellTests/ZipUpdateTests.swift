import Foundation
import XCTest
@testable import OKPlayerShell

final class ZipUpdateTests: XCTestCase {
    private func bridge(path: String, preferences: ZipUpdatePreferences = .init(),
                        installs: Bool = false) throws -> ZipUpdatesBridge {
        try XCTUnwrap(ZipUpdatesBridge(configuration: .init(
            version: "0.11.0", build: "42.7",
            install: .init(bundle: path, home: "/Users/test", packaged: true,
                           persistentIdentity: true, readOnly: false, updaterPresent: true, fixturePort: 43123,
                           fixtureInstall: installs),
            preferences: preferences)))
    }

    private let offer: [String: Any] = [
        "version": "0.11.0", "build": "42.8", "sha256": String(repeating: "a", count: 64),
        "key": "ok-player/macos/builds/42.8/ok-player-macos-arm64.zip",
    ]

    func testOfflineRefreshProjectsFailureAndKeepsTheSameRunningBuildInAbout() throws {
        let lifecycle = try bridge(path: "/Users/test/Downloads/OK Player.app")
        XCTAssertTrue(lifecycle.apply("check", ["now": 100.0, "automatic": false]))
        let checking = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(checking.phase, .checking)
        XCTAssertFalse(checking.canCheck)
        let offer: [String: Any] = [
            "version": "0.11.0", "build": "42.8", "sha256": String(repeating: "a", count: 64),
            "key": "ok-player/macos/builds/42.8/ok-player-macos-arm64.zip",
        ]
        XCTAssertTrue(lifecycle.apply("checked", ["now": 101.0, "offer": offer]))
        let available = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(available.downloadUrl?.host, "127.0.0.1")
        XCTAssertEqual(available.downloadUrl?.path, "/ok-player/macos/builds/42.8/ok-player-macos-arm64.zip")
        XCTAssertFalse(available.canDownload)
        XCTAssertFalse(lifecycle.apply("download", [:]))

        XCTAssertTrue(lifecycle.apply("check", ["now": 102.0, "automatic": false]))
        XCTAssertTrue(lifecycle.apply("check_failed", ["now": 103.0, "detail": "Offline"]))
        let failed = try XCTUnwrap(lifecycle.view())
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
        XCTAssertEqual(initial.feedUrl?.path, "/ok-player/macos/stable/latest.json")
        XCTAssertEqual(initial.preferences.skippedStable, "42.8")
        XCTAssertFalse(lifecycle.apply("check", ["now": 100.0, "automatic": true]))
        XCTAssertTrue(lifecycle.apply("check", ["now": 100.0, "automatic": false]))
        XCTAssertTrue(lifecycle.apply("checked", ["now": 101.0, "offer": NSNull()]))
        let current = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(current.phase, .current)
        XCTAssertNil(current.offer)
    }

    func testMissingViewAfterCheckCompletionIsReadAgain() throws {
        let lifecycle = try bridge(path: "/Users/test/Downloads/OK Player.app")
        XCTAssertTrue(lifecycle.apply("check", ["now": 100.0, "automatic": false]))
        let state = DropUpdateViews(lifecycle)
        let updates = PlayerUpdates(defaults: nil, makeState: { _ in state })
        XCTAssertEqual(updates.view.phase, .checking)

        state.remaining = 1
        updates.finishCheck(.success(Data("null".utf8)))
        XCTAssertEqual(updates.view.phase, .current)
        XCTAssertTrue(updates.view.canCheck)
        XCTAssertNotNil(updates.view.lastCheck)
    }

    func testMissingLifecycleOrRepeatedMissingViewDisablesUpdates() throws {
        let unavailable = PlayerUpdates(defaults: nil, makeState: { _ in nil })
        XCTAssertEqual(unavailable.view.phase, .unavailable)
        XCTAssertFalse(unavailable.view.canConfigure)
        XCTAssertFalse(unavailable.view.canCheck)
        XCTAssertNil(unavailable.view.downloadUrl)

        let lifecycle = try bridge(path: "/Users/test/Downloads/OK Player.app")
        XCTAssertTrue(lifecycle.apply("check", ["now": 100.0, "automatic": false]))
        let state = DropUpdateViews(lifecycle)
        let updates = PlayerUpdates(defaults: nil, makeState: { _ in state })
        state.remaining = 2
        updates.finishCheck(.success(Data("null".utf8)))
        XCTAssertEqual(updates.view.phase, .unavailable)
        XCTAssertFalse(updates.view.canCheck)
        XCTAssertFalse(updates.view.canDownload)
        XCTAssertFalse(updates.view.canRestart)
    }

    func testBackgroundModeStagesTheOfferAndWaitsForRestartAcrossTheBridge() throws {
        let lifecycle = try bridge(path: "/Users/test/Applications/OK Player.app", installs: true)
        let initial = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(initial.preferences.mode, .background)
        XCTAssertEqual(initial.checkInterval, [28 * 60, 30 * 60])
        XCTAssertFalse(initial.modeDescription.isEmpty)
        XCTAssertTrue(lifecycle.apply("check", ["now": 100.0, "automatic": true]))
        XCTAssertTrue(lifecycle.apply("checked", ["now": 101.0, "offer": offer]))
        let downloading = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(downloading.phase, .downloading)
        XCTAssertTrue(downloading.startDownload)
        XCTAssertFalse(downloading.canRestart)
        XCTAssertTrue(lifecycle.apply("staged", [:]))
        let ready = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(ready.phase, .ready)
        XCTAssertTrue(ready.canRestart)
        XCTAssertEqual(ready.build, "42.7")
        XCTAssertEqual(ready.notice, "OK Player build 42.8 is ready. Closing the player installs it.")
        XCTAssertTrue(lifecycle.apply("restart", [:]))
        XCTAssertEqual(lifecycle.view()?.phase, .confirming)
        XCTAssertTrue(lifecycle.apply("confirm_failed", ["detail": "Offline"]))
        XCTAssertEqual(lifecycle.view()?.phase, .ready)
        XCTAssertTrue(lifecycle.apply("restart", [:]))
        XCTAssertTrue(lifecycle.apply("restart_refused", ["withdrawn": false]))
        let refused = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(refused.phase, .idle)
        XCTAssertTrue(refused.recheck)
        XCTAssertFalse(refused.canRestart)
        XCTAssertFalse(lifecycle.apply("confirmed", [:]))
    }

    func testStageLostDuringACheckCannotLeaveADeadRestartButton() throws {
        let lifecycle = try bridge(path: "/Users/test/Applications/OK Player.app", installs: true)
        XCTAssertTrue(lifecycle.apply("check", ["now": 100.0, "automatic": false]))
        XCTAssertTrue(lifecycle.apply("checked", ["now": 101.0, "offer": offer]))
        XCTAssertTrue(lifecycle.apply("staged", [:]))
        XCTAssertTrue(lifecycle.apply("check", ["now": 500.0, "automatic": true]))
        XCTAssertTrue(lifecycle.apply("stage_lost", ["detail": "gone"]))
        XCTAssertTrue(lifecycle.apply("check_failed", ["now": 501.0, "detail": "Offline"]))
        let failed = try XCTUnwrap(lifecycle.view())
        XCTAssertEqual(failed.phase, .checkFailed)
        XCTAssertFalse(failed.canRestart)
    }

    func testLegacyAutomaticSwitchBecomesAModeAndTheModeIsStored() throws {
        let suite = "okp-update-mode-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(false, forKey: "signedUpdateAutoCheck")
        let updates = PlayerUpdates(defaults: defaults, makeState: { configuration in
            var configuration = configuration
            configuration.install.updaterPresent = true
            return ZipUpdatesBridge(configuration: configuration)
        })
        XCTAssertEqual(updates.view.preferences.mode, .off)
        XCTAssertNil(updates.view.checkInterval)
        // The resolved mode is stored at once: dropping the legacy key keeps Off.
        XCTAssertEqual(defaults.string(forKey: "signedUpdateMode"), "off")
        defaults.removeObject(forKey: "signedUpdateAutoCheck")
        let reopened = PlayerUpdates(defaults: defaults)
        XCTAssertEqual(reopened.view.preferences.mode, .off)
        updates.setMode(.ask)
        XCTAssertEqual(defaults.string(forKey: "signedUpdateMode"), "ask")
        XCTAssertEqual(updates.view.checkInterval, [28 * 60, 30 * 60])
    }

    func testShellStartsTheDownloadOkpCoreAsksForAndReportsAnUpdaterThatCannotRun() throws {
        let lifecycle = try bridge(path: "/Users/test/Applications/OK Player.app", installs: true)
        XCTAssertTrue(lifecycle.apply("check", ["now": 100.0, "automatic": false]))
        let updates = PlayerUpdates(defaults: nil, makeState: { _ in lifecycle })
        var notices: [String] = []
        updates.notice = { notices.append($0) }
        // The test bundle has no okp-updater, so starting the download fails at once.
        updates.finishCheck(.success(try JSONSerialization.data(withJSONObject: offer)))
        XCTAssertEqual(updates.view.phase, .installFailed)
        XCTAssertTrue(updates.view.problem?.hasPrefix("Could not download the update.") == true)
        XCTAssertTrue(updates.view.canDownload)
        XCTAssertFalse(updates.view.canRestart)
        XCTAssertEqual(notices, [])
    }

    /// A packaged bundle whose okp-updater is SCRIPT's install step; its check step
    /// offers build 42.8.
    private func scriptedUpdates(_ install: String, root: URL, defaults: UserDefaults? = nil) throws -> PlayerUpdates {
        let contents = root.appendingPathComponent("OK Player.app/Contents")
        try FileManager.default.createDirectory(at: contents.appendingPathComponent("MacOS"),
                                                withIntermediateDirectories: true)
        try PropertyListSerialization.data(fromPropertyList: [
            "CFBundleIdentifier": "invalid.example.updates", "CFBundlePackageType": "APPL",
            "CFBundleVersion": "42.7", "CFBundleShortVersionString": "0.11.0",
            "OKPPackageKind": "ZIP preview", "OKPUpdateSigningMode": "self-signed",
        ], format: .xml, options: 0).write(to: contents.appendingPathComponent("Info.plist"))
        let offerJSON = String(decoding: try JSONSerialization.data(withJSONObject: offer), as: UTF8.self)
        let helper = contents.appendingPathComponent("MacOS/okp-updater")
        try """
            #!/bin/sh
            case "$1" in
              fixture-check) echo '\(offerJSON)' ;;
              fixture-install) \(install) ;;
              fixture-clean) echo cleaned > '\(root.appendingPathComponent("cleaned").path)' ;;
            esac
            """.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: helper.path)
        let updates = PlayerUpdates(bundle: try XCTUnwrap(Bundle(url: contents.deletingLastPathComponent())),
                                    defaults: defaults)
        updates.configureFixture(.init(port: 43123, key: root.path, allowsInstall: true))
        return updates
    }

    private func spin(until condition: () -> Bool, timeout: TimeInterval = 10) {
        let limit = Date().addingTimeInterval(timeout)
        while !condition() && Date() < limit { RunLoop.main.run(until: Date().addingTimeInterval(0.02)) }
    }

    func testAnAppInQuarantineIsNotPromisedAnUpdateAtQuit() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        for quarantined in [false, true] {
            let folder = root.appendingPathComponent("\(quarantined)")
            _ = try scriptedUpdates("true", root: folder)
            let app = folder.appendingPathComponent("OK Player.app")
            // Nothing in this bundle is started: macOS would ask about it in a window.
            if quarantined { XCTAssertEqual(setxattr(app.path, "com.apple.quarantine", "0081;0;Tests;", 13, 0, 0), 0) }
            let updates = PlayerUpdates(bundle: try XCTUnwrap(Bundle(url: app)), defaults: nil)
            updates.configureFixture(.init(port: 43123, key: root.path, allowsInstall: true))
            XCTAssertEqual(updates.view.modeDescription.contains("when you close OK Player"), !quarantined)
        }
    }

    /// An updater that holds the update and writes down what the app tells it until the app is gone.
    private func listening(_ first: String = "echo ready") throws -> (updates: PlayerUpdates, words: () -> String?) {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        let heard = root.appendingPathComponent("heard")
        // The file appears whole, when nobody can say anything more.
        let updates = try scriptedUpdates(
            "\(first); cat > '\(heard.path).part'; mv '\(heard.path).part' '\(heard.path)'", root: root)
        return (updates, { try? String(contentsOf: heard, encoding: .utf8) })
    }

    func testOnlyACertainOrdinaryQuitTellsTheUpdaterToInstallAndOnlyOnce() throws {
        for (ordinary, expected) in [(true, "quit\n"), (false, "")] {
            let (updates, words) = try listening()
            updates.check()
            spin { updates.view.phase == .ready }
            updates.appEnds(ordinary: ordinary)
            updates.appEnds(ordinary: true)
            spin { words() != nil }
            XCTAssertEqual(words(), expected)
        }
    }

    func testAQuitWhileRestartNowAsksTheChannelInstallsToo() throws {
        let (updates, words) = try listening()
        updates.check()
        spin { updates.view.phase == .ready }
        updates.restart()
        XCTAssertEqual(updates.view.phase, .confirming)
        updates.appEnds(ordinary: true)
        spin { words() != nil }
        XCTAssertEqual(words(), "confirm\nquit\n")
    }

    /// The quit waits for the last report of a film, and the verdict for Restart Now arrives meanwhile.
    func testAVerdictDuringTheQuitDoesNotOpenThePlayerAgain() throws {
        for ordinary in [true, false] {
            let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            defer { try? FileManager.default.removeItem(at: root) }
            let heard = root.appendingPathComponent("heard"), go = root.appendingPathComponent("go")
            let updates = try scriptedUpdates("""
                echo ready; read -r word; while [ ! -e '\(go.path)' ]; do sleep 0.01; done
                echo confirmed; cat > '\(heard.path).part'; mv '\(heard.path).part' '\(heard.path)'
                """, root: root)
            updates.willRelaunch = { XCTFail("the player was asked to open the new build") }
            updates.check()
            spin { updates.view.phase == .ready }
            updates.restart()
            updates.quitIsAccepted()
            try Data().write(to: go)
            // The verdict has to be read before the end comes.
            spin { FileManager.default.fileExists(atPath: heard.path + ".part") }
            spin(until: { false }, timeout: 0.3)
            updates.appEnds(ordinary: ordinary)
            spin { FileManager.default.fileExists(atPath: heard.path) }
            XCTAssertEqual(try String(contentsOf: heard, encoding: .utf8), ordinary ? "quit\n" : "")
        }
    }

    func testABuildThatWasTakenBackIsNotInstalledAtAQuitAgain() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let name = "OKPlayerTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        for (taken, expected) in [("42.8", ""), ("42.6", "quit\n")] {
            defaults.set(taken, forKey: UpdateFirstStart.takenBackKey)
            let folder = root.appendingPathComponent(taken), heard = folder.appendingPathComponent("heard")
            let updates = try scriptedUpdates(
                "echo ready; cat > '\(heard.path).part'; mv '\(heard.path).part' '\(heard.path)'", root: folder, defaults: defaults)
            updates.check()
            spin { updates.view.phase == .ready }
            XCTAssertTrue(updates.view.canRestart)
            updates.appEnds(ordinary: true)
            spin { FileManager.default.fileExists(atPath: heard.path) }
            XCTAssertEqual(try String(contentsOf: heard, encoding: .utf8), expected, taken)
        }
    }

    func testAQuitDuringTheDownloadSaysNothing() throws {
        var (updates, words): (PlayerUpdates?, () -> String?) = try listening("true")
        updates?.check()
        spin { updates?.view.phase == .downloading }
        updates?.appEnds(ordinary: true)
        // As with the end of the app: the updater is let go.
        updates = nil
        spin { words() != nil }
        XCTAssertEqual(words(), "")
    }

    /// The real delegate: being asked to quit is not the end yet, and the end sends the word.
    @MainActor func testThePlayerSendsTheWordAtItsEndAndNotWhenItIsAsked() throws {
        let (updates, words) = try listening()
        updates.check()
        spin { updates.view.phase == .ready }
        let app = PlayerApp()
        app.settings = PlayerSettings(updateDefaults: nil, updates: updates)
        XCTAssertEqual(app.applicationShouldTerminate(NSApplication.shared), .terminateNow)
        XCTAssertTrue(updates.view.canRestart)
        spin(until: { words() != nil }, timeout: 0.3)
        XCTAssertNil(words())
        app.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
        spin { words() != nil }
        XCTAssertEqual(words(), "quit\n")
    }

    func testTheStartAsksForWhatAnEarlierUpdaterHasLeftToBeRemoved() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let updates = try scriptedUpdates("true", root: root)
        updates.setMode(.off)
        updates.start()
        let cleaned = root.appendingPathComponent("cleaned")
        spin { FileManager.default.fileExists(atPath: cleaned.path) }
        XCTAssertTrue(FileManager.default.fileExists(atPath: cleaned.path))
    }

    func testRetryFromAnUpdaterThatExitsNeverBringsBackRestartNow() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        // Both orders: the reply first and the exit later, and the exit first with
        // the reply still buffered in a pipe a background child holds open.
        for (name, install) in [
            ("reply first", #"echo ready; read -r command; echo "retry Offline"; sleep 1"#),
            ("exit first", #"echo ready; read -r command; (sleep 1; echo "retry Offline") & exit 0"#),
        ] {
            let updates = try scriptedUpdates(install, root: root.appendingPathComponent(UUID().uuidString))
            updates.check()
            spin { updates.view.phase == .ready }
            XCTAssertEqual(updates.view.phase, .ready, name)
            updates.restart()
            XCTAssertEqual(updates.view.phase, .confirming, name)
            spin { updates.view.phase == .installFailed }
            XCTAssertEqual(updates.view.phase, .installFailed, name)
            XCTAssertFalse(updates.view.canRestart, name)
            XCTAssertTrue(updates.view.problem?.hasPrefix("The downloaded update was lost.") == true, name)
            // Nothing later revives it.
            spin(until: { false }, timeout: 1.5)
            XCTAssertFalse(updates.view.canRestart, name)
        }
    }

    func testAnUpdaterThatNeverAnswersRestartNowEndsTheStage() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let updates = try scriptedUpdates(#"echo ready; read -r command; sleep 30"#, root: root)
        updates.confirmationTimeout = 1
        updates.check()
        spin { updates.view.phase == .ready }
        updates.restart()
        XCTAssertEqual(updates.view.phase, .confirming)
        spin { updates.view.phase == .installFailed }
        XCTAssertEqual(updates.view.phase, .installFailed)
        XCTAssertEqual(updates.view.problem, "The downloaded update was lost. The updater did not answer in time.")
        XCTAssertFalse(updates.view.canRestart)
    }

    func testTheFirstAttemptsTimerDoesNotEndASecondAttempt() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        // First Restart Now: `retry` at once. Second: answered `withdrawn` a
        // second later. The timers fire only when the test says so.
        let updates = try scriptedUpdates(
            #"echo ready; read -r a; echo "retry Offline"; read -r b; sleep 1; echo withdrawn; read -r c"#,
            root: root)
        var timers: [() -> Void] = []
        updates.confirmationTimer = { _, fire in timers.append(fire) }
        var notices: [String] = []
        updates.notice = { notices.append($0) }
        updates.check()
        spin { updates.view.phase == .ready }
        updates.restart()
        spin { updates.view.phase == .ready && updates.view.problem != nil }
        XCTAssertEqual(updates.view.problem, "Could not confirm the update. Offline")
        updates.restart()
        XCTAssertEqual(updates.view.phase, .confirming)
        XCTAssertEqual(timers.count, 2)
        // The first attempt's timer fires while the second attempt waits.
        timers[0]()
        XCTAssertEqual(updates.view.phase, .confirming, "the first attempt's timer ended the second")
        spin { updates.view.phase != .confirming }
        XCTAssertNotEqual(updates.view.phase, .installFailed)
        XCTAssertEqual(notices.first, "Build 42.8 was withdrawn. OK Player stays on this version.")
        // The second attempt's own timer is harmless once it was answered.
        timers[1]()
        XCTAssertNotEqual(updates.view.phase, .installFailed)
    }

    func testTimeoutClosesTheUpdatersInputSoItCanRemoveItsStage() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let stage = root.appendingPathComponent("stage")
        // Like okp-updater: the stage exists until stdin closes, then it is removed.
        // The re-check never answers. Cleanup takes a moment after EOF, so an
        // immediate SIGTERM would leave the stage behind.
        let updates = try scriptedUpdates(
            #"mkdir -p '\#(stage.path)'; echo ready; read -r command; read -r none; sleep 0.5; rm -rf '\#(stage.path)'"#,
            root: root)
        updates.confirmationTimeout = 1
        updates.cleanupGrace = 5
        updates.check()
        spin { updates.view.phase == .ready }
        XCTAssertTrue(FileManager.default.fileExists(atPath: stage.path))
        updates.restart()
        spin { updates.view.phase == .installFailed }
        spin { !FileManager.default.fileExists(atPath: stage.path) }
        XCTAssertFalse(FileManager.default.fileExists(atPath: stage.path))
    }

    func testRetryFromALiveUpdaterKeepsTheStage() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let updates = try scriptedUpdates(
            #"echo ready; read -r command; echo "retry Offline"; read -r again"#, root: root)
        updates.check()
        spin { updates.view.phase == .ready }
        updates.restart()
        spin { updates.view.phase == .ready && updates.view.problem != nil }
        XCTAssertEqual(updates.view.phase, .ready)
        XCTAssertTrue(updates.view.canRestart)
        XCTAssertEqual(updates.view.problem, "Could not confirm the update. Offline")
    }

    func testZipDeliveryMarkerAndBuildChannelAreIndependentOfSelectedChannel() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }

        func bundle(_ name: String, packaged: Bool) throws -> Bundle {
            let bundleURL = root.appendingPathComponent("\(name).app")
            let contents = bundleURL.appendingPathComponent("Contents")
            try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
            var plist = [
                "CFBundleIdentifier": "invalid.example.\(name)", "CFBundlePackageType": "APPL",
                "CFBundleVersion": "42.7", "CFBundleShortVersionString": "0.11.0",
                "OKPReleaseChannel": "Preview",
            ]
            if packaged { plist["OKPPackageKind"] = "ZIP preview" }
            try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
                .write(to: contents.appendingPathComponent("Info.plist"))
            return try XCTUnwrap(Bundle(url: bundleURL))
        }

        let development = try bundle("Development", packaged: false)
        let packaged = try bundle("Packaged", packaged: true)
        for (app, installKind) in [(development, "Development build"), (packaged, "Relocated ZIP preview")] {
            let updates = PlayerUpdates(bundle: app, defaults: nil)
            let about = AboutDiagnostics(bundle: app, runtime: nil, updates: updates.view)
            XCTAssertEqual(updates.view.installKind, installKind)
            XCTAssertEqual(about.host.first { $0.name == "Install" }?.value, installKind)
            XCTAssertEqual(about.app.first { $0.name == "Channel" }?.value, "Preview")
            XCTAssertEqual(about.app.first { $0.name == "Update channel" }?.value, "Beta")
        }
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

private final class DropUpdateViews: ZipUpdateState {
    let bridge: ZipUpdatesBridge
    var remaining = 0

    init(_ bridge: ZipUpdatesBridge) { self.bridge = bridge }

    func apply(_ action: String, _ fields: [String: Any]) -> Bool { bridge.apply(action, fields) }

    func view() -> ZipUpdateView? {
        if remaining > 0 {
            remaining -= 1
            return nil
        }
        return bridge.view()
    }
}
