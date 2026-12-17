import AppKit
import XCTest
@testable import OKPlayerShell

final class LyricsStagePracticeTests: XCTestCase {
    private func fixture() throws -> LyricsLookupSnapshot {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-stage.json")
        guard case .lyricsStage(let view) = reply.result else { throw CocoaError(.fileReadCorruptFile) }
        return view
    }

    func testBeforeTheFirstWordLoopTargetsTheVisibleUpcomingLine() throws {
        var view = try fixture()
        view.activeIndex = nil
        view.stage = [LyricsStageCue(atSeconds: 0, lineIndex: nil, word: nil)]
        let panel = LyricsPanelView()
        panel.isHidden = false
        panel.show(view)
        panel.stageButton.performClick(nil)
        let bar = panel.practiceBar
        var sent: [Command] = []
        bar.onCommand = { sent.append($0) }
        bar.choose(try XCTUnwrap(bar.choices(for: bar.loop).items.first))
        XCTAssertEqual(sent, [.lyrics(action: .loopPhrase(generation: 7, firstLine: 0, lineCount: 1, guide: false))])
    }

    func testDuetAndSecondScreenShareOneClockIncludingFastWordsAndClear() throws {
        var view = try fixture()
        view.practice = LyricsPractice(role: .duet, hints: .fade, parts: [.a, .b], pass: 1, guidePercent: 50)
        let panel = LyricsPanelView()
        let audience = LyricsStageView()
        panel.frame = NSRect(x: 0, y: 0, width: 346.5, height: 227.5)
        panel.isHidden = false
        panel.playbackRate = 0.01
        panel.show(view)
        panel.stageButton.performClick(nil)
        panel.stage.mirror = audience
        panel.layoutSubtreeIfNeeded()
        XCTAssertFalse(panel.practiceBar.isHidden)
        XCTAssertFalse(panel.stage.frame.intersects(panel.practiceBar.frame))
        let tools = panel.practiceBar
        let controls = [tools.role, tools.hints, tools.loop, tools.speed, tools.display]
        for (left, right) in zip(controls, controls.dropFirst()) {
            XCTAssertTrue(left.frame.maxX <= right.frame.minX)
        }
        XCTAssertEqual(panel.headerLabel.stringValue, "GUIDE 50%")
        XCTAssertEqual(tools.loop.title, "Stop 1")
        XCTAssertEqual(audience.current.part, .a)
        XCTAssertEqual(audience.upcoming.part, .b)
        XCTAssertEqual(audience.current.title, panel.stage.current.title)
        XCTAssertEqual(audience.current.highlightedRange, NSRange(location: 0, length: 6))
        XCTAssertTrue(audience.transitions.isEmpty)
        let timer = try XCTUnwrap(panel.stage.transitions.first)
        timer.fire()
        XCTAssertEqual(audience.current.highlightedRange, NSRange(location: 7, length: 2))
        XCTAssertEqual(panel.stage.current.highlightedRange, audience.current.highlightedRange)
        panel.clear()
        XCTAssertNil(audience.current.line)
        XCTAssertNil(audience.upcoming.line)
        XCTAssertTrue(tools.isHidden)
    }

    func testMenuBindsToTheRequestedLineAndRejectsStaleTrackAndUnavailableGuide() throws {
        var view = try fixture()
        let bar = LyricsPracticeBar()
        bar.visibleLine = { 1 }
        bar.speeds = { [SpeedChoice(speed: 0.75, label: "0.75×", selected: false)] }
        var sent: [Command] = []
        bar.onCommand = { sent.append($0) }
        bar.show(view, playbackSpeed: 1)
        bar.choose(try XCTUnwrap(bar.choices(for: bar.role).items.dropFirst(2).first))
        bar.choose(try XCTUnwrap(bar.choices(for: bar.hints).items.last))
        let menu = bar.choices(for: bar.loop)
        let unavailable = try XCTUnwrap(menu.items.last)
        XCTAssertFalse(unavailable.isEnabled)
        bar.choose(unavailable)
        bar.choose(try XCTUnwrap(menu.items.first))
        bar.choose(try XCTUnwrap(bar.choices(for: bar.speed).items.first))
        bar.canGuide = { true }
        bar.choose(try XCTUnwrap(bar.choices(for: bar.loop).items.last))
        XCTAssertEqual(sent, [
            .lyrics(action: .practice(generation: 7, role: .a, hints: .words)),
            .lyrics(action: .practice(generation: 7, role: .solo, hints: .fade)),
            .lyrics(action: .loopPhrase(generation: 7, firstLine: 1, lineCount: 1, guide: false)),
            .setSpeed(speed: 0.75),
            .lyrics(action: .loopPhrase(generation: 7, firstLine: 1, lineCount: 2, guide: true)),
        ])
        view.generation += 1
        bar.show(view, playbackSpeed: 0.75)
        bar.choose(try XCTUnwrap(menu.items.first))
        XCTAssertEqual(sent.count, 5)
        XCTAssertEqual(bar.speed.title, "0.75×")
    }

    func testHideStageStopsOnlyOwnedRehearsalAndRestoresOrdinaryLookup() throws {
        var view = try fixture()
        view.practice = LyricsPractice(role: .a, hints: .initials, parts: [.a, .b], pass: 2)
        let controller = LyricsController()
        var sent: [Command] = []
        controller.dispatch = { sent.append($0); return .applied }
        controller.query = { request in
            switch request {
            case .lyricsStage: return .lyricsStage(lyrics: view)
            case .lyricsLookup:
                var ordinary = view
                ordinary.stage = nil
                ordinary.practice = nil
                return .lyricsLookup(lyrics: ordinary)
            default: return nil
            }
        }
        let state = SessionSnapshot(status: .paused, source: view.source, timePos: 1, speed: 0.75)
        controller.sessionChanged(snapshot: state, audioMetadata: AudioMetadata(title: "Song", artist: nil, album: nil),
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertTrue(controller.show())
        let panel = controller.panel
        panel.stageButton.performClick(nil)
        XCTAssertEqual(panel.practiceBar.speed.title, "0.75×")
        panel.stageButton.performClick(nil)
        XCTAssertEqual(sent, [.lyrics(action: .endPhrase(generation: 7))])
        XCTAssertNil(panel.displayed.practice)
        controller.hide()
        XCTAssertEqual(sent.count, 1)
        XCTAssertTrue(controller.show())
        panel.stageButton.performClick(nil)
        controller.hide()
        XCTAssertEqual(sent.count, 2)
        XCTAssertEqual(sent.last, .lyrics(action: .endPhrase(generation: 7)))
    }
}
