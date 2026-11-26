import AppKit
import XCTest
@testable import OKPlayerShell

final class AdvancedSettingsTests: XCTestCase {
    func testHostedAdvancedVerificationRecognizesTheNegativeControl() throws {
        let arguments = [
            "--verify-scenario=settings-advanced.json", "--verify-fixture=movie.mp4",
            "--verify-output=evidence", "--verify-profile=profile", "--verify-appearance=dark",
            "--verify-phase=edit",
        ]
        XCTAssertEqual(try XCTUnwrap(VerificationOptions(arguments: arguments)).control, "none")
        let control = try XCTUnwrap(VerificationOptions(arguments: arguments + ["--verify-negative-control"]))
        XCTAssertEqual(control.control, "mpv_config_live_apply_and_presentation_disabled")
        XCTAssertEqual(control.phase, "edit")
    }

    @MainActor
    func testEditorKeepsRejectedDraftAndReopensWithLastValidSnippet() throws {
        _ = NSApplication.shared
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-mpv-config-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            mpvOptions: [MpvOption(name: "vo", value: "null"), MpvOption(name: "ao", value: "null")]))
        defer { client.close() }

        let settings = PlayerSettings()
        settings.connect(client)
        settings.show(page: .advanced, rememberFrame: false)
        defer { settings.close() }
        let pane = try XCTUnwrap(settings.window?.advancedPane)
        XCTAssertTrue(pane.applyButton.isEnabled)
        pane.editor.string = "deband=yes"
        pane.applyButton.performClick(nil)
        XCTAssertEqual(pane.settings?.activeDeband, "yes")
        XCTAssertEqual(pane.settings?.restartRequired, false)
        pane.editor.string = "deband=no\nscript=unsafe.lua"
        pane.applyButton.performClick(nil)
        XCTAssertFalse(pane.inlineProblem.isHidden)
        XCTAssertTrue(pane.inlineProblem.stringValue.hasPrefix("Line 2:"))
        XCTAssertTrue(pane.inlineProblem.stringValue.hasSuffix("Kept the previous configuration."))
        XCTAssertTrue(pane.lifecycle.isHidden)
        XCTAssertEqual(pane.lifecycle.stringValue, "")
        XCTAssertEqual(pane.editor.string, "deband=no\nscript=unsafe.lua")
        XCTAssertEqual(pane.settings?.text, "deband=yes")
        XCTAssertEqual(pane.settings?.activeDeband, "yes")

        settings.window?.navigate(to: .appearance)
        settings.window?.navigate(to: .advanced)
        let reopened = try XCTUnwrap(settings.window?.advancedPane)
        XCTAssertEqual(reopened.editor.string, "deband=yes")
        XCTAssertTrue(reopened.inlineProblem.isHidden)
    }
}
