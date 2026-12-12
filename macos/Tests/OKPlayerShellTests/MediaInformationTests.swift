import AppKit
import XCTest
@testable import OKPlayerShell

final class MediaInformationTests: XCTestCase {
    static let fixtures = ["media_information/query.json", "media_information/reply.json"]

    func testHeadlinesKeepDuplicateTagsAndPartialMeasurementsInTheirOwnSections() {
        let tag = MediaInfoSheet.Row(label: "Resolution", value: "custom tag", highlight: false)
        let resolution = MediaInfoSheet.Row(label: "Resolution", value: "640 x 360", highlight: false)
        let hdr = MediaInfoSheet.Row(label: "Dynamic Range", value: "HDR", highlight: true)
        let duration = MediaInfoSheet.Row(label: "Duration", value: "00:45", highlight: false)
        let streams = MediaReadings([
            .init(title: "Tags", rows: [tag, tag]),
            .init(title: "File", rows: [duration]),
            .init(title: "Video", rows: [resolution, hdr]),
        ], tab: .streams)
        XCTAssertEqual(streams.headline, [resolution, duration])
        XCTAssertEqual(streams.details, [.init(title: "Tags", rows: [tag, tag]),
                                          .init(title: "Video", rows: [hdr])])

        let dropped = MediaInfoSheet.Row(label: "Dropped Frames", value: "0", highlight: false)
        let stats = MediaReadings([.init(title: "Live · Performance", rows: [dropped])], tab: .stats)
        XCTAssertEqual(stats.headline, [dropped])
        XCTAssertTrue(stats.details.isEmpty)
        XCTAssertTrue(MediaReadings([], tab: .stats).headline.isEmpty)
    }

    func testSharedMediaInformationDocuments() throws {
        let query = QueryEnvelope(query: .mediaInformation(appBuild: "1.4.0 (abc1234)", platform: "macOS / libmpv"))
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, Self.fixtures[0]), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object(Self.fixtures[0]))

        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[1])
        guard case .mediaInformation(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected a ready Media Information reply")
        }
        XCTAssertEqual(generation, 4)
        XCTAssertEqual(status, .paused)
        XCTAssertEqual(info.title, "Example")
        XCTAssertEqual(info.path, "/media/example.mkv")
        XCTAssertEqual(info.streams.first?.rows.first?.value, "Matroska / WebM")
        let video = try XCTUnwrap(info.streams.first { $0.title == "Video" })
        XCTAssertEqual(video.rows.first { $0.label == "Pixel Format" }?.value, "p010")
        XCTAssertEqual(video.rows.first?.highlight, false)
        let audio = try XCTUnwrap(info.trackGroups.first)
        XCTAssertEqual(audio.kind, .audio)
        XCTAssertEqual(audio.title, "Audio · 1 track")
        XCTAssertEqual(audio.tracks.first?.idLabel, "#0:1")
        XCTAssertEqual(audio.tracks.first?.badge, "DEFAULT")
        XCTAssertNil(info.streamsEmpty)
        XCTAssertEqual(info.stats.map(\.title), ["Live · Performance", "Display · Output"])
        XCTAssertEqual(info.stats.last?.rows.first?.value, "1.0 s")
        XCTAssertTrue(info.clipboardText.contains("Path: /media/example.mkv"))
        XCTAssertTrue(info.clipboardText.contains("Title: Example"))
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
    func testLongMediaTitleSharesTheHeaderWithTheTabsAtMinimumSize() throws {
        _ = NSApplication.shared
        let title = String(repeating: "Chapter title ", count: 16)
        let info = MediaInfoSheet(title: title, path: nil, streams: [], trackGroups: [], streamsEmpty: nil,
                                  stats: [], statsEmpty: nil, clipboardText: title)
        let panel = MediaInformationPanel { .init(generation: 1, status: .paused, information: info) }
        defer { panel.close() }
        panel.refresh()
        panel.setContentSize(panel.contentMinSize)
        let root = try XCTUnwrap(panel.contentView)
        root.layoutSubtreeIfNeeded()

        func titleField(in view: NSView) -> NSTextField? {
            if let field = view as? NSTextField, field.stringValue == title { return field }
            return view.subviews.lazy.compactMap { titleField(in: $0) }.first
        }
        let label = try XCTUnwrap(titleField(in: root))
        let source = label.convert(label.bounds, to: root)
        let tabs = panel.tabs.convert(panel.tabs.bounds, to: root)
        XCTAssertEqual(source.midY, tabs.midY, accuracy: 2)
        XCTAssertGreaterThan(source.width, 100)
        XCTAssertLessThan(source.maxX, tabs.minX)
        XCTAssertTrue(root.bounds.contains(tabs))
        XCTAssertEqual(label.toolTip, title)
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
        XCTAssertEqual(panel.selectedTab, .streams)
        XCTAssertTrue(panel.copyButton.isEnabled)
        XCTAssertEqual(panel.pathLabel.stringValue, "/media/example.mkv")
        panel.tabs.selectedSegment = MediaInformationTab.stats.rawValue
        let action = try XCTUnwrap(panel.tabs.action)
        XCTAssertTrue(NSApp.sendAction(action, to: panel.tabs.target, from: panel.tabs))
        XCTAssertEqual(panel.selectedTab, .stats)

        next = MediaInformationPresentation(generation: generation + 1, status: .opening, information: nil)
        panel.refresh()
        XCTAssertEqual(panel.presentation, next)
        XCTAssertFalse(panel.copyButton.isEnabled)
        XCTAssertEqual(panel.pathLabel.stringValue, "")
        XCTAssertEqual(panel.selectedTab, .stats)
    }
}
