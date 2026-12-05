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
        "karaoke/command-save-service.json",
        "karaoke/command-save-service-keep.json",
        "karaoke/command-test-connection.json",
        "karaoke/query-karaoke-service.json",
        "karaoke/query-reply-service-connected.json",
        "karaoke/query-reply-service-not-set-up.json",
        "karaoke/service-enums.json",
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

    func testGoldenKaraokeServiceDocumentsRoundTrip() throws {
        let commands: [(String, Command)] = [
            ("karaoke/command-save-service.json", .karaoke(action: .saveService(
                serviceUrl: "http://127.0.0.1:41235", token: .set(token: "verify-token")))),
            ("karaoke/command-save-service-keep.json", .karaoke(action: .saveService(serviceUrl: "", token: .keep))),
            ("karaoke/command-test-connection.json", .karaoke(action: .testConnection)),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }
        let query = QueryEnvelope(query: .karaokeService)
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "karaoke/query-karaoke-service.json"), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query),
                       try GoldenFixtures.object("karaoke/query-karaoke-service.json"))

        let replies: [(String, KaraokeServiceSnapshot)] = [
            ("karaoke/query-reply-service-connected.json", KaraokeServiceSnapshot(
                serviceUrl: "http://127.0.0.1:41235", hasToken: true, tokenHint: "••••3f9a", connection: .connected,
                auth: .machineBearer, message: "Connected · Service token", detail: nil, canTest: true)),
            ("karaoke/query-reply-service-not-set-up.json", KaraokeServiceSnapshot(
                serviceUrl: nil, hasToken: false, tokenHint: nil, connection: .notSetUp, auth: nil,
                message: "Karaoke service is not set up", detail: "Enter the service URL to turn karaoke on",
                canTest: true)),
        ]
        for (name, snapshot) in replies {
            let reply = QueryReply(schemaVersion: SessionJSON.schemaVersion,
                                   result: .karaokeService(karaokeService: snapshot))
            XCTAssertEqual(try GoldenFixtures.decode(QueryReply.self, name), reply, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(name), name)
        }

        let lists = try XCTUnwrap(JSONSerialization.jsonObject(with: GoldenFixtures.data("karaoke/service-enums.json"))
            as? [String: [String]])
        XCTAssertEqual(lists, [
            "karaoke_connection": KaraokeConnectionState.allCases.map(\.rawValue),
            "karaoke_auth": KaraokeAuthMode.allCases.map(\.rawValue),
        ])
    }

    func testServicePaneProjectsTheSessionViewAndNeverShowsTheToken() {
        _ = NSApplication.shared
        let pane = KaraokeServiceSettingsPane(view: .empty)
        var saved: [(String, KaraokeTokenEdit)] = []
        var tested: [(String, KaraokeTokenEdit)] = []
        pane.onSave = { saved.append(($0, $1)) }
        pane.onTest = { tested.append(($0, $1)) }

        XCTAssertEqual(pane.statusBadgeLabel.stringValue, "Karaoke service is not set up")
        XCTAssertFalse(pane.removeTokenButton.isEnabled)
        XCTAssertEqual(pane.tokenStatusLabel.stringValue, "No token saved")

        pane.urlField.stringValue = "http://svc.example"
        pane.saveButton.performClick(nil)
        XCTAssertEqual(saved.last?.0, "http://svc.example")
        XCTAssertEqual(saved.last?.1, .keep, "an empty secure field keeps the saved token")

        pane.tokenField.stringValue = "a-new-service-token"
        pane.testButton.performClick(nil)
        XCTAssertEqual(tested.last?.1, .set(token: "a-new-service-token"))
        pane.clearTypedToken()
        XCTAssertEqual(pane.tokenField.stringValue, "")

        pane.show(KaraokeServiceSnapshot(serviceUrl: "http://svc.example", hasToken: true, tokenHint: "••••oken",
                                         connection: .testing, auth: nil, message: "Testing the connection…",
                                         detail: nil, canTest: false), problem: nil)
        XCTAssertFalse(pane.testButton.isEnabled)
        XCTAssertFalse(pane.progress.isHidden)

        pane.show(KaraokeServiceSnapshot(serviceUrl: "http://svc.example", hasToken: true, tokenHint: "••••oken",
                                         connection: .connected, auth: .machineBearer,
                                         message: "Connected · Service token", detail: nil, canTest: true), problem: nil)
        XCTAssertEqual(pane.statusBadgeLabel.stringValue, "Connected · Service token")
        XCTAssertEqual(pane.tokenStatusLabel.stringValue, "Token saved: ••••oken")
        XCTAssertTrue(pane.removeTokenButton.isEnabled)
        XCTAssertTrue(pane.detailLabel.isHidden)
        pane.removeTokenButton.performClick(nil)
        XCTAssertEqual(saved.last?.1, .clear)

        pane.show(.empty, problem: "Karaoke service URL must start with http:// or https://")
        XCTAssertFalse(pane.problemLabel.isHidden)
    }
}
