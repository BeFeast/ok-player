import AppKit
import XCTest
@testable import OKPlayerShell

final class VideoSettingsTests: XCTestCase {
    static let fixtures: Set<String> = [
        "video/command-set-hardware-decode.json", "video/command-set-picture-adjustment.json",
        "video/query-video-settings.json", "video/query-reply-video-settings.json", "video/events-video-settings.json",
    ]

    private func videoSettings() throws -> VideoSettingsView {
        let reply = try GoldenFixtures.decode(QueryReply.self, "video/query-reply-video-settings.json")
        guard case .videoSettings(let settings) = reply.result else { throw VerificationFixtureError.wrongResult }
        return settings
    }

    private enum VerificationFixtureError: Error { case wrongResult }

    func testVideoSettingsWireDocumentsRoundTrip() throws {
        let commands: [String: Command] = [
            "video/command-set-hardware-decode.json": .videoSettings(edit: .setHardwareDecode(enabled: false)),
            "video/command-set-picture-adjustment.json": .videoSettings(edit: .setPictureAdjustment(adjustment: .gamma, value: 24)),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name))
        }
        let query = "video/query-video-settings.json"
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, query).query, .videoSettings)
        XCTAssertEqual(try GoldenFixtures.encodedObject(QueryEnvelope(query: .videoSettings)), try GoldenFixtures.object(query))

        let name = "video/query-reply-video-settings.json"
        let reply = try GoldenFixtures.decode(QueryReply.self, name)
        XCTAssertEqual(try videoSettings().adjustments[.gamma], 24)
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(name))

        let event = try GoldenFixtures.decode(EventBatch.self, "video/events-video-settings.json")
        XCTAssertEqual(event.events, [.videoSettingsChanged])
    }

    func testPictureControlsProjectReadbackAndSendScopedEdits() throws {
        _ = NSApplication.shared
        let pane = PictureSettingsPane()
        pane.show(try videoSettings(), problem: nil)
        XCTAssertEqual(pane.hardwareSwitch.state, .on)
        XCTAssertTrue(pane.decoderLabel.stringValue.contains("Effective: Software"))
        XCTAssertTrue(pane.hdrLabel.stringValue.contains("Source: SDR (BT.709)"))

        var edits: [VideoSettingsEdit] = []
        pane.onEdit = { edits.append($0) }
        let gamma = try XCTUnwrap(pane.adjustmentRows[.gamma])
        XCTAssertEqual(gamma.slider.doubleValue, 24)
        XCTAssertEqual(gamma.slider.minValue, -100)
        XCTAssertEqual(gamma.slider.maxValue, 100)
        gamma.reset.performClick(nil)

        let brightness = try XCTUnwrap(pane.adjustmentRows[.brightness])
        brightness.slider.doubleValue = -17
        XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(brightness.slider.action),
                                       to: brightness.slider.target, from: brightness.slider))
        XCTAssertEqual(edits, [.setPictureAdjustment(adjustment: .gamma, value: 0),
                               .setPictureAdjustment(adjustment: .brightness, value: -17)])

        pane.show(nil, problem: "Session unavailable")
        XCTAssertTrue(pane.hardwareSwitch.isEnabled == false && brightness.slider.isEnabled == false)
        XCTAssertFalse(pane.geometryButton.isEnabled)
        XCTAssertFalse(pane.problemLabel.isHidden)
    }

    func testGeometryMenuUsesRegistryAvailabilityAndCheckedMarks() throws {
        _ = NSApplication.shared
        let pane = PictureSettingsPane()
        pane.geometryCommands = {
            [
                RegistryCommand(id: "aspect-auto", group: .viewWindow, menu: .video, label: "Aspect ratio: Auto",
                                available: true, enabled: true, checked: true, shortcut: nil),
                RegistryCommand(id: "pan-right", group: .viewWindow, menu: .video, label: "Pan right",
                                available: true, enabled: false, checked: false, shortcut: nil),
                RegistryCommand(id: "unknown", group: .viewWindow, menu: .video, label: "Unavailable",
                                available: false, enabled: false, checked: false, shortcut: nil),
            ]
        }
        let menu = pane.makeGeometryMenu()
        XCTAssertEqual(menu.items.count, 2)
        XCTAssertEqual(menu.items.first?.state, .on)
        XCTAssertEqual(menu.items.last?.isEnabled, false)
        var invoked: String?
        pane.onGeometryCommand = { invoked = $0 }
        menu.performActionForItem(at: 0)
        XCTAssertEqual(invoked, "aspect-auto")
    }
}
