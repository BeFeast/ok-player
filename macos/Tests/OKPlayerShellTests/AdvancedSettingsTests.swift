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

        let window = try XCTUnwrap(settings.window)
        var answer: ((NSApplication.ModalResponse) -> Void)?
        window.answerUnsaved = { _, done in answer = done }
        window.navigate(to: .appearance)
        XCTAssertEqual(window.selectedPage, .advanced)
        try XCTUnwrap(answer)(.alertSecondButtonReturn)
        XCTAssertEqual(window.selectedPage, .appearance)
        window.navigate(to: .advanced)
        let reopened = try XCTUnwrap(window.advancedPane)
        XCTAssertEqual(reopened.editor.string, "deband=yes")
        XCTAssertTrue(reopened.inlineProblem.isHidden)

        // Quitting closes Settings too.
        var quits = 0
        var activations = 0
        settings.activateApp = { activations += 1 }
        XCTAssertFalse(settings.stopsQuit { quits += 1 }, "nothing to decide")
        XCTAssertEqual(activations, 0)
        reopened.editor.string = "deband=no"
        XCTAssertTrue(settings.stopsQuit { quits += 1 })
        XCTAssertEqual(activations, 1, "the question comes in front of other apps")
        try XCTUnwrap(answer)(.alertThirdButtonReturn)
        XCTAssertEqual(quits, 0, "Cancel keeps the app open")
        XCTAssertTrue(settings.stopsQuit { quits += 1 })
        try XCTUnwrap(answer)(.alertFirstButtonReturn)
        XCTAssertEqual(quits, 1)
        XCTAssertEqual(reopened.settings?.text, "deband=no")
        XCTAssertFalse(settings.stopsQuit { quits += 1 })
    }
}

/// An unsaved mpv.conf edit and what would lose it: another page, the search, the
/// close button. The window writes to a stand-in that refuses the text `bad`.
final class UnsavedMpvConfigTests: XCTestCase {
    private enum FixtureError: Error { case wrongResult }

    private var window: SettingsWindow!
    private var applied: [String] = []
    private var questions: [NSAlert] = []
    private var answer: ((NSApplication.ModalResponse) -> Void)?

    @MainActor
    private func openEditor() throws -> AdvancedSettingsPane {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "settings/reply-settings.json")
        guard case .settings(let state) = reply.result else { throw FixtureError.wrongResult }
        window = SettingsWindow(state: state)
        window.showAdvancedSettings(saved("deband=yes"), problem: nil)
        window.onApplyMpvConfig = { [unowned self] text in
            self.applied.append(text)
            let refused = text == "bad"
            self.window.showAdvancedSettings(self.saved(refused ? "deband=yes" : text),
                                             problem: refused ? "Line 1: not supported" : nil)
        }
        window.answerUnsaved = { [unowned self] alert, done in
            self.questions.append(alert)
            self.answer = done
        }
        window.navigate(to: .advanced)
        return try XCTUnwrap(window.advancedPane)
    }

    override func tearDown() {
        window?.close()
        window = nil
        super.tearDown()
    }

    private func saved(_ text: String) -> AdvancedSettingsView {
        AdvancedSettingsView(text: text, editable: true, restartRequired: false, activeDeband: nil,
                             startupProblem: nil, supportedOptions: [], log: [])
    }

    @MainActor
    private func search(_ text: String) {
        window.searchField.stringValue = text
        window.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: window.searchField))
    }

    @MainActor
    func testAnotherPageAsksAboutAnUnsavedEdit() throws {
        _ = try openEditor()
        let playback = try XCTUnwrap(window.railButtons.first { $0.page == .playback })
        playback.performClick(nil)
        XCTAssertEqual(window.selectedPage, .playback)
        XCTAssertTrue(questions.isEmpty, "nothing was edited")

        window.navigate(to: .advanced)
        let pane = try XCTUnwrap(window.advancedPane)
        pane.editor.string = "deband=no"
        playback.performClick(nil)
        let question = try XCTUnwrap(questions.first)
        XCTAssertEqual(question.messageText, "Save changes to mpv.conf?")
        XCTAssertEqual(question.buttons.map(\.title), ["Save", "Don't Save", "Cancel"])
        XCTAssertEqual(window.selectedPage, .advanced)
        XCTAssertEqual(window.railButtons.filter { $0.state == .on }.map(\.page), [.advanced])
        playback.performClick(nil)
        XCTAssertEqual(questions.count, 1, "asked once at a time")
        try XCTUnwrap(answer)(.alertThirdButtonReturn)
        XCTAssertTrue(window.advancedPane === pane)
        XCTAssertEqual(pane.editor.string, "deband=no")
        XCTAssertEqual(applied, [])

        window.navigate(to: .advanced)
        XCTAssertEqual(window.advancedPane?.editor.string, "deband=no", "its own page keeps the edit")
        XCTAssertEqual(questions.count, 1)

        playback.performClick(nil)
        try XCTUnwrap(answer)(.alertFirstButtonReturn)
        XCTAssertEqual(applied, ["deband=no"])
        XCTAssertEqual(window.selectedPage, .playback)
        XCTAssertNil(window.advancedPane)
        window.navigate(to: .appearance)
        XCTAssertEqual(questions.count, 2, "the saved edit is not asked about again")
    }

    /// Quit works while the question of another page is open. It asks nothing new, and
    /// the answer then quits instead of turning the page.
    @MainActor
    func testQuitCountsWhileTheQuestionOfAnotherPageIsOpen() throws {
        let pane = try openEditor()
        pane.editor.string = "deband=no"
        window.navigate(to: .playback)
        var quits = 0
        window.leaveEditor { quits += 1 }
        XCTAssertEqual(questions.count, 1)
        try XCTUnwrap(answer)(.alertThirdButtonReturn)
        XCTAssertEqual(quits, 0)

        window.navigate(to: .playback)
        window.leaveEditor { quits += 1 }
        try XCTUnwrap(answer)(.alertFirstButtonReturn)
        XCTAssertEqual(applied, ["deband=no"])
        XCTAssertEqual(quits, 1)
        XCTAssertEqual(window.selectedPage, .advanced)
    }

    @MainActor
    func testARefusedEditStaysAndDontSaveDropsIt() throws {
        let pane = try openEditor()
        pane.editor.string = "bad"
        window.navigate(to: .playback)
        try XCTUnwrap(answer)(.alertFirstButtonReturn)
        XCTAssertEqual(applied, ["bad"])
        XCTAssertEqual(window.selectedPage, .advanced)
        XCTAssertEqual(pane.editor.string, "bad")
        XCTAssertFalse(pane.inlineProblem.isHidden)

        window.navigate(to: .playback)
        try XCTUnwrap(answer)(.alertSecondButtonReturn)
        XCTAssertEqual(applied, ["bad"])
        XCTAssertEqual(window.selectedPage, .playback)
        window.navigate(to: .advanced)
        XCTAssertEqual(window.advancedPane?.editor.string, "deband=yes")
    }

    @MainActor
    func testTheSearchKeepsTheEdit() throws {
        let pane = try openEditor()
        pane.editor.string = "bad"
        search("volume")
        XCTAssertNil(pane.window)
        XCTAssertTrue(questions.isEmpty)
        search("")
        XCTAssertTrue(window.advancedPane === pane)
        XCTAssertTrue(pane.window === window)
        XCTAssertEqual(pane.editor.string, "bad")

        // A result on another page asks. A refused edit comes back from behind the results.
        search("volume")
        window.navigate(to: .audio)
        XCTAssertEqual(questions.count, 1)
        try XCTUnwrap(answer)(.alertFirstButtonReturn)
        XCTAssertTrue(pane.window === window)
        XCTAssertEqual(pane.editor.string, "bad")
        XCTAssertTrue(window.searchField.stringValue.isEmpty)
    }

    @MainActor
    func testTheCloseButtonAsksAboutAnUnsavedEdit() throws {
        let pane = try openEditor()
        window.alphaValue = 0
        window.orderFront(nil)
        XCTAssertEqual(window.delegate?.windowShouldClose?(window), true, "nothing was edited")
        pane.editor.string = "deband=no"
        XCTAssertEqual(window.delegate?.windowShouldClose?(window), false)
        try XCTUnwrap(answer)(.alertThirdButtonReturn)
        XCTAssertTrue(window.isVisible)
        XCTAssertEqual(pane.editor.string, "deband=no")

        XCTAssertEqual(window.delegate?.windowShouldClose?(window), false)
        try XCTUnwrap(answer)(.alertSecondButtonReturn)
        XCTAssertFalse(window.isVisible)
        XCTAssertEqual(pane.editor.string, "deband=yes", "the next time it shows the saved text")
        XCTAssertEqual(applied, [])
    }
}
