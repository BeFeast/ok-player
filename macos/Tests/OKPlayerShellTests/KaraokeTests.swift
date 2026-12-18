import AppKit
import XCTest
@testable import OKPlayerShell

final class KaraokeTests: XCTestCase {
    static let fixtures: Set<String> = [
        "karaoke/command-cancel.json",
        "karaoke/command-configure.json",
        "karaoke/command-set-mode.json",
        "karaoke/command-start.json",
        "karaoke/command-open.json",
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
        "karaoke/command-set-vocal-level.json",
        "karaoke/query-reply-blend.json",
        "karaoke/query-reply-no-vocals.json",
    ]

    private static let source = MediaSource(kind: .local, location: "/Users/example/Music/Neon Skyline.mp3")

    private func view(_ state: KaraokeState, mode: KaraokeMode = .original, message: String? = nil,
                      detail: String? = nil, progress: Double? = nil, canStart: Bool = false,
                      canCancel: Bool = false, hasLyrics: Bool = false, hasVocals: Bool = false,
                      vocalLevel: Int = 0, canBlend: Bool = false, blendNote: String? = nil,
                      audioGraph: String? = nil) -> KaraokeSnapshot {
        KaraokeSnapshot(source: Self.source, state: state, mode: mode, message: message, detail: detail,
                        progress: progress, canStart: canStart, canCancel: canCancel, hasLyrics: hasLyrics,
                        hasVocals: hasVocals, configured: true, privateSession: false, vocalLevel: vocalLevel,
                        canBlend: canBlend, blendNote: blendNote, audioGraph: audioGraph)
    }

    private static let mix50 =
        "[aid3]volume=0.50[vocals];[aid2][vocals]amix=inputs=2:normalize=0:duration=first[ao]"

    func testGoldenKaraokeProtocolDocumentsRoundTrip() throws {
        let commands: [(String, Command)] = [
            ("karaoke/command-start.json", .karaoke(action: .start)),
            ("karaoke/command-cancel.json", .karaoke(action: .cancel)),
            ("karaoke/command-set-mode.json", .karaoke(action: .setMode(mode: .original))),
            ("karaoke/command-configure.json", .karaoke(action: .configure(
                serviceUrl: "http://127.0.0.1:41235", token: "verify-token"))),
            ("karaoke/command-set-vocal-level.json", .karaoke(action: .setVocalLevel(level: 50))),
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
            ("karaoke/query-reply-blend.json", view(.ready, mode: .instrumental, message: "Karaoke ready",
                                                     hasLyrics: true, hasVocals: true, vocalLevel: 50,
                                                     canBlend: true, audioGraph: Self.mix50)),
            ("karaoke/query-reply-no-vocals.json", view(.ready, mode: .instrumental, message: "Karaoke ready",
                                                         hasLyrics: true, vocalLevel: 50,
                                                         blendNote: "No vocals stem for this track · vocal blend is off")),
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

    func testCompactKaraokeFitsTheStageAndAlignsTheModeAndBlendControls() {
        _ = NSApplication.shared
        let strip = KaraokeStripView()
        strip.show(view(.processing, message: "Separating vocals and instruments", detail: "Separating stems",
                        progress: 0.4, canCancel: true))
        strip.frame = NSRect(x: 0, y: 0, width: 280, height: strip.preferredHeight)
        strip.layoutSubtreeIfNeeded()
        XCTAssertGreaterThanOrEqual(strip.titleLabel.frame.width, strip.titleLabel.intrinsicContentSize.width)
        XCTAssertFalse(strip.titleLabel.frame.intersects(strip.actionButton.frame))
        XCTAssertLessThan(strip.progressBar.frame.maxX, strip.actionButton.frame.minX)
        XCTAssertLessThan(strip.progressBar.frame.maxY, strip.detailLabel.frame.minY)
        XCTAssertTrue(strip.bounds.contains(strip.actionButton.frame))
        var cancelled = false
        strip.onCancel = { cancelled = true }
        strip.actionButton.performClick(nil)
        XCTAssertTrue(cancelled)

        strip.show(view(.ready, mode: .instrumental, message: "Karaoke ready", hasLyrics: true,
                        hasVocals: true, vocalLevel: 50, canBlend: true))
        strip.setFrameSize(NSSize(width: 280, height: strip.preferredHeight))
        strip.layoutSubtreeIfNeeded()
        XCTAssertEqual(strip.titleLabel.frame.midY, strip.modeControl.frame.midY, accuracy: 1)
        XCTAssertLessThan(strip.titleLabel.frame.maxX, strip.modeControl.frame.minX)
        XCTAssertTrue(strip.bounds.contains(strip.modeControl.frame))
        XCTAssertLessThan(strip.modeControl.frame.maxY, strip.vocalSlider.frame.minY)
        XCTAssertLessThan(strip.vocalLabel.frame.maxX, strip.vocalSlider.frame.minX)
        XCTAssertLessThan(strip.vocalSlider.frame.maxX, strip.vocalValueLabel.frame.minX)
        XCTAssertEqual(strip.vocalSlider.frame.midY, strip.vocalValueLabel.frame.midY, accuracy: 1)
    }

    func testVocalControlsRemainSeparateFromTransportAndLyricsAtMinimumMusicSize() throws {
        _ = NSApplication.shared
        let music = MusicView()
        let strip = KaraokeStripView()
        music.frame = CGRect(origin: .zero, size: MusicView.minimumSize)
        music.karaokeStrip = strip
        music.isHidden = false
        music.lyricsShown = true
        music.show(title: "Song", detail: "Artist", hasVideo: false)
        let transport = try XCTUnwrap(music.play.superview)
        for snapshot in [
            view(.ready, mode: .instrumental, message: "Karaoke ready", hasLyrics: true,
                 hasVocals: true, vocalLevel: 50, canBlend: true),
            view(.ready, mode: .original, message: "Karaoke ready · instrumental only",
                 detail: "The service found no lyrics for this track",
                 blendNote: "Vocal blend is not available in this build of the player"),
        ] {
            strip.show(snapshot)
            music.needsLayout = true
            music.layoutSubtreeIfNeeded()
            XCTAssertTrue(music.bounds.contains(strip.frame))
            XCTAssertLessThan(music.detail.frame.maxY, strip.frame.minY)
            XCTAssertLessThan(strip.frame.maxY, transport.frame.minY)
            XCTAssertLessThan(transport.frame.maxY, music.lyricsHost.frame.minY)
            XCTAssertGreaterThanOrEqual(music.lyricsHost.frame.height, 150)
            let controls = strip.subviews.filter { !$0.isHidden }
            for (index, control) in controls.enumerated() {
                XCTAssertTrue(strip.bounds.contains(control.frame))
                for other in controls.dropFirst(index + 1) {
                    XCTAssertFalse(control.frame.intersects(other.frame))
                }
            }
            XCTAssertEqual(strip.vocalSlider.isHidden, !snapshot.canBlend)
            if snapshot.canBlend {
                XCTAssertFalse(strip.vocalSlider.isContinuous)
                XCTAssertGreaterThanOrEqual(strip.vocalSlider.frame.height, 22)
            } else {
                XCTAssertEqual(strip.blendNoteLabel.maximumNumberOfLines, 2)
                XCTAssertLessThan(strip.modeControl.frame.maxY, strip.blendNoteLabel.frame.minY)
            }
        }
    }

    func testVocalLevelRowFollowsTheSessionState() {
        _ = NSApplication.shared
        let controller = KaraokeController()
        var reply = view(.processing, message: "Separating vocals and instruments", progress: 0.4, canCancel: true)
        var sent: [Command] = []
        controller.query = { _ in .karaoke(karaoke: reply) }
        controller.dispatch = { command in sent.append(command); return .applied }
        let strip = controller.strip
        var reflows = 0
        controller.onStripVisibilityChange = { reflows += 1 }

        controller.refresh()
        XCTAssertTrue(strip.vocalSlider.isHidden, "no level row while a job runs")
        XCTAssertEqual(strip.preferredHeight, KaraokeStripView.height)

        reflows = 0
        reply = view(.ready, mode: .instrumental, message: "Karaoke ready", hasLyrics: true, hasVocals: true,
                     vocalLevel: 0, canBlend: true)
        controller.refresh()
        XCTAssertEqual(reflows, 1, "the taller ready strip reflows the music layout")
        XCTAssertEqual(strip.preferredHeight, KaraokeStripView.height + KaraokeStripView.blendRowHeight)
        XCTAssertFalse(strip.vocalSlider.isHidden)
        XCTAssertTrue(strip.vocalSlider.isEnabled)
        XCTAssertTrue(strip.blendNoteLabel.isHidden)
        XCTAssertEqual(strip.vocalValueLabel.stringValue, "0%")
        XCTAssertFalse(strip.vocalSlider.isContinuous, "one engine graph rebuild per gesture")

        strip.vocalSlider.doubleValue = 48.7
        _ = strip.vocalSlider.sendAction(strip.vocalSlider.action, to: strip.vocalSlider.target)
        XCTAssertEqual(sent.last, .karaoke(action: .setVocalLevel(level: 50)))

        reply = view(.ready, mode: .original, message: "Karaoke ready", hasLyrics: true, hasVocals: true,
                     vocalLevel: 50, canBlend: false, audioGraph: "[aid1]anull[ao]")
        controller.refresh()
        XCTAssertFalse(strip.vocalSlider.isEnabled, "the level only acts on the instrumental")
        XCTAssertEqual(strip.vocalSlider.integerValue, 50)
        XCTAssertEqual(strip.vocalValueLabel.stringValue, "50%")

        reply = view(.ready, mode: .instrumental, message: "Karaoke ready", hasLyrics: true, vocalLevel: 50,
                     blendNote: "No vocals stem for this track · vocal blend is off")
        controller.refresh()
        XCTAssertTrue(strip.vocalSlider.isHidden)
        XCTAssertFalse(strip.blendNoteLabel.isHidden)
        XCTAssertEqual(strip.blendNoteLabel.stringValue, "No vocals stem for this track · vocal blend is off")

        reply = view(.ready, mode: .instrumental, message: "Karaoke ready", hasLyrics: true, hasVocals: true,
                     vocalLevel: 50, blendNote: "Vocal blend is not available in this build of the player")
        controller.refresh()
        XCTAssertTrue(strip.vocalSlider.isHidden, "an engine that cannot mix shows why instead of a slider")
        XCTAssertEqual(strip.blendNoteLabel.stringValue, "Vocal blend is not available in this build of the player")

        controller.allowsBlend = false
        let count = sent.count
        XCTAssertNil(controller.setVocalLevel(30))
        XCTAssertEqual(sent.count, count, "the negative control sends nothing")
    }

    func testGoldenKaraokeServiceDocumentsRoundTrip() throws {
        let commands: [(String, Command)] = [
            ("karaoke/command-save-service.json", .karaoke(action: .saveService(
                serviceUrl: "http://127.0.0.1:41235", token: .set(token: "verify-token")))),
            ("karaoke/command-save-service-keep.json", .karaoke(action: .saveService(serviceUrl: "", token: .keep))),
            ("karaoke/command-test-connection.json", .karaoke(action: .testConnection)),
            ("karaoke/command-open.json", .karaoke(action: .open(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Karaoke Fixture.mp3"),
                resumeFrom: 42))),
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
