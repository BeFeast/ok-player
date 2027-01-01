import AppKit
import XCTest
@testable import OKPlayerShell

private final class FakeHandoffSession: HandoffSession {
    var inspections: [String: LinkInspection] = [:]
    private(set) var queries: [Query] = []
    private(set) var commands: [Command] = []

    func query(_ query: Query) -> QueryResult? {
        queries.append(query)
        if case .inspectLink(let uri) = query, let inspection = inspections[uri] {
            return .linkInspection(inspection: inspection)
        }
        return nil
    }

    func dispatch(_ command: Command) -> DispatchResult {
        commands.append(command)
        return .applied
    }
}

final class IntegrationProtocolTests: XCTestCase {
    static let covered = [
        "command-restore-queue.json",
        "command-play-on.json",
        "command-discard-queue-resume.json",
        "command-close-for-quit.json", "command-close-for-quit-incomplete.json",
        "command-handle-link.json",
        "command-handle-launch-args.json",
        "command-set-uri-scheme-handling.json",
        "query-inspect-link.json",
        "query-reply-inspect-link.json",
        "query-integration-status.json",
        "query-reply-integration-status.json",
    ]

    private func sampleProbe() -> IntegrationProbe {
        IntegrationProbe(
            uriScheme: UriSchemeProbe(bundleRegistered: true, handlingEnabled: true, defaultHandlerMatches: true),
            fileAssociations: FileAssociationProbe(
                declaredVideoTypes: 20, declaredAudioTypes: 12, declaredPlaylistTypes: 2,
                declaredFolderType: true, defaultKeyTypes: 0, checkedKeyTypes: 5
            ),
            mediaControls: MediaControlsProbe(
                nowPlayingActive: true, remoteCommandsRegistered: true,
                dockMenuAvailable: true, displaySleepAvailable: true, hostPrivilegeNote: nil
            ),
            fileReveal: FileRevealProbe(supported: true, activeSourceRevealable: true),
            browserBridge: BrowserBridgeProbe(),
            companionHandoff: CompanionHandoffProbe(
                cliHandoffSupported: true, historyIndexAvailable: true,
                privateSession: false, lastHandoffSummary: "open (Launch Services): open"
            )
        )
    }

    func testIntegrationGoldenFixturesRoundTrip() throws {
        let commands: [String: Command] = [
            "integration/command-restore-queue.json": .restoreQueue,
            "integration/command-play-on.json": .playOn(pressed: "1800000000"),
            "integration/command-discard-queue-resume.json": .discardQueueResume,
            "integration/command-close-for-quit.json": .closeForQuit(),
            "integration/command-close-for-quit-incomplete.json": .closeForQuit(queueIncomplete: true),
            "integration/command-handle-link.json": .handleLink(
                uri: "ok-player://open?url=https%3A%2F%2Fexample.com%2Fclip.mp4&t=90",
                origin: .launchServices
            ),
            "integration/command-handle-launch-args.json": .handleLaunchArgs(
                args: ["/Users/example/Movies/film.mkv", "--resume", "90", "--sub", "off", "--audio", "2"],
                origin: .commandLine
            ),
            "integration/command-set-uri-scheme-handling.json": .setUriSchemeHandling(enabled: false),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }

        let inspectQuery = QueryEnvelope(query: .inspectLink(uri: "ok-player://add?url=https%3A%2F%2Fexample.com%2Fclip.mp4"))
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "integration/query-inspect-link.json"), inspectQuery)
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(inspectQuery),
            try GoldenFixtures.object("integration/query-inspect-link.json")
        )

        let inspectReply = try GoldenFixtures.decode(QueryReply.self, "integration/query-reply-inspect-link.json")
        XCTAssertEqual(
            inspectReply.result,
            .linkInspection(inspection: LinkInspection(isLink: true, action: .add, presentsWindow: false))
        )

        let statusQuery = QueryEnvelope(query: .integrationStatus(probe: sampleProbe()))
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "integration/query-integration-status.json"), statusQuery)
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(statusQuery),
            try GoldenFixtures.object("integration/query-integration-status.json")
        )

        let statusReply = try GoldenFixtures.decode(QueryReply.self, "integration/query-reply-integration-status.json")
        guard case .integrationStatus(let view) = statusReply.result else {
            return XCTFail("Expected integrationStatus reply")
        }
        XCTAssertTrue(view.uriSchemeHandlingEnabled)
        XCTAssertEqual(view.rows.count, 6)
        XCTAssertEqual(view.rows.first { $0.id == .uriScheme }?.value, "Default")
        XCTAssertEqual(view.rows.first { $0.id == .fileAssociations }?.value, "Registered")
        XCTAssertEqual(view.rows.first { $0.id == .mediaControls }?.value, "Operational")
        XCTAssertEqual(view.rows.first { $0.id == .fileReveal }?.value, "Ready")
        XCTAssertEqual(view.rows.first { $0.id == .browserBridge }?.value, "Not configured")
        XCTAssertEqual(view.rows.first { $0.id == .companionHandoff }?.value, "Operational")
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(statusReply),
            try GoldenFixtures.object("integration/query-reply-integration-status.json")
        )
    }

    func testHandoffRouterBuffersColdLaunchEventsInOrderAndRespectsPresentsWindow() {
        let router = HandoffRouter()
        var presented = 0
        router.onPresentWindow = { presented += 1 }

        let openLink = "ok-player://open?url=https%3A%2F%2Fexample.com%2Fa.mp4"
        let addLink = "ok-player://add?url=https%3A%2F%2Fexample.com%2Fb.mp4"

        XCTAssertNil(router.handleLink(openLink, origin: .launchServices))
        XCTAssertNil(router.handleLink(addLink, origin: .browserBridge))
        XCTAssertEqual(router.pendingCount, 2)
        XCTAssertEqual(presented, 0)

        let fake = FakeHandoffSession()
        fake.inspections[openLink] = LinkInspection(isLink: true, action: .open, presentsWindow: true)
        fake.inspections[addLink] = LinkInspection(isLink: true, action: .add, presentsWindow: false)

        XCTAssertTrue(router.connect(fake))
        XCTAssertEqual(router.pendingCount, 0)
        XCTAssertEqual(presented, 1, "only the open link should raise the window; add while playing must not")
        XCTAssertEqual(fake.commands, [
            .handleLink(uri: openLink, origin: .launchServices),
            .handleLink(uri: addLink, origin: .browserBridge),
        ])
    }

    func testExtractLaunchArgsFiltersMacOSFlagsAndPreservesCompanionSwitches() {
        let filtered = HandoffRouter.extractLaunchArgs(from: [
            "-psn_0_12345",
            "-NSDocumentRevisionsDebugMode", "YES",
            "--resume", "1:30",
            "--sub", "off",
            "--audio", "2",
            "/Users/example/Movies/film.mkv",
            "--verify-scenario=/tmp/s.json",
        ])
        XCTAssertEqual(filtered, ["--resume", "1:30", "--sub", "off", "--audio", "2", "/Users/example/Movies/film.mkv"])
        XCTAssertTrue(HandoffRouter.isOkPlayerURI("OK-PLAYER://open?url=https%3A%2F%2Fexample.com%2Fv.mp4"))
        XCTAssertFalse(HandoffRouter.isOkPlayerURI("https://example.com/ok-player://x"))
    }

    func testFileRevealValidatesLocalFilesAndRejectsMissingOrRemoteSources() {
        var revealed: [URL] = []
        let reveal = FileReveal(
            fileExists: { $0 == "/Users/example/Movies/film.mkv" },
            revealURLs: { revealed.append(contentsOf: $0) }
        )

        XCTAssertEqual(reveal.reveal(source: nil), .failure(.noActiveMedia))
        XCTAssertEqual(
            reveal.reveal(source: MediaSource(kind: .url, location: "https://example.com/a.mp4")),
            .failure(.notLocalFile)
        )
        XCTAssertEqual(
            reveal.reveal(source: MediaSource(kind: .local, location: "/Users/example/Movies/missing.mkv")),
            .failure(.missingOnDisk)
        )
        XCTAssertEqual(
            reveal.reveal(source: MediaSource(kind: .local, location: "/Users/example/Movies/film.mkv")),
            .success(URL(fileURLWithPath: "/Users/example/Movies/film.mkv"))
        )
        XCTAssertEqual(revealed, [URL(fileURLWithPath: "/Users/example/Movies/film.mkv")])
        XCTAssertFalse(FileRevealError.missingOnDisk.userMessage.contains("/Users/"))
    }

    /// The window waits for the answer (#1668).
    func testRevealInFinderDoesNotWaitForASilentDisk() async throws {
        let answers = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var revealed = 0
        let reveal = FileReveal(patience: 0.4, fileExists: { path in
            if path.hasPrefix("/Volumes/silent/") { _ = answers.wait(timeout: .now() + 20) }
            return true
        }, revealURLs: { _ in revealed += 1 })
        let begun = Date()
        for _ in 0..<20 { XCTAssertEqual(reveal.reveal(path: "/Volumes/silent/film.mkv"), .failure(.silentDisk)) }
        XCTAssertLessThan(Date().timeIntervalSince(begun), 5)
        XCTAssertEqual(revealed, 0)
        for path in ["/Volumes/other/film.mkv", "/Users/example/film.mkv"] {
            XCTAssertEqual(reveal.reveal(path: path), .success(URL(fileURLWithPath: path)), "another disk answers")
        }
        XCTAssertEqual(revealed, 2)
        revealed = 0
        for _ in 0..<40 { answers.signal() }
        for _ in 0..<200 where revealed == 0 {
            _ = reveal.reveal(path: "/Volumes/silent/film.mkv")
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        XCTAssertEqual(revealed, 1, "it can be asked again once the disk has answered")
    }

    func testMacIntegrationProbeInspectsUrlSchemesAndBrowserNativeHost() throws {
        let infoWithScheme: [String: Any] = [
            "CFBundleURLTypes": [
                ["CFBundleURLName": "uk.oklabs.ok-player", "CFBundleURLSchemes": ["ok-player"]],
            ],
        ]
        XCTAssertTrue(MacIntegrationProbe.declaresUrlScheme("ok-player", in: infoWithScheme))
        XCTAssertFalse(MacIntegrationProbe.declaresUrlScheme("ok-player", in: [:]))

        let temp = FileManager.default.temporaryDirectory
            .appendingPathComponent("okp-browser-probe-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: temp) }
        try FileManager.default.createDirectory(at: temp, withIntermediateDirectories: true)

        let hostsDir = temp.appendingPathComponent("NativeMessagingHosts", isDirectory: true)
        try FileManager.default.createDirectory(at: hostsDir, withIntermediateDirectories: true)

        let probe = MacIntegrationProbe(browserCandidates: [
            MacIntegrationProbe.BrowserCandidate(name: "Helium", hostsDirectory: hostsDir),
        ])
        let empty = probe.probeBrowserBridge()
        XCTAssertFalse(empty.nativeHostInstalled)

        // Stage valid manifest + executable helper + executable fake player launcher.
        let helperDir = temp.appendingPathComponent("host", isDirectory: true)
        try FileManager.default.createDirectory(at: helperDir, withIntermediateDirectories: true)
        let helper = helperDir.appendingPathComponent("ok_player_browser_host.py")
        let player = helperDir.appendingPathComponent("ok-player")
        try "#!/bin/sh\nexit 0\n".write(to: helper, atomically: true, encoding: .utf8)
        try "#!/bin/sh\nexit 0\n".write(to: player, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: helper.path)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: player.path)

        let config = helperDir.appendingPathComponent("host-config.json")
        let configBytes = try JSONSerialization.data(withJSONObject: ["player_path": player.path])
        try configBytes.write(to: config)

        let manifest = hostsDir.appendingPathComponent("\(MacIntegrationProbe.browserHostName).json")
        let manifestBytes = try JSONSerialization.data(withJSONObject: [
            "name": MacIntegrationProbe.browserHostName,
            "description": "OK Player",
            "path": helper.path,
            "type": "stdio",
            "allowed_origins": ["chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"],
        ])
        try manifestBytes.write(to: manifest)

        let valid = probe.probeBrowserBridge()
        XCTAssertTrue(valid.nativeHostInstalled)
        XCTAssertTrue(valid.nativeHostExecutable)
        XCTAssertTrue(valid.playerPathValid)
        XCTAssertEqual(valid.configuredBrowsers, ["Helium"])
    }

    @MainActor
    func testIntegrationSettingsPaneRendersRowsAndFiresActions() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "integration/query-reply-integration-status.json")
        guard case .integrationStatus(let status) = reply.result else {
            return XCTFail("Expected integration status fixture")
        }
        let pane = IntegrationSettingsPane(status: status)
        XCTAssertEqual(pane.uriSchemeSwitch.state, .on)
        XCTAssertEqual(pane.rowBadges[.uriScheme]?.stringValue, "Default")
        XCTAssertEqual(pane.rowBadges[.fileAssociations]?.stringValue, "Registered")
        XCTAssertEqual(pane.rowBadges[.mediaControls]?.stringValue, "Operational")

        var toggled: [Bool] = []
        var refreshed = 0
        var copied = 0
        pane.onToggleUriScheme = { toggled.append($0) }
        pane.onRefresh = { refreshed += 1 }
        pane.onCopyDiagnostics = { copied += 1 }

        pane.uriSchemeSwitch.state = .off
        _ = NSApp.sendAction(pane.uriSchemeSwitch.action!, to: pane.uriSchemeSwitch.target, from: pane.uriSchemeSwitch)
        pane.refreshButton.performClick(nil)
        pane.copyDiagnosticsButton.performClick(nil)

        XCTAssertEqual(toggled, [false])
        XCTAssertEqual(refreshed, 1)
        XCTAssertEqual(copied, 1)
    }
}
