import AppKit
import XCTest
@testable import OKPlayerShell

final class MediaInformationTests: XCTestCase {
    static let fixtures = ["media_information/query.json", "media_information/reply.json"]

    func testSharedMediaInformationDocuments() throws {
        let query = QueryEnvelope(query: .mediaInformation)
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, Self.fixtures[0]), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object(Self.fixtures[0]))

        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[1])
        guard case .mediaInformation(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected a ready Media Information reply")
        }
        XCTAssertEqual(generation, 4)
        XCTAssertEqual(status, .paused)
        XCTAssertEqual(info.summary.first?.rows.first?.value, "Matroska / WebM")
        XCTAssertEqual(info.streams.first?.rows.first?.value, "640 x 360")
        let video = try XCTUnwrap(info.streams.first { $0.title == "Video" })
        XCTAssertEqual(video.rows.first { $0.label == "Pixel Format" }?.value, "p010")
        XCTAssertEqual(video.rows.first { $0.label == "Decoder Surface" }?.value, "VideoToolbox")
        XCTAssertEqual(info.tracks.first?.kind, .audio)
        XCTAssertEqual(info.statistics.first?.rows.first?.value, "1.0 s")
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(Self.fixtures[1]))
    }

    func testHostedMediaInformationScenarioAndNegativeControlParseThroughCLI() throws {
        let scenario = GoldenFixtures.directory.deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("macos/verification/media-information.json")
        let args = [
            "--verify-scenario=\(scenario.path)", "--verify-fixture=media-information.mkv",
            "--verify-output=evidence", "--verify-profile=profile", "--verify-appearance=light",
        ]
        let normal = try XCTUnwrap(VerificationOptions(arguments: args))
        let negative = try XCTUnwrap(VerificationOptions(arguments: args + ["--verify-negative-control"]))
        XCTAssertEqual(normal.control, "none")
        XCTAssertEqual(negative.control, "media_information_source_refresh_disabled")
        let spec = try negative.readScenario()
        XCTAssertEqual(spec.id, negative.scenarioID)
        XCTAssertTrue(spec.steps.contains { $0.action == .mediaInformationSwitch })
    }

    @MainActor
    func testPanelDrivesNativeControlsAndClearsItsCopyActionOnReplacement() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[1])
        guard case .mediaInformation(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected a ready Media Information reply")
        }

        var next = MediaInformationPresentation(generation: generation, status: status, information: info)
        let panel = MediaInformationPanel { next }
        defer { panel.close() }
        panel.refresh()
        XCTAssertEqual(panel.selectedTab, .summary)
        XCTAssertTrue(panel.copyButton.isEnabled)
        panel.tabs.selectedSegment = MediaInformationTab.statistics.rawValue
        let action = try XCTUnwrap(panel.tabs.action)
        XCTAssertTrue(NSApp.sendAction(action, to: panel.tabs.target, from: panel.tabs))
        XCTAssertEqual(panel.selectedTab, .statistics)

        next = MediaInformationPresentation(generation: generation + 1, status: .opening, information: nil)
        panel.refresh()
        XCTAssertEqual(panel.presentation, next)
        XCTAssertFalse(panel.copyButton.isEnabled)
        XCTAssertEqual(panel.selectedTab, .statistics)
    }
}
