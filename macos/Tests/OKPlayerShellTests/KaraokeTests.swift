import AppKit
import XCTest
@testable import OKPlayerShell

final class KaraokeTests: XCTestCase {
    static let fixtures: Set<String> = [
        "karaoke/command-cancel.json",
        "karaoke/command-configure.json",
        "karaoke/command-set-mode.json",
        "karaoke/command-start.json",
        "karaoke/enums.json",
        "karaoke/events.json",
        "karaoke/query-karaoke.json",
        "karaoke/query-reply-failed.json",
        "karaoke/query-reply-processing.json",
        "karaoke/query-reply-ready.json",
    ]

    private static let source = MediaSource(kind: .local, location: "/Users/example/Music/Neon Skyline.mp3")

    private func view(_ state: KaraokeState, mode: KaraokeMode = .original, message: String? = nil,
                      detail: String? = nil, progress: Double? = nil, canStart: Bool = false,
                      canCancel: Bool = false, hasLyrics: Bool = false) -> KaraokeSnapshot {
        KaraokeSnapshot(source: Self.source, state: state, mode: mode, message: message, detail: detail,
                        progress: progress, canStart: canStart, canCancel: canCancel, hasLyrics: hasLyrics,
                        hasVocals: false, configured: true, privateSession: false)
    }

    func testGoldenKaraokeProtocolDocumentsRoundTrip() throws {
        let commands: [(String, Command)] = [
            ("karaoke/command-start.json", .karaoke(action: .start)),
            ("karaoke/command-cancel.json", .karaoke(action: .cancel)),
            ("karaoke/command-set-mode.json", .karaoke(action: .setMode(mode: .original))),
            ("karaoke/command-configure.json", .karaoke(action: .configure(
                serviceUrl: "http://127.0.0.1:41235", token: "verify-token"))),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }
        let query = QueryEnvelope(query: .karaoke)
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "karaoke/query-karaoke.json"), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object("karaoke/query-karaoke.json"))

        let replies: [(String, KaraokeSnapshot)] = [
            ("karaoke/query-reply-processing.json", view(.processing, message: "Separating vocals and instruments",
                                                          detail: "Separating stems", progress: 0.4, canCancel: true)),
            ("karaoke/query-reply-ready.json", view(.ready, mode: .instrumental, message: "Karaoke ready",
                                                     hasLyrics: true)),
            ("karaoke/query-reply-failed.json", view(.failed, message: "Karaoke service is unreachable",
                                                      detail: "connection refused", canStart: true)),
        ]
        for (name, snapshot) in replies {
            let reply = QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .karaoke(karaoke: snapshot))
            XCTAssertEqual(try GoldenFixtures.decode(QueryReply.self, name), reply, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(name), name)
        }

        let events = try GoldenFixtures.decode(EventBatch.self, "karaoke/events.json")
        XCTAssertEqual(events.events, [.karaokeChanged])

        let lists = try XCTUnwrap(JSONSerialization.jsonObject(with: GoldenFixtures.data("karaoke/enums.json"))
            as? [String: [String]])
        XCTAssertEqual(lists, [
            "karaoke_state": KaraokeState.allCases.map(\.rawValue),
            "karaoke_mode": KaraokeMode.allCases.map(\.rawValue),
        ])
    }

    func testButtonAndStripFollowTheSessionState() {
        _ = NSApplication.shared
        let controller = KaraokeController()
        let button = TransportOverlay.iconButton("music.mic", "Karaoke")
        controller.button = button
        var reply = view(.idle, canStart: true)
        var sent: [Command] = []
        controller.query = { _ in .karaoke(karaoke: reply) }
        controller.dispatch = { command in sent.append(command); return .applied }

        controller.refresh()
        XCTAssertTrue(button.isEnabled)
        XCTAssertTrue(controller.strip.isHidden, "an idle file shows no strip")
        button.performClick(nil)
        XCTAssertEqual(sent.last, .karaoke(action: .start))

        reply = view(.processing, message: "Separating vocals and instruments", progress: 0.4, canCancel: true)
        controller.refresh()
        XCTAssertFalse(button.isEnabled, "no second start while a job runs")
        XCTAssertFalse(controller.strip.isHidden)
        XCTAssertFalse(controller.strip.progressBar.isHidden)
        XCTAssertEqual(controller.strip.progressBar.doubleValue, 0.4, accuracy: 0.001)
        XCTAssertEqual(controller.strip.actionButton.title, "Cancel")
        controller.strip.actionButton.performClick(nil)
        XCTAssertEqual(sent.last, .karaoke(action: .cancel))

        var opened = 0
        controller.onReadyWithLyrics = { opened += 1 }
        reply = view(.ready, mode: .instrumental, message: "Karaoke ready", hasLyrics: true)
        controller.refresh()
        controller.refresh()
        XCTAssertEqual(opened, 1, "lyrics open once per finished job")
        XCTAssertEqual(button.state, .on)
        XCTAssertFalse(controller.strip.modeControl.isHidden)
        XCTAssertTrue(controller.strip.actionButton.isHidden)
        button.performClick(nil)
        XCTAssertEqual(sent.last, .karaoke(action: .setMode(mode: .original)))

        reply = view(.failed, message: "Karaoke job failed", detail: "worker crashed", canStart: true)
        controller.refresh()
        XCTAssertEqual(controller.strip.titleLabel.stringValue, "Karaoke job failed")
        XCTAssertEqual(controller.strip.detailLabel.stringValue, "worker crashed")
        XCTAssertEqual(controller.strip.actionButton.title, "Try Again")
        XCTAssertTrue(controller.strip.progressBar.isHidden)
    }
}
