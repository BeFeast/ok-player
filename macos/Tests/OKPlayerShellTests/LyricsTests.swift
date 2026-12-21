import AppKit
import XCTest
@testable import OKPlayerShell

final class LyricsTests: XCTestCase {
    static let fixtures: [String] = [
        "lyrics/command-cancel.json",
        "lyrics/command-configure.json",
        "lyrics/command-lookup.json",
        "lyrics/command-practice.json",
        "lyrics/command-loop-phrase.json",
        "lyrics/command-end-phrase.json",
        "lyrics/enums.json",
        "lyrics/events.json",
        "lyrics/lookup-enums.json",
        "lyrics/query-lyrics-at.json",
        "lyrics/query-lyrics-lookup-at.json",
        "lyrics/query-lyrics-lookup.json",
        "lyrics/query-lyrics-stage-at.json",
        "lyrics/query-lyrics-stage.json",
        "lyrics/query-lyrics.json",
        "lyrics/query-reply-invalid.json",
        "lyrics/query-reply-lookup-error.json",
        "lyrics/query-reply-lookup-instrumental.json",
        "lyrics/query-reply-lookup-loading.json",
        "lyrics/query-reply-lookup-not-found.json",
        "lyrics/query-reply-stage.json",
        "lyrics/query-reply-lookup-synced.json",
        "lyrics/query-reply-missing.json",
        "lyrics/query-reply-plain.json",
        "lyrics/query-reply-synced.json",
    ]

    func testGoldenLyricsProtocolDocumentsRoundTrip() throws {
        let commands: [(String, Command)] = [
            ("lyrics/command-lookup.json", .lyrics(action: .lookup)),
            ("lyrics/command-practice.json", .lyrics(action: .practice(generation: 7, role: .a, hints: .fade))),
            ("lyrics/command-loop-phrase.json", .lyrics(action: .loopPhrase(
                generation: 7, firstLine: 1, lineCount: 2, guide: true))),
            ("lyrics/command-end-phrase.json", .lyrics(action: .endPhrase(generation: 7))),
            ("lyrics/command-cancel.json", .lyrics(action: .cancel)),
            ("lyrics/command-configure.json", .lyrics(action: .configure(
                baseUrl: "http://127.0.0.1:41234", timeoutMs: 1500))),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }

        let queries: [(String, Query)] = [
            ("lyrics/query-lyrics.json", .lyrics(at: nil)),
            ("lyrics/query-lyrics-at.json", .lyrics(at: 17.5)),
            ("lyrics/query-lyrics-lookup.json", .lyricsLookup(at: nil)),
            ("lyrics/query-lyrics-lookup-at.json", .lyricsLookup(at: 13.5)),
            ("lyrics/query-lyrics-stage.json", .lyricsStage(at: nil)),
            ("lyrics/query-lyrics-stage-at.json", .lyricsStage(at: 13.5)),
        ]
        for (name, query) in queries {
            let envelope = QueryEnvelope(query: query)
            XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }

        let synced = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-synced.json")
        XCTAssertEqual(synced, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyrics(
            lyrics: LyricsSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Neon Skyline.mp3"),
                generation: 2, header: "LYRICS", state: .synced, message: nil,
                lines: [
                    LyricsLineView(timeSeconds: 0.0, text: "City lights blur into the rain", isGap: false),
                    LyricsLineView(timeSeconds: 5.4, text: "♪", isGap: true),
                    LyricsLineView(timeSeconds: 16.8, text: "A neon skyline out of sight", isGap: false),
                ],
                activeIndex: 2))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(synced), try GoldenFixtures.object("lyrics/query-reply-synced.json"))

        let plain = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-plain.json")
        XCTAssertEqual(plain, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyrics(
            lyrics: LyricsSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Plain Song.flac"),
                generation: 3, header: "LYRICS · NOT SYNCED", state: .plain, message: nil,
                lines: [
                    LyricsLineView(timeSeconds: 0.0, text: "Wander down the boulevard", isGap: false),
                    LyricsLineView(timeSeconds: 0.0, text: "Counting every falling star", isGap: false),
                ],
                activeIndex: nil))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(plain), try GoldenFixtures.object("lyrics/query-reply-plain.json"))

        let missing = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-missing.json")
        XCTAssertEqual(missing, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyrics(
            lyrics: LyricsSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Instrumental.mp3"),
                generation: 4, header: "LYRICS", state: .missing, message: "No lyrics found for this track",
                lines: [], activeIndex: nil))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(missing), try GoldenFixtures.object("lyrics/query-reply-missing.json"))

        let invalid = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-invalid.json")
        XCTAssertEqual(invalid, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyrics(
            lyrics: LyricsSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Corrupt.mp3"),
                generation: 5, header: "LYRICS", state: .invalid, message: "Local lyrics file could not be read",
                lines: [], activeIndex: nil))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(invalid), try GoldenFixtures.object("lyrics/query-reply-invalid.json"))

        let lookupLoading = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-lookup-loading.json")
        XCTAssertEqual(lookupLoading, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyricsLookup(
            lyrics: LyricsLookupSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Slow Signal.mp3"),
                generation: 6, header: "LYRICS", state: .loading, origin: .none,
                message: "Searching LRCLIB for lyrics…",
                detail: "Matching track metadata against LRCLIB.",
                lines: [], activeIndex: nil, lookupInFlight: true,
                canLookupOnline: false, privateSession: false))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(lookupLoading), try GoldenFixtures.object("lyrics/query-reply-lookup-loading.json"))

        let lookupSynced = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-lookup-synced.json")
        XCTAssertEqual(lookupSynced, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyricsLookup(
            lyrics: LyricsLookupSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Midnight Echo.mp3"),
                generation: 7, header: "LYRICS", state: .synced, origin: .lrclibExact,
                message: nil, detail: nil,
                lines: [
                    LyricsLineView(timeSeconds: 0.5, text: "Echoes across the midnight sky", isGap: false),
                    LyricsLineView(timeSeconds: 4.0, text: "♪", isGap: true),
                ],
                activeIndex: 0, lookupInFlight: false,
                canLookupOnline: false, privateSession: false))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(lookupSynced), try GoldenFixtures.object("lyrics/query-reply-lookup-synced.json"))

        let stage = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-stage.json")
        XCTAssertEqual(try GoldenFixtures.encodedObject(stage), try GoldenFixtures.object("lyrics/query-reply-stage.json"))

        let lookupInstrumental = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-lookup-instrumental.json")
        XCTAssertEqual(lookupInstrumental, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyricsLookup(
            lyrics: LyricsLookupSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Glass Horizon.mp3"),
                generation: 8, header: "LYRICS", state: .instrumental, origin: .lrclibExact,
                message: "Instrumental track",
                detail: "LRCLIB marks this track as instrumental.",
                lines: [], activeIndex: nil, lookupInFlight: false,
                canLookupOnline: false, privateSession: false))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(lookupInstrumental), try GoldenFixtures.object("lyrics/query-reply-lookup-instrumental.json"))

        let lookupNotFound = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-lookup-not-found.json")
        XCTAssertEqual(lookupNotFound, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyricsLookup(
            lyrics: LyricsLookupSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Lost Transmission.mp3"),
                generation: 9, header: "LYRICS", state: .notFound, origin: .none,
                message: "No lyrics found on LRCLIB",
                detail: "No matching lyrics were returned for this track's metadata.",
                lines: [], activeIndex: nil, lookupInFlight: false,
                canLookupOnline: true, privateSession: false))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(lookupNotFound), try GoldenFixtures.object("lyrics/query-reply-lookup-not-found.json"))

        let lookupError = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-lookup-error.json")
        XCTAssertEqual(lookupError, QueryReply(schemaVersion: SessionJSON.schemaVersion, result: .lyricsLookup(
            lyrics: LyricsLookupSnapshot(
                source: MediaSource(kind: .local, location: "/Users/example/Music/Stalled Relay.mp3"),
                generation: 10, header: "LYRICS", state: .error, origin: .none,
                message: "Lyrics lookup timed out",
                detail: "LRCLIB did not respond in time. Try again.",
                lines: [], activeIndex: nil, lookupInFlight: false,
                canLookupOnline: true, privateSession: false))))
        XCTAssertEqual(try GoldenFixtures.encodedObject(lookupError), try GoldenFixtures.object("lyrics/query-reply-lookup-error.json"))

        let events = try GoldenFixtures.decode(EventBatch.self, "lyrics/events.json")
        XCTAssertEqual(events.events, [.lyricsChanged])
        let store = SessionStore()
        store.apply(events)
        XCTAssertEqual(store.snapshot, SessionSnapshot())

        let lists = try XCTUnwrap(JSONSerialization.jsonObject(with: GoldenFixtures.data("lyrics/enums.json")) as? [String: [String]])
        XCTAssertEqual(lists, ["lyrics_state": LyricsState.allCases.map(\.rawValue)])

        let lookupLists = try XCTUnwrap(JSONSerialization.jsonObject(with: GoldenFixtures.data("lyrics/lookup-enums.json")) as? [String: [String]])
        XCTAssertEqual(lookupLists, [
            "lyrics_lookup_state": LyricsLookupState.allCases.map(\.rawValue),
            "lyrics_source_kind": LyricsSourceKind.allCases.map(\.rawValue),
        ])
    }

    func testStageHighlightsExactRepeatedWordsAndSeeksBothLines() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-stage.json")
        guard case .lyricsStage(let view) = reply.result else { return XCTFail("expected lyrics") }
        let panel = LyricsPanelView()
        panel.frame = NSRect(x: 0, y: 0, width: 346, height: 240)
        panel.isHidden = false
        panel.playbackRate = 0.01 // Drive the scheduled boundaries manually.
        var seeks: [Double] = []
        panel.onSeek = { seeks.append($0) }
        panel.show(view)
        XCTAssertFalse(panel.stageButton.isHidden)
        XCTAssertEqual(panel.stageButton.keyEquivalentModifierMask, [.command, .option])
        panel.stageButton.performClick(nil)
        panel.layoutSubtreeIfNeeded()
        let stage = panel.stage
        XCTAssertTrue(panel.scrollView.isHidden)
        XCTAssertFalse(stage.isHidden)
        XCTAssertEqual(stage.current.title, "🎤שלום go go")
        XCTAssertEqual(stage.current.highlightedRange, NSRange(location: 0, length: 6))
        XCTAssertEqual(stage.upcoming.title, "Again")
        XCTAssertEqual(stage.upcoming.accessibilityHelp(), "Jump to next line")
        XCTAssertFalse(stage.current.frame.intersects(stage.upcoming.frame))
        let timers = stage.transitions
        guard timers.count == 3 else { return XCTFail("missing fast word transitions") }
        timers[0].fire()
        XCTAssertEqual(stage.current.highlightedRange, NSRange(location: 7, length: 2))
        timers[1].fire()
        XCTAssertEqual(stage.current.highlightedRange, NSRange(location: 10, length: 2))
        timers[2].fire()
        XCTAssertNil(stage.current.highlightedRange, "final sung-end tag")
        stage.current.performClick(nil)
        stage.upcoming.performClick(nil)
        XCTAssertEqual(seeks, [1.0, 3.0])
        panel.show(view)
        XCTAssertEqual(stage.current.highlightedRange, NSRange(location: 0, length: 6))
        panel.stageButton.performClick(nil)
        XCTAssertTrue(stage.isHidden)
        XCTAssertTrue(stage.transitions.isEmpty)
        XCTAssertFalse(panel.scrollView.isHidden)
    }

    func testStageCancelsOnPauseBufferHideAndPlainTrackSwitch() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "lyrics/query-reply-stage.json")
        guard case .lyricsStage(var view) = reply.result else { return XCTFail("expected lyrics") }
        let controller = LyricsController()
        var requests: [Query] = []
        controller.query = { request in
            requests.append(request)
            switch request {
            case .lyricsStage: return .lyricsStage(lyrics: view)
            case .lyricsLookup:
                var lookup = view
                lookup.stage = nil
                return .lyricsLookup(lyrics: lookup)
            default: return nil
            }
        }
        let audio = AudioMetadata(title: "Test", artist: nil, album: nil)
        var snapshot = SessionSnapshot(status: .playing, source: view.source, timePos: 1, speed: 0.01)
        func publish(_ change: SnapshotChange) {
            snapshot.apply(change)
            controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                      batch: EventBatch(schemaVersion: 1, events: [.snapshotChanged(changes: [change])]))
        }
        publish(.timePos(value: 1))
        XCTAssertTrue(controller.show())
        let panel = controller.panel
        XCTAssertEqual(requests.last, .lyricsLookup(at: nil))
        XCTAssertNil(panel.displayed.stage)
        panel.stageButton.performClick(nil)
        XCTAssertEqual(requests.last, .lyricsStage(at: nil))
        let first = try XCTUnwrap(panel.stage.transitions.first)
        publish(.status(value: .paused))
        XCTAssertFalse(first.isValid)
        XCTAssertTrue(panel.stage.transitions.isEmpty)
        panel.stageButton.performClick(nil)
        XCTAssertEqual(requests.last, .lyricsLookup(at: nil))
        XCTAssertNil(panel.displayed.stage)
        panel.stageButton.performClick(nil)
        XCTAssertEqual(requests.last, .lyricsStage(at: nil))
        XCTAssertEqual(panel.stage.current.highlightedRange, NSRange(location: 0, length: 6))
        publish(.status(value: .playing))
        XCTAssertFalse(panel.stage.transitions.isEmpty)
        publish(.buffering(value: true))
        XCTAssertTrue(panel.stage.transitions.isEmpty)
        publish(.buffering(value: false))
        let pending = try XCTUnwrap(panel.stage.transitions.first)
        controller.hide()
        XCTAssertFalse(pending.isValid)
        XCTAssertTrue(controller.show())
        let beforeSeek = try XCTUnwrap(panel.stage.transitions.first)
        view.stage = nil
        view.activeIndex = 1
        publish(.timePos(value: 3))
        XCTAssertFalse(beforeSeek.isValid)
        XCTAssertEqual(panel.stage.current.title, "Again")
        XCTAssertNil(panel.stage.current.highlightedRange)
        XCTAssertTrue(panel.stage.upcoming.isHidden)
        view.source = MediaSource(kind: .local, location: "/music/plain.mp3")
        view.state = .plain
        view.activeIndex = nil
        publish(.source(value: view.source))
        XCTAssertTrue(panel.stage.isHidden)
        XCTAssertTrue(panel.stageButton.isHidden)
        XCTAssertNil(panel.stage.current.line)
        XCTAssertFalse(panel.scrollView.isHidden)
        XCTAssertEqual(panel.plainRowLabels.count, 2)
    }

    func testSyncedLyricsViewHighlightsScrollsAndSeeksOnClick() {
        _ = NSApplication.shared
        let panel = LyricsPanelView()
        panel.reduceMotion = true
        panel.isHidden = false
        panel.frame = NSRect(x: 0, y: 0, width: 346, height: 240)

        let source = MediaSource(kind: .local, location: "/music/neon.mp3")
        let lines = (0..<16).map { index in
            LyricsLineView(timeSeconds: Double(index) * 1.5, text: "Synced line \(index)", isGap: false)
        }
        var sought: [Double] = []
        panel.onSeek = { sought.append($0) }

        var view = LyricsLookupSnapshot(
            source: source, generation: 1, header: "LYRICS", state: .synced, origin: .sidecar,
            message: nil, detail: nil, lines: lines, activeIndex: 0,
            lookupInFlight: false, canLookupOnline: false, privateSession: false)
        panel.show(view)
        panel.layoutSubtreeIfNeeded()
        XCTAssertEqual(panel.syncedRowButtons.count, 16)
        XCTAssertTrue(panel.syncedRowButtons[0].isActiveLine)
        XCTAssertFalse(panel.syncedRowButtons[10].isActiveLine)
        XCTAssertTrue(panel.originBadgeLabel.isHidden)

        // Advancing moves highlight and auto-scrolls the later line into view.
        view.activeIndex = 12
        panel.show(view)
        panel.layoutSubtreeIfNeeded()
        XCTAssertFalse(panel.syncedRowButtons[0].isActiveLine)
        XCTAssertTrue(panel.syncedRowButtons[12].isActiveLine)
        XCTAssertGreaterThan(panel.scrollOffsetY, 0)
        XCTAssertTrue(panel.isRowVisibleInViewport(12))

        // Seeking backward moves highlight and scroll back toward the start.
        let deepOffset = panel.scrollOffsetY
        view.activeIndex = 1
        panel.show(view)
        panel.layoutSubtreeIfNeeded()
        XCTAssertTrue(panel.syncedRowButtons[1].isActiveLine)
        XCTAssertLessThan(panel.scrollOffsetY, deepOffset)
        XCTAssertTrue(panel.isRowVisibleInViewport(1))

        // Clicking a timed line dispatches seek to its timestamp.
        panel.syncedRowButtons[7].performClick(nil)
        XCTAssertEqual(sought, [10.5])
    }

    func testLyricsEmphasisFollowsSeeksWithoutRecreatingOrResizingLines() throws {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 300, height: 156),
                              styleMask: [.borderless], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let panel = LyricsPanelView()
        window.contentView = panel
        panel.isHidden = false
        let lines = (0..<16).map { LyricsLineView(timeSeconds: Double($0), text: "Verse \($0)", isGap: false) }
        var view = LyricsLookupSnapshot(
            source: MediaSource(kind: .local, location: "/music/song.mp3"), generation: 1, header: "LYRICS",
            state: .synced, origin: .karaoke, message: nil, detail: nil, lines: lines, activeIndex: 2,
            lookupInFlight: false, canLookupOnline: false, privateSession: false)
        panel.show(view)
        panel.layoutSubtreeIfNeeded()
        let rows = panel.syncedRowButtons
        let frames = rows.map(\.frame)
        let labels = try rows.map { row in try XCTUnwrap(row.subviews.compactMap { $0 as? NSTextField }.first) }
        for current in [2, 11, 10, 0] {
            let theme: NSAppearance.Name = current.isMultiple(of: 2) ? .darkAqua : .aqua
            window.appearance = try XCTUnwrap(NSAppearance(named: theme))
            view.activeIndex = current
            panel.show(view)
            panel.layoutSubtreeIfNeeded()
            XCTAssertEqual(rows.map(ObjectIdentifier.init), panel.syncedRowButtons.map(ObjectIdentifier.init))
            XCTAssertEqual(frames, rows.map(\.frame))
            XCTAssertEqual(rows.filter(\.isActiveLine).map(\.tag), [current])
            XCTAssertEqual(rows[current].accessibilityValue() as? String, "Current line")
            XCTAssertEqual(rows[current].accessibilityHelp(), "Seek to this line")
            XCTAssertTrue(panel.isRowVisibleInViewport(current))
            XCTAssertEqual(labels[current].alphaValue, 1)
            // A line that was never active must still follow every appearance change.
            let distant = labels[15]
            var resolved: NSColor?
            distant.effectiveAppearance.performAsCurrentDrawingAppearance {
                resolved = distant.textColor?.usingColorSpace(.sRGB)
            }
            let ink = try XCTUnwrap(resolved)
            if theme == .darkAqua {
                XCTAssertGreaterThan(ink.brightnessComponent, 0.80)
            } else {
                XCTAssertLessThan(ink.brightnessComponent, 0.20)
            }
            if !NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast {
                XCTAssertGreaterThan(labels[current + 1].alphaValue, distant.alphaValue)
            } else {
                XCTAssertEqual(distant.alphaValue, 1)
            }
        }
        view.activeIndex = nil
        panel.show(view)
        XCTAssertFalse(rows.contains(where: \.isActiveLine))
    }

    func testSyncedLinesStayCenteredAndClickableFromFirstToLastAfterResize() throws {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 300, height: 256),
                              styleMask: [.borderless], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let panel = LyricsPanelView()
        window.contentView = panel
        panel.isHidden = false
        let lines = [
            "The night has come",
            "A longer line that wraps to the next line in the narrow music window",
            "♪",
            "Stand by me",
        ].enumerated().map { index, text in
            LyricsLineView(timeSeconds: Double(index * 4), text: text, isGap: index == 2)
        }
        var view = LyricsLookupSnapshot(
            source: MediaSource(kind: .local, location: "/music/song.mp3"), generation: 1, header: "LYRICS",
            state: .synced, origin: .karaoke, message: nil, detail: nil, lines: lines, activeIndex: 0,
            lookupInFlight: false, canLookupOnline: false, privateSession: false)
        var sought: [Double] = []
        panel.onSeek = { sought.append($0) }
        panel.show(view)
        window.layoutIfNeeded()
        let frames = panel.syncedRowButtons.map(\.frame)
        XCTAssertGreaterThan(frames[1].height, frames[0].height)
        for index in [0, 1, 3] {
            view.activeIndex = index
            panel.show(view)
            window.layoutIfNeeded()
            let row = panel.syncedRowButtons[index]
            XCTAssertEqual(row.frame.midY, panel.scrollView.documentVisibleRect.midY, accuracy: 1)
            XCTAssertEqual(frames, panel.syncedRowButtons.map(\.frame), "Changing lines must not reflow the text")
            let text = try XCTUnwrap(row.subviews.compactMap { $0 as? NSTextField }.first)
            let point = text.convert(NSPoint(x: text.bounds.midX, y: text.bounds.midY), to: panel.superview)
            XCTAssertTrue(panel.hitTest(point) === row)
            row.performClick(nil)
        }
        XCTAssertEqual(sought, [0, 4, 12])
        panel.usesMusicSurface = false
        window.setContentSize(NSSize(width: 600, height: 330))
        window.layoutIfNeeded()
        XCTAssertEqual(panel.syncedRowButtons[3].frame.midY, panel.scrollView.documentVisibleRect.midY, accuracy: 1)
    }

    func testSmallLyricsPanelKeepsLookupVisibleAndLongDetailsScrollable() {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 392, height: 140),
                              styleMask: [.borderless], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let panel = LyricsPanelView()
        window.contentView = panel
        panel.isHidden = false
        panel.usesMusicSurface = false
        var view = LyricsLookupSnapshot(
            source: MediaSource(kind: .local, location: "/music/song.mp3"), generation: 1, header: "LYRICS",
            state: .missing, origin: .none, message: "No lyrics found for this track",
            detail: "Look up online with LRCLIB or place a matching .lrc file next to the audio file.",
            lines: [], activeIndex: nil, lookupInFlight: false, canLookupOnline: true, privateSession: false)
        var lookups = 0
        panel.onLookupOnline = { lookups += 1 }
        panel.show(view)
        window.layoutIfNeeded()
        let lookup = panel.lookupButton
        XCTAssertFalse(lookup.isHidden)
        XCTAssertTrue(panel.bounds.contains(lookup.convert(lookup.bounds, to: panel)))
        XCTAssertFalse(lookup.frame.intersects(panel.fallbackDetailLabel.frame))
        lookup.performClick(nil)
        XCTAssertEqual(lookups, 1)

        view.detail = String(repeating: "More information about this track. ", count: 20)
        panel.show(view)
        window.layoutIfNeeded()
        XCTAssertTrue(lookup.enclosingScrollView === panel.scrollView)
        XCTAssertGreaterThan(lookup.frame.maxY, panel.scrollView.contentSize.height)
        lookup.scrollToVisible(lookup.bounds)
        XCTAssertTrue(lookup.visibleRect.contains(NSPoint(x: lookup.bounds.midX, y: lookup.bounds.midY)))
    }

    func testPlainMissingInvalidAndStaleTrackRejection() {
        _ = NSApplication.shared
        let controller = LyricsController()
        controller.panel.reduceMotion = true
        controller.panel.frame = NSRect(x: 0, y: 0, width: 346, height: 240)

        let trackA = MediaSource(kind: .local, location: "/music/track-a.mp3")
        let trackB = MediaSource(kind: .local, location: "/music/track-b.mp3")
        let trackC = MediaSource(kind: .local, location: "/music/track-c.mp3")
        let audio = AudioMetadata(title: "Track", artist: "Artist", album: "Album")

        var reply = LyricsLookupSnapshot(
            source: trackA, generation: 1, header: "LYRICS", state: .synced, origin: .sidecar,
            message: nil, detail: nil,
            lines: [LyricsLineView(timeSeconds: 1.0, text: "Track A line", isGap: false)],
            activeIndex: 0, lookupInFlight: false, canLookupOnline: false, privateSession: false)
        controller.query = { _ in .lyricsLookup(lyrics: reply) }

        var snapshot = SessionSnapshot(status: .playing, source: trackA, timePos: 1.5, duration: 20)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertTrue(controller.show())
        XCTAssertEqual(controller.panel.displayedState, .synced)
        XCTAssertEqual(controller.panel.syncedRowButtons.count, 1)

        // Switching to Track B while the query still returns stale Track A data must reject it.
        snapshot.source = trackB
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(controller.panel.displayedState, .unavailable)
        XCTAssertTrue(controller.panel.syncedRowButtons.isEmpty, "stale Track A rows must never linger on Track B")

        // Plain LRC renders readable labels without seek buttons.
        reply = LyricsLookupSnapshot(
            source: trackB, generation: 2, header: "LYRICS · NOT SYNCED", state: .plain, origin: .sidecar,
            message: nil, detail: nil,
            lines: [
                LyricsLineView(timeSeconds: 0, text: "Plain verse one", isGap: false),
                LyricsLineView(timeSeconds: 0, text: "Plain verse two", isGap: false),
            ],
            activeIndex: nil, lookupInFlight: false, canLookupOnline: false, privateSession: false)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(controller.panel.displayedState, .plain)
        XCTAssertEqual(controller.panel.headerText, "LYRICS · NOT SYNCED")
        XCTAssertEqual(controller.panel.plainRowLabels.map(\.stringValue), ["Plain verse one", "Plain verse two"])
        XCTAssertTrue(controller.panel.syncedRowButtons.isEmpty)

        // Invalid / malformed sidecar shows honest fallback and clears previous rows.
        snapshot.source = trackC
        reply = LyricsLookupSnapshot(
            source: trackC, generation: 3, header: "LYRICS", state: .invalid, origin: .sidecar,
            message: "Local lyrics file could not be read", detail: "Check UTF-8.",
            lines: [], activeIndex: nil, lookupInFlight: false, canLookupOnline: false, privateSession: false)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(controller.panel.displayedState, .invalid)
        XCTAssertEqual(controller.panel.fallbackText, "Local lyrics file could not be read")
        XCTAssertTrue(controller.panel.plainRowLabels.isEmpty)

        // Missing sidecar shows honest fallback.
        reply = LyricsLookupSnapshot(
            source: trackC, generation: 4, header: "LYRICS", state: .missing, origin: .none,
            message: "No lyrics found for this track", detail: "Place a matching .lrc file.",
            lines: [], activeIndex: nil, lookupInFlight: false, canLookupOnline: false, privateSession: false)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(controller.panel.displayedState, .missing)
        XCTAssertEqual(controller.panel.fallbackText, "No lyrics found for this track")
        XCTAssertTrue(controller.panel.lookupButton.isHidden)
    }

    func testOnlineLookupLoadingCancelInstrumentalUnavailableAndCacheStates() {
        _ = NSApplication.shared
        let controller = LyricsController()
        let panel = controller.panel
        panel.reduceMotion = true
        panel.frame = NSRect(x: 0, y: 0, width: 346, height: 240)

        let source = MediaSource(kind: .local, location: "/music/online.mp3")
        let audio = AudioMetadata(title: "Midnight Echo", artist: "Fixture Band", album: "Sessions")
        var dispatched: [Command] = []
        controller.dispatch = { command in
            dispatched.append(command)
            return .applied
        }
        var reply = LyricsLookupSnapshot(
            source: source, generation: 1, header: "LYRICS", state: .missing, origin: .none,
            message: "No lyrics found for this track",
            detail: "Look up online with LRCLIB or place a matching .lrc file next to the audio file.",
            lines: [], activeIndex: nil, lookupInFlight: false, canLookupOnline: true, privateSession: false)
        controller.query = { _ in .lyricsLookup(lyrics: reply) }

        let snapshot = SessionSnapshot(status: .playing, source: source, timePos: 0, duration: 30)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertTrue(controller.show())
        XCTAssertFalse(panel.lookupButton.isHidden)
        XCTAssertEqual(panel.lookupButton.title, "Look up online")
        XCTAssertTrue(panel.cancelButton.isHidden)

        // Clicking "Look up online" dispatches Command.lyrics(.lookup).
        panel.lookupButton.performClick(nil)
        XCTAssertEqual(dispatched.last, .lyrics(action: .lookup))

        // Loading state shows spinner and Cancel button.
        reply = LyricsLookupSnapshot(
            source: source, generation: 1, header: "LYRICS", state: .loading, origin: .none,
            message: "Searching LRCLIB for lyrics…", detail: "Matching track metadata against LRCLIB.",
            lines: [], activeIndex: nil, lookupInFlight: true, canLookupOnline: false, privateSession: false)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(panel.displayedState, .loading)
        XCTAssertFalse(panel.loadingSpinner.isHidden)
        XCTAssertFalse(panel.cancelButton.isHidden)
        XCTAssertTrue(panel.lookupButton.isHidden)

        // Clicking Cancel dispatches Command.lyrics(.cancel).
        panel.cancelButton.performClick(nil)
        XCTAssertEqual(dispatched.last, .lyrics(action: .cancel))

        // Instrumental state hides both buttons and shows honest copy + origin badge.
        reply = LyricsLookupSnapshot(
            source: source, generation: 1, header: "LYRICS", state: .instrumental, origin: .lrclibExact,
            message: "Instrumental track", detail: "LRCLIB marks this track as instrumental.",
            lines: [], activeIndex: nil, lookupInFlight: false, canLookupOnline: false, privateSession: false)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(panel.displayedState, .instrumental)
        XCTAssertEqual(panel.fallbackText, "Instrumental track")
        XCTAssertTrue(panel.lookupButton.isHidden)
        XCTAssertTrue(panel.cancelButton.isHidden)
        XCTAssertEqual(panel.originBadgeLabel.stringValue, "LRCLIB")

        // Not-found and timeout/error states offer "Try again".
        reply = LyricsLookupSnapshot(
            source: source, generation: 1, header: "LYRICS", state: .notFound, origin: .none,
            message: "No lyrics found on LRCLIB", detail: "No match.",
            lines: [], activeIndex: nil, lookupInFlight: false, canLookupOnline: true, privateSession: false)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(panel.displayedState, .notFound)
        XCTAssertFalse(panel.lookupButton.isHidden)
        XCTAssertEqual(panel.lookupButton.title, "Try again")

        // Cached synced hit displays "Cached" badge and hides fallback controls.
        reply = LyricsLookupSnapshot(
            source: source, generation: 1, header: "LYRICS", state: .synced, origin: .cache,
            message: nil, detail: nil,
            lines: [LyricsLineView(timeSeconds: 1.0, text: "Cached line", isGap: false)],
            activeIndex: 0, lookupInFlight: false, canLookupOnline: false, privateSession: false)
        controller.sessionChanged(snapshot: snapshot, audioMetadata: audio,
                                  batch: EventBatch(schemaVersion: 1, events: [.lyricsChanged]))
        XCTAssertEqual(panel.displayedState, .synced)
        XCTAssertEqual(panel.displayedOrigin, .cache)
        XCTAssertEqual(panel.originBadgeLabel.stringValue, "Cached")
        XCTAssertFalse(panel.originBadgeLabel.isHidden)
        XCTAssertTrue(panel.lookupButton.isHidden)
    }
}
