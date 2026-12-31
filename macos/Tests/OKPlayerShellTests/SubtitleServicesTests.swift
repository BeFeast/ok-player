import AVFoundation
import Foundation
import Observation
import XCTest
@testable import OKPlayerShell

final class SubtitleServicesTests: XCTestCase {
    @MainActor
    func testJellyfinSearchAndLoadKeepTheStreamOutOfRequestsAndUseTheOriginalFile() async throws {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/Jellyfin.mp4")
        let client = SubtitleServicesClient()
        var privateSession = false
        var requests: [String] = []
        var attached: [URL] = []
        let model = SubtitleServicesModel(
            source: source, mediaTitle: "A Film", duration: 90, page: .search, current: { source.location },
            privacy: { privateSession }, attach: { attached.append($0); return true },
            send: { data in
                let fields = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
                XCTAssertEqual(fields?["jellyfin"] as? Bool, true)
                XCTAssertNil(fields?["media"])
                XCTAssertFalse(String(decoding: data, as: UTF8.self).contains("okpjellyfin"))
                requests.append(fields?["action"] as? String ?? "")
                if fields?["action"] as? String == "find" {
                    XCTAssertEqual(fields?["title"] as? String, "A Film 2025")
                    XCTAssertEqual(fields?["language"] as? String, "heb")
                    XCTAssertEqual(fields?["use_movie_id"] as? Bool, false)
                    return .init(results: [])
                }
                return await client.request(data)
            }
        )
        XCTAssertEqual(model.displayName, "A Film")
        XCTAssertEqual(model.title, "A Film")
        await model.suggest()
        await model.inspectTracks()
        await model.fetch()
        XCTAssertTrue(requests.isEmpty)
        model.title = "A Film 2025"
        model.language = "heb"
        await model.search()
        XCTAssertEqual(model.releases?.count, 0)
        privateSession = true
        await model.search()
        XCTAssertEqual(requests, ["find"])
        let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".srt")
        defer { try? FileManager.default.removeItem(at: file) }
        let text = Data("1\n00:00:01,000 --> 00:00:02,000\nHello\n".utf8)
        try text.write(to: file)
        await model.local(file)
        XCTAssertEqual(model.preview?.rows?.first?.text, "Hello")
        XCTAssertTrue(attached.isEmpty)
        await model.save()
        await model.save()
        XCTAssertEqual(attached.map(\.path), [file.path])
        XCTAssertEqual(requests, ["find", "local", "save"])
        XCTAssertEqual(try Data(contentsOf: file), text)
        XCTAssertNil(model.preview)
    }

    @MainActor
    func testDirectPlaySwitchDuringSearchOrLoadDiscardsTheReplyEvenForIdenticalURLsExceptNonce() async {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/Jellyfin.mp4")
        for searching in [false, true] {
            var current = source.location
            let model = SubtitleServicesModel(
                source: source, mediaTitle: source.location, duration: 90, page: .search, current: { current },
                privacy: { false }, attach: { _ in XCTFail("Wrong stream"); return false },
                send: { data in
                    let fields = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
                    if fields?["action"] as? String == "local" {
                        return SubtitleServicesReply(rows: [.init(time: "00:01", text: "A cue")], count: 1)
                    }
                    current = "okpjellyfin://second/Jellyfin.mp4"
                    return SubtitleServicesReply(path: "Chosen.srt", results: [])
                }
            )
            XCTAssertEqual(model.title, "")
            XCTAssertEqual(model.displayName, "Jellyfin")
            if searching {
                model.title = "First"
                await model.search()
            } else {
                await model.local(URL(fileURLWithPath: "Chosen.srt"))
                await model.save()
            }
            XCTAssertFalse(model.active)
            XCTAssertNil(model.note)
        }
    }

    @MainActor
    func testLocalScribePreviewAndSaveThroughTheRealBridge() async throws {
        let files = FileManager.default
        let directory = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try files.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: directory) }
        let movie = directory.appendingPathComponent("Example.mov")
        let export = directory.appendingPathComponent("segments.json")
        let existing = directory.appendingPathComponent("Example.scribe.srt")
        let next = directory.appendingPathComponent("Example.scribe.2.srt")
        try Data().write(to: movie)
        try Data("first copy".utf8).write(to: existing)
        try Data(#"""
        {"transcript_id":17,"segments":[{"start":1.25,"end":15,"text":"Hello","speaker":"A"},
        {"start":16,"end":17,"text":"שלום"}]}
        """#.utf8).write(to: export)
        let client = SubtitleServicesClient()
        var attached: [URL] = []
        var current = movie.path
        let model = SubtitleServicesModel(
            source: MediaSource(kind: .local, location: movie.path), duration: 60, page: .scribe, current: { current },
            privacy: { true }, attach: { attached.append($0); return true },
            send: { await client.request($0) }
        )
        await model.local(export)
        XCTAssertNil(model.problem)
        XCTAssertEqual(model.preview?.rows?.map(\.text), ["A: Hello", "שלום"])
        XCTAssertEqual(model.preview?.paragraphs, true)
        XCTAssertTrue(attached.isEmpty)
        XCTAssertFalse(files.fileExists(atPath: next.path))

        current = "Other.mov"
        await model.save()
        XCTAssertTrue(attached.isEmpty)
        XCTAssertFalse(files.fileExists(atPath: next.path))
        current = movie.path
        await model.save()
        XCTAssertEqual(attached.map(\.path), [next.path])
        XCTAssertEqual(try String(contentsOf: existing, encoding: .utf8), "first copy")
        XCTAssertEqual(try String(contentsOf: next, encoding: .utf8),
                       "1\n00:00:01,250 --> 00:00:15,000\nA: Hello\n\n2\n00:00:16,000 --> 00:00:17,000\nשלום\n\n")
        XCTAssertNil(model.preview)
        await model.save()
        XCTAssertEqual(attached.count, 1)
    }

    @MainActor
    func testNoImplicitNetworkOrSecretReuseAndExplicitJobToTranscript() async throws {
        var requests: [[String: Any]] = []
        var privateSession = true
        let model = SubtitleServicesModel(
            source: MediaSource(kind: .local, location: "Example.mov"), duration: 120, page: .scribe, current: { "Example.mov" },
            privacy: { privateSession }, attach: { _ in XCTFail("No save action"); return false },
            send: { data in
                let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
                requests.append(request)
                if request["action"] as? String == "job" {
                    return SubtitleServicesReply(job: 7, transcript: 42, status: "done")
                }
                return SubtitleServicesReply(rows: [.init(time: "00:30", text: "A cue")], count: 1, scribe: true)
            }
        )
        model.server = "https://example.invalid"
        model.token = "fixture"
        model.job = "7"
        model.offset = "30"
        await model.check()
        await model.fetch()
        await model.search()
        XCTAssertTrue(requests.isEmpty)
        privateSession = false
        await model.check()
        XCTAssertEqual(model.reference, "42")
        XCTAssertEqual(requests.count, 1)
        XCTAssertNil(model.preview)
        await model.fetch()
        XCTAssertEqual(requests.compactMap { $0["action"] as? String }, ["job", "fetch"])
        XCTAssertEqual(requests.last?["reference"] as? String, "42")
        XCTAssertEqual(requests.last?["offset"] as? Double, 30)
        XCTAssertEqual(model.preview?.count, 1)
        model.back()
        model.server = "https://other.invalid"
        XCTAssertTrue(model.token.isEmpty)
        XCTAssertTrue(model.job.isEmpty)
        model.token = "fixture"
        model.close()
        XCTAssertTrue(model.token.isEmpty)
        XCTAssertFalse(model.active)
    }

    @MainActor
    func testNativeSearchPreviewAndJellyfinAttachmentNeverUseAServerPath() async throws {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/Jellyfin.mp4")
        var calls: [String] = []
        var attached: URL?
        let playback = JellyfinSubtitleFiles()
        let model = SubtitleServicesModel(
            source: source, mediaTitle: "Example", duration: 90, page: .search, current: { source.location },
            privacy: { false }, attach: { attached = $0; return true }, playbackFiles: playback,
            send: { data in
                let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
                XCTAssertFalse(String(decoding: data, as: UTF8.self).contains("okpjellyfin"))
                let action = request["action"] as? String ?? ""
                calls.append(action)
                switch action {
                case "find":
                    XCTAssertEqual(request["use_movie_id"] as? Bool, true)
                    return .init(results: [.init(id: "a", title: "Edition A", provider: "Test", language: "rus")])
                case "download":
                    XCTAssertEqual(request["id"] as? String, "a")
                    return .init(rows: [.init(time: "00:01", text: "A line")], count: 1)
                case "save":
                    return .init(srt: "1\n00:00:01,000 --> 00:00:02,000\nA line\n", language: "rus")
                default: XCTFail(action); return .init()
                }
            }
        )
        XCTAssertTrue(calls.isEmpty)
        model.language = "rus"
        await model.search()
        let release = try XCTUnwrap(model.releases?.first)
        await model.download(release)
        XCTAssertEqual(model.preview?.count, 1)
        XCTAssertNil(attached)
        await model.save()
        let url = try XCTUnwrap(attached)
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path))
        XCTAssertEqual(calls, ["find", "download", "save"])
        model.language = "eng"
        XCTAssertNil(model.releases)
        playback.clearUnlessPlaying(nil)
        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
    }

    @MainActor
    func testScribeOnJellyfinNeedsConfirmationRechecksPrivacyAndPollsOnlyTheSubmittedJob() async throws {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/Jellyfin.mp4")
        var actions: [String] = []
        var changePrivacy = true
        var privacy = false
        let model = SubtitleServicesModel(
            source: source, duration: 365, page: .search, current: { source.location },
            privacy: { privacy }, attach: { _ in XCTFail(); return false }, send: { data in
                let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
                XCTAssertFalse(String(decoding: data, as: UTF8.self).contains("okpjellyfin"))
                let action = request["action"] as? String ?? ""
                actions.append(action)
                switch action {
                case "prepare":
                    XCTAssertEqual(request["trusted_ip"] as? String, "192.0.2.8")
                    XCTAssertEqual(request["start"] as? String, "60")
                    return .init(origin: "https://example.invalid", start: 60, end: 180)
                case "extract": privacy = changePrivacy; return .init(ready: true)
                case "discard": return .init()
                case "upload":
                    XCTAssertEqual(request["audio"] as? String, "")
                    XCTAssertEqual(request["token"] as? String, "")
                    return .init(job: 1, transcript: 9, status: "done")
                case "fetch":
                    XCTAssertEqual(request["offset"] as? Double, 60)
                    XCTAssertEqual(request["reference"] as? String, "9")
                    return .init(rows: [.init(time: "01:00", text: "Hello")], count: 1)
                default: XCTFail(action); return .init()
                }
            }
        )
        model.trustedRoute = .init(server: "https://example.invalid", ip: "192.0.2.8")
        model.server = "https://example.invalid"
        model.playhead = 60
        model.generateFromHere()
        await model.prepare()
        XCTAssertEqual(actions, ["prepare"])
        let first = try XCTUnwrap(model.confirmation)
        await model.generate(first)
        XCTAssertEqual(actions, ["prepare", "extract", "discard"])
        privacy = false
        changePrivacy = false
        await model.prepare()
        let second = try XCTUnwrap(model.confirmation)
        await model.generate(second)
        XCTAssertEqual(model.watching, 1)
        await model.followJob(1)
        XCTAssertEqual(model.preview?.count, 1)
        XCTAssertEqual(Array(actions.suffix(4)), ["prepare", "extract", "upload", "fetch"])
        model.server = "https://another.invalid"
        XCTAssertFalse(model.configured)
    }

    @MainActor
    func testMovieSwitchWhileSavingDoesNotAttachToAnotherFile() async {
        var current = "Example.mov"
        var operations: [String] = []
        let model = SubtitleServicesModel(
            source: MediaSource(kind: .local, location: current), duration: 90, page: .search, current: { current },
            privacy: { false }, attach: { _ in XCTFail("Movie changed"); return false },
            send: { data in
                let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
                let action = request["action"] as? String ?? ""
                operations.append(action)
                if action == "save" {
                    current = "Other.mov"
                    return SubtitleServicesReply(path: "Example.srt")
                }
                return SubtitleServicesReply(rows: [.init(time: "00:01", text: "A cue")], count: 1)
            }
        )
        await model.local(URL(fileURLWithPath: "chosen.srt"))
        await model.save()
        XCTAssertEqual(operations, ["local", "save"])
        XCTAssertFalse(model.active)
        XCTAssertNotNil(model.note)
    }
}

extension SubtitleServicesTests {
    /// Three seconds of mono 16-bit PCM. All work stays on the test machine.
    private func silence() -> Data {
        var wav = Data("RIFF".utf8)
        func appendLittleEndian<T: FixedWidthInteger>(_ input: T) {
            var value = input.littleEndian
            withUnsafeBytes(of: &value) { wav.append(contentsOf: $0) }
        }
        let samples = 44_100 * 3
        appendLittleEndian(UInt32(36 + samples * 2))
        wav.append(Data("WAVEfmt ".utf8))
        appendLittleEndian(UInt32(16))
        appendLittleEndian(UInt16(1))
        appendLittleEndian(UInt16(1))
        appendLittleEndian(UInt32(44_100))
        appendLittleEndian(UInt32(88_200))
        appendLittleEndian(UInt16(2))
        appendLittleEndian(UInt16(16))
        wav.append(Data("data".utf8))
        appendLittleEndian(UInt32(samples * 2))
        wav.append(Data(count: samples * 2))
        return wav
    }

    @MainActor
    func testGenerationExportsOnlyTheConfirmedIntervalAndCleansUpAfterOneUpload() async throws {
        let files = FileManager.default
        let movie = files.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".wav")
        try silence().write(to: movie)
        defer { try? files.removeItem(at: movie) }
        let client = SubtitleServicesClient()
        var actions: [String] = []
        var temporary: URL?
        var privateSession = false
        let model = SubtitleServicesModel(
            source: MediaSource(kind: .local, location: movie.path), duration: 3, page: .generate, current: { movie.path },
            privacy: { privateSession }, attach: { _ in XCTFail("No load action"); return false },
            send: { data in
                let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
                let action = request["action"] as? String ?? ""
                actions.append(action)
                if action == "prepare" { return await client.request(data) }
                guard action == "upload", let audio = request["audio"] as? String else {
                    XCTFail("Unexpected action")
                    return SubtitleServicesReply(error: "Unexpected action")
                }
                let url = URL(fileURLWithPath: audio)
                temporary = url
                XCTAssertEqual(url.lastPathComponent, "audio.m4a")
                let asset = AVURLAsset(url: url)
                let tracks = try? await asset.loadTracks(withMediaType: .audio)
                let duration = try? await asset.load(.duration)
                XCTAssertEqual(tracks?.count, 1)
                XCTAssertEqual(duration?.seconds ?? 0, 1.5, accuracy: 0.1)
                return SubtitleServicesReply(job: 8, status: "queued")
            }
        )
        model.server = "https://example.invalid"
        model.token = "fixture"
        model.start = "0.5"
        model.end = "2"
        await model.inspectTracks()
        XCTAssertEqual(model.tracks.count, 1)
        XCTAssertTrue(actions.isEmpty)
        await model.prepare()
        let plan = try XCTUnwrap(model.confirmation)
        XCTAssertEqual(actions, ["prepare"])
        privateSession = true
        await model.generate(plan)
        XCTAssertEqual(actions, ["prepare"])
        privateSession = false
        await model.prepare()
        let confirmed = try XCTUnwrap(model.confirmation)
        await model.generate(confirmed)
        XCTAssertNil(model.problem)
        XCTAssertEqual(actions, ["prepare", "prepare", "upload"])
        XCTAssertEqual(model.job, "8")
        XCTAssertEqual(model.offset, "0.5")
        let output = try XCTUnwrap(temporary)
        XCTAssertFalse(files.fileExists(atPath: output.path))
    }
}

extension SubtitleServicesTests {
    @MainActor
    func testTheSubtitleOfThePageIsInTheMenuBesideTheOthers() async {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/movie.mp4")
        let store = SessionStore()
        var snapshot = SessionSnapshot(status: .paused, source: source)
        store.replace(with: snapshot)
        let hebrew = JellyfinSubtitleTrack(index: 1, language: "heb")
        let model = SubtitleServicesModel(
            source: source, duration: 60, page: .search, current: { source.location },
            privacy: { false }, attach: { _ in false }, playbackFiles: JellyfinSubtitleFiles(), playbackStore: store,
            serverRequest: { _, _ in .init(tracks: [hebrew], chosen: .file(path: "/tmp/page.srt", index: 2, language: "rus")) },
            send: { _ in .init() }
        )
        await model.loadServerTracks()
        XCTAssertEqual(model.serverTrackStatus.inMenu, [], "the player does not have it yet")
        snapshot.tracks = [Track(id: 1, kind: .subtitle, selected: true, external: true, default: false, title: "Jellyfin", lang: "rus")]
        store.replace(with: snapshot)
        XCTAssertEqual(model.serverTrackStatus.inMenu, [.init(index: 2, language: "rus")])
        XCTAssertEqual(model.serverTrackStatus.onServer, [hebrew])
        model.clearServerTracks()
        XCTAssertEqual(model.serverTrackStatus.inMenu, [])
    }

    @MainActor
    func testJellyfinMenuStatusObservesDownloadAndPlayerAcknowledgementSeparately() async throws {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/movie.mp4")
        let tracks = [JellyfinSubtitleTrack(index: 1, language: "heb"), .init(index: 2, language: "rus")]
        let files = JellyfinSubtitleFiles()
        let store = SessionStore()
        var snapshot = SessionSnapshot(status: .paused, source: source)
        store.replace(with: snapshot)
        let model = SubtitleServicesModel(
            source: source, duration: 60, page: .search, current: { source.location },
            privacy: { false }, attach: { _ in XCTFail("Unexpected selection"); return false },
            playbackFiles: files, playbackStore: store, serverRequest: { _, index in
                XCTAssertEqual(index, -1)
                return .init(tracks: tracks)
            }, send: { _ in XCTFail("Unexpected request"); return .init() }
        )
        await model.loadServerTracks()
        XCTAssertEqual(model.serverTracks, tracks)
        XCTAssertEqual(model.serverTrackStatus.onServer, tracks)
        let srt = "1\n00:00:01,000 --> 00:00:02,000\nHi\n"
        let copy = await JellyfinSubtitleFile.write(srt, for: tracks[0])
        let file = try XCTUnwrap(copy)
        let downloaded = expectation(description: "The panel observes the shared playback files")
        let initial = withObservationTracking { model.serverTrackStatus.inMenu } onChange: { downloaded.fulfill() }
        XCTAssertTrue(initial.isEmpty)
        files.keep(file, index: tracks[0].index, at: source.location)
        await fulfillment(of: [downloaded], timeout: 1)
        XCTAssertEqual(model.serverTrackStatus.onServer, tracks)
        let reported = expectation(description: "The panel observes mpv confirming the track")
        let queued = withObservationTracking { model.serverTrackStatus.inMenu } onChange: { reported.fulfill() }
        XCTAssertTrue(queued.isEmpty)
        snapshot.tracks = [Track(id: 4, kind: .subtitle, selected: false, external: true, default: false,
                                 title: "Jellyfin · עברית · SDH", lang: "heb")]
        store.replace(with: snapshot)
        await fulfillment(of: [reported], timeout: 1)
        XCTAssertEqual(model.serverTrackStatus.inMenu, [tracks[0]])
        XCTAssertEqual(model.serverTrackStatus.onServer, [tracks[1]])
        files.clearUnlessPlaying(nil)
        XCTAssertTrue(model.serverTrackStatus.inMenu.isEmpty)
        XCTAssertEqual(model.serverTrackStatus.onServer, tracks)
    }

    @MainActor
    func testJellyfinMenuStatusExcludesUnrelatedTracksAndCountsEachLanguageOncePerPlayerTrack() async throws {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/movie.mp4")
        let tracks = [JellyfinSubtitleTrack(index: 0, language: "rus"), .init(index: 3, language: "rus")]
        let files = JellyfinSubtitleFiles()
        let store = SessionStore()
        var isPrivate = false
        let model = SubtitleServicesModel(
            source: source, duration: 60, page: .search, current: { source.location },
            privacy: { isPrivate }, attach: { _ in false }, playbackFiles: files, playbackStore: store,
            serverRequest: { _, _ in .init(tracks: tracks) }, send: { _ in .init() }
        )
        await model.loadServerTracks()
        for track in tracks {
            let copy = await JellyfinSubtitleFile.write("1\n00:00:01,000 --> 00:00:02,000\nHi\n", for: track)
            files.keep(try XCTUnwrap(copy), index: track.index, at: source.location)
        }
        var snapshot = SessionSnapshot(status: .playing, source: source)
        snapshot.tracks = [
            Track(id: 1, kind: .subtitle, selected: true, external: false, default: true, title: "Jellyfin", lang: "rus"),
            Track(id: 2, kind: .subtitle, selected: false, external: true, default: false, title: "Imported", lang: "rus")
        ]
        store.replace(with: snapshot)
        XCTAssertTrue(model.serverTrackStatus.inMenu.isEmpty)
        snapshot.tracks.append(Track(id: 3, kind: .subtitle, selected: false, external: true, default: false,
                                     title: "Jellyfin", lang: "rus"))
        store.replace(with: snapshot)
        XCTAssertEqual(model.serverTrackStatus.inMenu.count, 1)
        XCTAssertEqual(model.serverTrackStatus.onServer.count, 1)
        isPrivate = true
        XCTAssertTrue(model.serverTrackStatus.inMenu.isEmpty)
        XCTAssertTrue(model.serverTrackStatus.onServer.isEmpty)
        isPrivate = false
        snapshot.source = MediaSource(kind: .url, location: "okpjellyfin://other/movie.mp4")
        store.replace(with: snapshot)
        XCTAssertTrue(model.serverTrackStatus.inMenu.isEmpty)
    }

    @MainActor
    func testJellyfinTracksUsePrivatePlaybackCopiesAndReleaseThemOnSourceChangeOrShutdown() async throws {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/Jellyfin.mp4")
        let tracks = [JellyfinSubtitleTrack(index: 0, language: "heb"), .init(index: 7, language: "rus")]
        let srt = "1\n00:00:01,000 --> 00:00:02,000\n<i>שלום</i>\n"
        let files = FileManager.default
        let playback = JellyfinSubtitleFiles()
        var requests: [Int32] = []
        var attached: [URL] = []
        let replacements: [String?] = ["okpjellyfin://second/Jellyfin.mp4", nil]
        for next in replacements {
            requests.removeAll()
            attached.removeAll()
            let model = SubtitleServicesModel(
                source: source, duration: 60, page: .search, current: { source.location },
                privacy: { false }, attach: { attached.append($0); return true },
                playbackFiles: playback, serverRequest: { location, index in
                    XCTAssertEqual(location, source.location)
                    requests.append(index)
                    if index == -1 { return .init(tracks: tracks) }
                    return .init(srt: srt)
                },
                send: { _ in XCTFail("No separate service request"); return .init() }
            )
            XCTAssertTrue(requests.isEmpty)
            await model.loadServerTracks()
            XCTAssertEqual(model.serverTracks, tracks)
            XCTAssertEqual(model.serverTracks.map(\.label), ["עברית", "Русский"])
            await model.loadServerTrack(.init(index: 3, language: "eng"))
            XCTAssertEqual(requests, [-1])
            XCTAssertTrue(attached.isEmpty)
            await model.loadServerTrack(tracks[0])
            await model.loadServerTrack(tracks[1])
            await model.loadServerTrack(tracks[0])
            XCTAssertEqual(requests, [-1, 0, 7])
            XCTAssertEqual(attached.count, 3)
            XCTAssertEqual(Set(attached).count, 2)
            XCTAssertEqual(attached.first, attached.last)
            XCTAssertNil(model.problem)
            XCTAssertFalse(model.busy)
            model.close()
            playback.clearUnlessPlaying(source.location)
            for url in Set(attached) {
                XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), srt)
                let permissions = try files.attributesOfItem(atPath: url.path)[.posixPermissions] as? NSNumber
                let folder = try files.attributesOfItem(atPath: url.deletingLastPathComponent().path)
                XCTAssertEqual(permissions?.intValue, 0o600)
                XCTAssertEqual((folder[.posixPermissions] as? NSNumber)?.intValue, 0o700)
                XCTAssertEqual(url.pathExtension, "srt")
                XCTAssertFalse(url.lastPathComponent.contains("first"))
            }
            playback.clearUnlessPlaying(next)
            for url in attached {
                XCTAssertFalse(files.fileExists(atPath: url.deletingLastPathComponent().path))
            }
        }
    }

    @MainActor
    func testJellyfinSkipsPrivateRequestsAndDropsLateResponses() async {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/Jellyfin.mp4")
        let track = JellyfinSubtitleTrack(index: 0, language: "rus")
        for changePrivacy in [true, false] {
            var current = source.location
            var isPrivate = true
            var requests: [Int32] = []
            let model = SubtitleServicesModel(
                source: source, duration: 60, page: .search, current: { current },
                privacy: { isPrivate }, attach: { _ in XCTFail("Stale attachment"); return false },
                serverRequest: { _, index in
                    requests.append(index)
                    if index == -1 { return .init(tracks: [track]) }
                    if changePrivacy { isPrivate = true }
                    else { current = "okpjellyfin://second/Jellyfin.mp4" }
                    return .init(srt: "1\n00:00:01,000 --> 00:00:02,000\nA line\n")
                },
                send: { _ in XCTFail("Unexpected request"); return .init() }
            )
            await model.loadServerTracks()
            XCTAssertTrue(requests.isEmpty)
            isPrivate = false
            await model.loadServerTracks()
            isPrivate = true
            await model.loadServerTrack(track)
            XCTAssertEqual(requests, [-1])
            isPrivate = false
            await model.loadServerTrack(track)
            XCTAssertEqual(requests, [-1, 0])
            XCTAssertFalse(model.busy)
            XCTAssertNil(model.problem)
            XCTAssertNil(model.note)
        }
    }

    @MainActor
    func testJellyfinListsCanRetryAndRejectedAttachmentsLeaveNoCopy() async throws {
        let source = MediaSource(kind: .url, location: "okpjellyfin://first/Jellyfin.mp4")
        let track = JellyfinSubtitleTrack(index: 4, language: "und")
        var attempted: URL?
        var replies: [JellyfinSubtitleReply?] = [
            nil, .init(tracks: [track]), nil, .init(srt: "1\n00:00:01,000 --> 00:00:02,000\nA line\n")
        ]
        let model = SubtitleServicesModel(
            source: source, duration: 60, page: .search, current: { source.location },
            privacy: { false }, attach: { attempted = $0; return false }, serverRequest: { _, _ in replies.removeFirst() }, send: { _ in .init() }
        )
        await model.loadServerTracks()
        XCTAssertTrue(model.serverTracksUnavailable)
        await model.loadServerTracks()
        XCTAssertTrue(model.serverTracksLoaded)
        XCTAssertFalse(model.serverTracksUnavailable)
        XCTAssertEqual(model.serverTracks.first?.label, "Track 4")
        await model.loadServerTrack(track)
        XCTAssertNotNil(model.problem)
        XCTAssertNil(attempted)
        await model.loadServerTrack(track)
        XCTAssertNotNil(model.problem)
        XCTAssertNil(model.note)
        let file = try XCTUnwrap(attempted)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertTrue(replies.isEmpty)
    }

    private final class ModelBox { var model: SubtitleServicesModel? }

    private static let youtube = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=dQw4w9WgXcQ")

    @MainActor
    private func youtubeModel(privacy: @escaping () -> Bool = { false }, cancels: @escaping () -> Void = {},
                              send: @escaping SubtitleServicesModel.Request) -> SubtitleServicesModel {
        let source = Self.youtube
        return SubtitleServicesModel(
            source: source, mediaTitle: "A Talk", duration: 754, page: .generate, current: { source.location },
            privacy: privacy, attach: { _ in false }, cancelTranscription: cancels, send: send
        )
    }

    @MainActor
    func testYouTubeTranscriptionSendsOnlyTheYouTubeSourceAndFollowsTheJob() async throws {
        var actions: [String] = []
        let model = youtubeModel { data in
            let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
            XCTAssertEqual(request["youtube"] as? Bool, true)
            XCTAssertNil(request["media"])
            XCTAssertNil(request["jellyfin"])
            XCTAssertFalse(String(decoding: data, as: UTF8.self).contains("youtube.com"),
                           "the page stays in the core")
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "prepare":
                XCTAssertEqual(request["duration"] as? Double, 754)
                XCTAssertEqual(request["token"] as? String, "fixture")
                return .init(origin: "https://scribe.example.invalid", start: 0, end: 754)
            case "extract": return .init(ready: true)
            case "upload":
                XCTAssertEqual(request["audio"] as? String, "")
                return .init(job: 5, status: "queued")
            default: XCTFail(action); return .init()
            }
        }
        XCTAssertTrue(model.isYouTube)
        XCTAssertEqual(model.pages, [.generate, .scribe])
        XCTAssertEqual(model.displayName, "A Talk")
        await model.search()
        await model.suggest()
        XCTAssertTrue(actions.isEmpty, "a YouTube window never searches subtitle providers")
        model.server = "https://scribe.example.invalid"
        model.token = "fixture"
        await model.prepare()
        let plan = try XCTUnwrap(model.confirmation)
        XCTAssertEqual(plan.label, "Audio of this YouTube video")
        await model.generate(plan)
        XCTAssertEqual(actions, ["prepare", "extract", "upload"])
        XCTAssertEqual(model.job, "5")
        XCTAssertEqual(model.watching, 5)
        XCTAssertNil(model.problem)
    }

    @MainActor
    func testAVideoThatIsAtScribeIsNotSentAgainAndTheWindowLeavesTheJobToThePlayer() async throws {
        var actions: [String] = []
        var known = false
        let model = youtubeModel { request in
            let action = (try? JSONSerialization.jsonObject(with: request) as? [String: Any])?["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "prepare" where known: return .init(ready: false, known: 5)
            case "prepare": return .init(origin: "https://scribe.example.invalid", start: 0, end: 754)
            case "extract": return .init(ready: true)
            default: return .init(job: 5, remembered: true, status: "queued")
            }
        }
        model.server = "https://scribe.example.invalid"
        model.token = "fixture"
        await model.prepare()
        await model.generate(try XCTUnwrap(model.confirmation))
        XCTAssertNil(model.watching)
        XCTAssertTrue(model.note?.contains(SubtitleServicesModel.comesByItself(lasting: false)) == true)
        XCTAssertTrue(model.note?.contains("enter the token") == true)
        known = true
        actions = []
        await model.prepare()
        XCTAssertNil(model.confirmation, "nothing to confirm")
        XCTAssertEqual(actions, ["prepare"])
        XCTAssertTrue(model.note?.contains("Nothing is sent again") == true)
    }

    @MainActor
    func testAnUploadWithoutAnAnswerIsSentAgainOnlyByChoiceAndCanBeForgotten() async throws {
        var asked: [String] = []
        var forgotten = 0
        let source = Self.youtube
        let model = SubtitleServicesModel(
            source: source, mediaTitle: "A Talk", duration: 754, page: .generate, current: { source.location },
            privacy: { false }, attach: { _ in false }, forgetVideo: { forgotten += 1; return true },
            send: { data in
                let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
                let action = request["action"] as? String ?? ""
                let again = request["again"] as? Bool == true
                asked.append(again ? "again" : action)
                switch action {
                case "prepare": return again ? .init(origin: "https://scribe.example.invalid", start: 0, end: 754) : .init(doubt: "unsure", message: "Scribe may have this video.")
                case "extract": return .init(ready: true)
                case "upload": return .init(error: "Scribe may have received this video.", doubt: "unsure")
                default: return .init()
                }
            }
        )
        model.server = "https://scribe.example.invalid"
        model.token = "fixture"
        await model.sendAgain()
        XCTAssertTrue(asked.isEmpty, "there is no doubt yet")
        await model.prepare()
        XCTAssertNil(model.confirmation)
        XCTAssertTrue(model.inDoubt && model.isKnown)
        XCTAssertEqual(model.problem, "Scribe may have this video.", "in the words of the core")
        await model.sendAgain()
        XCTAssertEqual(asked, ["prepare", "again"])
        await model.generate(try XCTUnwrap(model.confirmation))
        XCTAssertTrue(model.inDoubt, "the answer was lost again")
        XCTAssertNil(model.unsent, "no way around the question")
        await model.forget()
        XCTAssertEqual(forgotten, 1)
        XCTAssertFalse(model.inDoubt || model.isKnown)
    }

    @MainActor
    func testAJobThatIsAcceptedAfterTheVideoChangedIsFollowed() async throws {
        let source = Self.youtube
        var current = source.location
        var followed: [[String]] = []
        let model = SubtitleServicesModel(
            source: source, mediaTitle: "A Talk", duration: 754, page: .generate, current: { current },
            privacy: { false }, attach: { _ in false }, sent: { followed.append([$0, $1]) },
            send: { data in
                let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
                switch request["action"] as? String {
                case "prepare": return .init(origin: "https://scribe.example.invalid", start: 0, end: 754)
                case "extract": return .init(ready: true)
                default:
                    current = "https://www.youtube.com/watch?v=aaaaaaaaaaa"
                    return .init(job: 5, remembered: true, status: "queued")
                }
            }
        )
        model.server = "https://scribe.example.invalid"
        model.token = "fixture"
        await model.prepare()
        await model.generate(try XCTUnwrap(model.confirmation))
        XCTAssertEqual(followed, [["https://scribe.example.invalid", "fixture"]])
    }

    @MainActor
    func testARefusedSoundIsTriedAgainWithoutAnotherConfirmationAsLongAsNothingWasSent() async throws {
        var actions: [String] = []
        var refuses = true
        var end = 754.0
        let model = youtubeModel { data in
            let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "prepare": return .init(origin: "https://scribe.example.invalid", start: 0, end: end)
            case "extract": return refuses ? .init(error: "YouTube did not give the audio.") : .init(ready: true)
            case "discard": return .init()
            case "upload": return .init(error: "The connection broke.")
            default: XCTFail(action); return .init()
            }
        }
        model.server = "https://scribe.example.invalid"
        model.token = "fixture"
        await model.tryAgain()
        XCTAssertTrue(actions.isEmpty, "nothing was confirmed yet")
        await model.prepare()
        await model.generate(try XCTUnwrap(model.confirmation))
        XCTAssertEqual(model.problem, "YouTube did not give the audio.")
        XCTAssertNotNil(model.unsent)
        XCTAssertNil(model.note)

        // Another length is not what the viewer agreed to.
        end = 900
        await model.tryAgain()
        XCTAssertEqual(model.confirmation?.end, 900)
        XCTAssertEqual(actions, ["prepare", "extract", "discard", "prepare"])

        model.confirmation = nil
        end = 754
        refuses = false
        actions = []
        await model.tryAgain()
        XCTAssertNil(model.confirmation)
        XCTAssertEqual(actions, ["prepare", "extract", "upload"])
        XCTAssertNil(model.unsent, "Scribe may have the audio now: the next time is confirmed again")

        refuses = true
        await model.prepare()
        await model.generate(try XCTUnwrap(model.confirmation))
        XCTAssertNotNil(model.unsent)
        model.token = "another account"
        XCTAssertNil(model.unsent)
    }

    @MainActor
    func testYouTubeTranscriptionInAPrivateSessionSendsNothing() async {
        var requests = 0
        let model = youtubeModel(privacy: { true }) { _ in requests += 1; return .init() }
        model.server = "https://scribe.example.invalid"
        model.token = "fixture"
        await model.prepare()
        XCTAssertNil(model.confirmation)
        await model.generate(.init(origin: "https://scribe.example.invalid", choice: nil, start: 0, end: 754, youtube: true))
        XCTAssertEqual(requests, 0)
    }

    @MainActor
    func testYouTubeTranscriptionWithoutAConfiguredRouteShowsTheError() async {
        var requests = 0
        let model = youtubeModel { _ in requests += 1; return .init() }
        XCTAssertFalse(model.configured)
        await model.prepare()
        XCTAssertEqual(model.problem, SubtitleServicesModel.notConfigured)
        XCTAssertNil(model.confirmation)
        XCTAssertEqual(requests, 0)
    }

    @MainActor
    func testCancelDuringTheYouTubeAudioFetchStopsTheCoreAndNeverUploads() async throws {
        var actions: [String] = []
        var cancels = 0
        var cancellableDuringUpload: Bool?
        let box = ModelBox()
        let model = youtubeModel(cancels: { cancels += 1 }) { data in
            let request = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "prepare": return .init(origin: "https://scribe.example.invalid", start: 0, end: 754)
            case "extract":
                if actions.filter({ $0 == "extract" }).count == 1 {
                    await MainActor.run { box.model?.cancelExtraction() }
                    return .init(error: SubtitleServicesModel.canceled)
                }
                return .init(ready: true)
            case "discard":
                XCTAssertEqual(request["youtube"] as? Bool, true)
                return .init()
            case "upload":
                cancellableDuringUpload = await MainActor.run { box.model?.cancellable }
                await MainActor.run { box.model?.cancelExtraction() }
                return .init(error: SubtitleServicesModel.canceled)
            default: XCTFail(action); return .init()
            }
        }
        box.model = model
        model.server = "https://scribe.example.invalid"
        model.token = "fixture"
        await model.prepare()
        let first = try XCTUnwrap(model.confirmation)
        await model.generate(first)
        XCTAssertEqual(actions, ["prepare", "extract", "discard"])
        XCTAssertEqual(cancels, 1, "Cancel reaches the running core fetch")
        XCTAssertEqual(model.job, "")

        // Cancel while the audio is being sent: the upload ends without a job.
        await model.prepare()
        let second = try XCTUnwrap(model.confirmation)
        await model.generate(second)
        XCTAssertEqual(Array(actions.suffix(3)), ["prepare", "extract", "upload"])
        XCTAssertEqual(cancellableDuringUpload, true)
        XCTAssertEqual(cancels, 2)
        XCTAssertEqual(model.problem, SubtitleServicesModel.canceled)
        XCTAssertNil(model.watching)
        XCTAssertEqual(model.job, "")
    }
}
