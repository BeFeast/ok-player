import Foundation
import XCTest
@testable import OKPlayerShell

/// Exercise both sides of the session ABI and the on-disk library with
/// libmpv decoding generated PCM. No application window or audio device.
final class SavedPlaylistPlaybackTests: XCTestCase {
    @MainActor
    func testEditedQueueSurvivesRelaunchAndPlaysTheSelectedOccurrence() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let profile = root.appendingPathComponent("config")
        try files.createDirectory(at: profile, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: profile.path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        let a = try makeTrack("A", seconds: 12, in: root)
        let b = try makeTrack("B", seconds: 13, in: root)
        let c = try makeTrack("C", seconds: 14, in: root)
        let other = try makeTrack("Unlisted", seconds: 15, in: root)
        let file = root.appendingPathComponent("Mix.m3u")
        try "#EXTM3U\nA.wav\nB.wav\nC.wav\nA.wav\n".write(to: file, atomically: true, encoding: .utf8)

        let mixID: UUID
        let singleID: UUID
        do {
            let client = try SessionClient(config: config)
            defer { client.close() }
            let store = SavedPlaylistStore(configDirectory: profile)
            let list = MediaSource(kind: .local, location: file.path)
            XCTAssertEqual(client.dispatch(.playlist(action: .open(sources: [list]))), .applied)
            await expectPlayback(client, source: a, seconds: 12, index: 0)
            XCTAssertEqual(client.dispatch(.playlist(action: .move(from: 3, to: 2))), .applied)
            let edited = try currentQueue(client)
            XCTAssertEqual(edited.items.map(\.source), [a, b, a, c])
            let copy = try SavedPlaylistQueue(playlist: edited, jellyfin: [])
            mixID = try await store.saveSnapshot(label: "Mix", entries: copy.entries)
            XCTAssertEqual(try currentQueue(client), edited)
            XCTAssertEqual(client.dispatch(.playlist(action: .clearQueue)), .applied)
            let single = try SavedPlaylistQueue(playlist: currentQueue(client), jellyfin: [])
            singleID = try await store.saveSnapshot(label: "Solo", entries: single.entries)
        }

        // Neither the source document nor the first session can supply the order.
        try files.removeItem(at: file)
        let client = try SessionClient(config: config)
        defer { client.close() }
        guard case .accepted = client.dispatch(.playlist(action: .openTitle(source: other))) else {
            return XCTFail("The independent playback did not start")
        }
        await expectPlayback(client, source: other, seconds: 15, index: 0)
        let before = try currentQueue(client)
        let store = SavedPlaylistStore(configDirectory: profile)
        let model = SavedPlaylistsModel()
        model.isPrivate = false
        model.playlists = try await store.load()
        let mix = try XCTUnwrap(model.playlists.first { $0.id == mixID })
        let solo = try XCTUnwrap(model.playlists.first { $0.id == singleID })
        model.play = { playlist, index in
            do {
                let command = try SavedPlaylistQueue.command(playlist, at: index, streams: [])
                guard case .accepted = client.dispatch(command) else {
                    return XCTFail("The session rejected a saved queue")
                }
            } catch { XCTFail("Could not reopen a local playlist: \(error)") }
        }
        model.select(mix)
        XCTAssertEqual(model.selection, mix)
        XCTAssertEqual(try currentQueue(client), before)
        XCTAssertEqual(client.store.snapshot.source, other)
        model.start(mix, at: 2)
        await expectPlayback(client, source: a, seconds: 12, index: 2)
        XCTAssertEqual(try currentQueue(client).items.map(\.source), [a, b, a, c])
        XCTAssertEqual(client.dispatch(.playlist(action: .queue(sources: [other], mode: .append))), .applied)
        XCTAssertEqual(try currentQueue(client).currentIndex, 2)
        XCTAssertEqual(client.dispatch(.playlist(action: .queue(sources: [other], mode: .playNext))), .applied)
        let inserted = try currentQueue(client)
        XCTAssertEqual(inserted.currentIndex, 2)
        XCTAssertEqual(inserted.items.map(\.source), [a, b, a, other, c])
        guard inserted.currentIndex == 2 else { return }
        guard case .accepted = client.dispatch(.playlist(action: .next)) else {
            return XCTFail("Could not advance past the repeated track")
        }
        await expectPlayback(client, source: other, seconds: 15, index: 3)
        guard case .accepted = client.dispatch(.playlist(action: .next)) else {
            return XCTFail("Could not continue after Play Next")
        }
        await expectPlayback(client, source: c, seconds: 14, index: 4)
        model.start(solo)
        XCTAssertFalse(try currentQueue(client).scanning)
        await expectPlayback(client, source: a, seconds: 12, index: 0)
        XCTAssertEqual(try currentQueue(client).items.map(\.source), [a])
        let persisted = try await store.load()
        XCTAssertEqual(persisted, model.playlists)
    }

    @MainActor
    func testNormalRelaunchAwaitsPlayAtTheSecondOccurrenceWithBothInsertions() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try files.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        var tracks = try (1...48).map { try makeTrack("Song \($0)", seconds: $0 == 4 ? 120 : 10, in: root) }
        tracks[26] = tracks[3]
        let before: PlaylistState
        do {
            var first = config
            first.mpvOptions.append(MpvOption(name: "pause", value: "yes"))
            let client = try SessionClient(config: first)
            defer { client.close() }
            let player = PlayerApp()
            player.client = client
            player.settings = PlayerSettings(updateDefaults: nil)
            player.system = SystemIntegration(session: { _ in .noOp }, open: { _ in },
                                              nowPlayingCenter: RecordingNowPlayingCenter(),
                                              remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                              recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
            player.connectLaunch(client, arguments: [], normalProfile: true)
            guard case .accepted = client.dispatch(.playlist(action: .openSaved(sources: tracks, index: 26))) else {
                return XCTFail("Opening occurrence 27 failed")
            }
            await expectPause(client, at: 0)
            XCTAssertEqual(client.dispatch(.playlist(action: .setRepeat(mode: .all))), .applied)
            XCTAssertEqual(client.dispatch(.playlist(action: .setShuffle(enabled: true, seed: 17))), .applied)
            XCTAssertEqual(client.dispatch(.playlist(action: .setAutoAdvance(enabled: false))), .applied)
            for track in [tracks[47], tracks[46]] {
                XCTAssertEqual(client.dispatch(.playlist(action: .queue(sources: [track], mode: .playNext))), .applied)
            }
            client.dispatch(.seek(seconds: 77, mode: .absolute, precision: .exact))
            await expectPause(client, at: 77)
            before = try currentQueue(client)
            XCTAssertEqual(before.currentIndex, 26)
            XCTAssertEqual(before.items.count, 48)
            player.shutdown()
            XCTAssertNil(client.handle)
        }

        let client = try SessionClient(config: config)
        defer { client.close() }
        let app = PlayerApp()
        app.connectLaunch(client, arguments: [], normalProfile: true)
        await expectPause(client, at: 77)
        XCTAssertEqual(try currentQueue(client), before)
        XCTAssertTrue(before.shuffle)
        XCTAssertEqual(before.repeat, .all)
        XCTAssertEqual(client.dispatch(.playlist(action: .setAutoAdvance(enabled: false))), .noOp)
        XCTAssertEqual(client.store.snapshot.source, tracks[26])
        try await Task.sleep(nanoseconds: 300_000_000)
        XCTAssertEqual(client.store.snapshot.status, .paused)
        XCTAssertEqual(try XCTUnwrap(client.store.snapshot.timePos), 77, accuracy: 0.1)
        client.dispatch(.setPaused(paused: false))
        await expectPlayback(client, source: tracks[26], seconds: 120, index: 26)
        for (index, track) in [(27, tracks[46]), (28, tracks[47])] {
            client.dispatch(.playlist(action: .next))
            await expectPlayback(client, source: track, seconds: 10, index: index)
        }
    }

    @MainActor
    func testPrivateSwitchReturnsToTheSameOccurrencePaused() async throws {
        try await privateSwitch(.close)
    }

    @MainActor
    func testLibraryBrowserLeavesTheReopenedVideoPausedWithAStaleGuestPlaylist() async throws {
        try await privateSwitch(.advance)
    }

    @MainActor
    func testPrivateUpNextEditsAreDiscardedWithoutReopeningTheLocalVideo() async throws {
        try await privateSwitch(.edit)
    }

    private enum PrivateChange { case close, advance, edit }

    @MainActor
    private func privateSwitch(_ change: PrivateChange) async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try files.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null"),
                         MpvOption(name: "pause", value: "yes")])
        let client = try SessionClient(config: config)
        defer { client.close() }
        let a = try makeTrack("A", seconds: 120, in: root)
        let b = try makeTrack("B", seconds: 90, in: root)
        guard case .accepted = client.dispatch(.playlist(action: .openSaved(sources: [a, b, a, b], index: 2))) else {
            return XCTFail("Could not open the second occurrence")
        }
        await expectPause(client, at: 0)
        client.dispatch(.seek(seconds: 37, mode: .absolute, precision: .exact))
        await expectPause(client, at: 37)
        if change == .edit { client.dispatch(.playlist(action: .setRepeat(mode: .all))) }
        let before = try currentQueue(client)
        XCTAssertEqual(before.currentIndex, 2)
        let app = PlayerApp()
        app.client = client
        func applySwitch(_ enabled: Bool) {
            let event = Event.history(event: .privateSession(enabled: enabled))
            app.updateViewing(client.store, batch: EventBatch(schemaVersion: 1, events: [event]))
        }
        XCTAssertEqual(client.dispatch(.history(action: .setPrivate(enabled: true))), .history(result: .done))
        switch change {
        case .close:
            client.dispatch(.close)
            guard case .snapshot(let closed)? = client.query(.snapshot) else { return XCTFail("No snapshot") }
            XCTAssertNil(closed.source)
            XCTAssertTrue(try currentQueue(client).items.isEmpty)
        case .advance:
            applySwitch(true)
            XCTAssertEqual(client.store.snapshot.source, a)
            client.dispatch(.seek(seconds: 119.5, mode: .absolute, precision: .exact))
            await expectPause(client, at: 119.5)
            client.dispatch(.setPaused(paused: false))
            await expectPlayback(client, source: b, seconds: 90, index: 3)
        case .edit:
            applySwitch(true)
            XCTAssertEqual(client.store.snapshot.source, a)
            XCTAssertEqual(try currentQueue(client).guest, true)
            client.dispatch(.playlist(action: .remove(index: 0)))
            client.dispatch(.playlist(action: .playNext(index: 0)))
            client.dispatch(.playlist(action: .setShuffle(enabled: true, seed: 9)))
            client.dispatch(.playlist(action: .setRepeat(mode: .one)))
            XCTAssertTrue(try currentQueue(client).shuffle)
            client.dispatch(.playlist(action: .clearQueue))
            XCTAssertEqual(try currentQueue(client).items.map(\.source), [a])
            let extra = try makeTrack("Private", seconds: 30, in: root)
            client.dispatch(.playlist(action: .queue(sources: [extra], mode: .playNext)))
            let added = expectation(description: "Private Play Next completed")
            func checkAdded() {
                guard client.store.playlist.items.map(\.source) == [a, extra] else { return }
                client.onBatch = nil
                added.fulfill()
            }
            client.onBatch = { _ in checkAdded() }
            checkAdded()
            await fulfillment(of: [added], timeout: 5)
            client.onBatch = nil
            client.dispatch(.seek(seconds: 64, mode: .absolute, precision: .exact))
            await expectPause(client, at: 64)
        }
        XCTAssertEqual(client.dispatch(.history(action: .setPrivate(enabled: false))), .history(result: .done))
        if change == .edit {
            applySwitch(false)
            guard case .snapshot(let live)? = client.query(.snapshot) else { return XCTFail("No snapshot") }
            XCTAssertEqual(live.source, a)
            XCTAssertEqual(live.status, .paused)
            XCTAssertEqual(try XCTUnwrap(live.timePos), 64, accuracy: 0.1)
            XCTAssertEqual(try currentQueue(client), before)
            let saved = try await app.captureSavedPlaylistQueue()
            XCTAssertEqual(saved.entries.map(\.source), before.items.map { .local(path: $0.source.location) })
            return
        }
        if client.store.snapshot.status != .paused || client.store.snapshot.source != a
            || abs((client.store.snapshot.timePos ?? 0) - 37) >= 0.1 {
            await expectPause(client, at: 37)
        }
        if change == .advance {
            // The public snapshot has arrived, but the playlist event is still behind it.
            client.store.replace(playlist: PlaylistState(guest: true))
            applySwitch(false)
        }
        guard case .snapshot(let live)? = client.query(.snapshot) else { return XCTFail("No snapshot") }
        XCTAssertEqual(live.status, .paused)
        XCTAssertEqual(try XCTUnwrap(live.timePos), 37, accuracy: 0.1)
        XCTAssertEqual(client.store.snapshot.source, a)
        XCTAssertEqual(try currentQueue(client), before)
    }

    @MainActor
    func testLeavingPrivateDoesNotSaveTheGuestQueueForRelaunch() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try files.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null"),
                         MpvOption(name: "pause", value: "yes")])
        let guest = try makeTrack("Guest", seconds: 120, in: root)
        do {
            let client = try SessionClient(config: config)
            defer { client.close() }
            XCTAssertEqual(client.dispatch(.history(action: .setPrivate(enabled: true))), .history(result: .done))
            guard case .accepted = client.dispatch(.playlist(action: .openTitle(source: guest, resumeFrom: 77))) else {
                return XCTFail("Private open failed")
            }
            await expectPause(client, at: 77)
            XCTAssertEqual(client.dispatch(.history(action: .setPrivate(enabled: false))), .history(result: .done))
            let queue = try currentQueue(client)
            XCTAssertEqual(queue.guest, true)
            XCTAssertEqual(client.store.playlist.guest, true)
            XCTAssertThrowsError(try SavedPlaylistQueue(playlist: queue, jellyfin: [])) { error in
                XCTAssertEqual(error as? SavedPlaylistQueue.Failure, .privacy)
            }
            client.dispatch(.closeForQuit())
        }
        let client = try SessionClient(config: config)
        defer { client.close() }
        XCTAssertEqual(client.dispatch(.restoreQueue), .noOp)
        XCTAssertNil(client.store.snapshot.source)
        XCTAssertTrue(try currentQueue(client).items.isEmpty)
    }

    @MainActor
    private func expectPause(_ client: SessionClient, at seconds: Double) async {
        let ready = expectation(description: "Paused at \(seconds) seconds")
        let store = client.store
        var complete = false
        client.onBatch = { _ in
            let snapshot = store.snapshot
            XCTAssertNotEqual(snapshot.status, .playing, "No playback before Play")
            guard !complete, snapshot.status == .paused,
                  abs((snapshot.timePos ?? 0) - seconds) < 0.1 else { return }
            complete = true
            ready.fulfill()
        }
        defer { client.onBatch = nil }
        await fulfillment(of: [ready], timeout: 5)
        XCTAssertNil(store.lastError)
    }

    @MainActor
    func testYouTubeTitlesSurviveQueueEditsReplacementAndReopen() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let profile = root.appendingPathComponent("config")
        try files.createDirectory(at: profile, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: profile.path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        // Keep the generated file current throughout. No extractor or network is needed.
        let track = try makeTrack("Local", seconds: 30, in: root)
        let local = SavedPlaylistEntry(label: "Local.wav", source: .local(path: track.location))
        let first = SavedPlaylistEntry(label: "Overture — 春", source: .youtube(
            url: "https://www.youtube.com/watch?v=fixture0001"))
        let last = SavedPlaylistEntry(label: "Finale", source: .youtube(
            url: "https://www.youtube.com/watch?v=fixture0002"))
        let id: UUID
        do {
            let store = SavedPlaylistStore(configDirectory: profile)
            id = try await store.saveSnapshot(label: "Concert", entries: [local, first, last, first])
            let saved = try await store.load()
            let original = try XCTUnwrap(saved.first)
            let client = try SessionClient(config: config)
            defer { client.close() }
            let command = try SavedPlaylistQueue.command(original, at: 0, streams: [])
            guard case .accepted = client.dispatch(command) else { return XCTFail("Open failed") }
            XCTAssertEqual(client.dispatch(.playlist(action: .move(from: 2, to: 1))), .applied)
            guard case .queueView(let view)? = client.query(.queueView) else { return XCTFail("Missing Up Next") }
            XCTAssertEqual(view.rows.dropFirst().map(\.title), [last.label, first.label, first.label])
            let copy = try SavedPlaylistQueue(playlist: currentQueue(client), jellyfin: [])
            XCTAssertEqual(copy.entries, [local, last, first, first])
            try await store.replaceSnapshot(id: id, entries: copy.entries)
        }
        let reloaded = try await SavedPlaylistStore(configDirectory: profile).load()
        let replaced = try XCTUnwrap(reloaded.first { $0.id == id })
        XCTAssertEqual(replaced.content, .snapshot(entries: [local, last, first, first]))
        let client = try SessionClient(config: config)
        defer { client.close() }
        let command = try SavedPlaylistQueue.command(replaced, at: 0, streams: [])
        guard case .accepted = client.dispatch(command) else { return XCTFail("Reopen failed") }
        XCTAssertEqual(try currentQueue(client).items.dropFirst().map(\.title), [last.label, first.label, first.label])
    }

    private func currentQueue(_ client: SessionClient) throws -> PlaylistState {
        guard case .playlist(let playlist)? = client.query(.playlist) else {
            throw SessionClientError(description: "The session did not return its current playlist")
        }
        return playlist
    }

    @MainActor
    private func expectPlayback(_ client: SessionClient, source: MediaSource, seconds: Double, index: Int) async {
        let ready = expectation(description: "Playback advanced on the \(seconds)-second track at index \(index)")
        let store = client.store
        var complete = false
        client.onBatch = { _ in
            let snapshot = store.snapshot
            guard !complete, store.playlist.currentIndex == index, snapshot.source == source,
                  snapshot.status == .playing, let duration = snapshot.duration, abs(duration - seconds) < 0.1,
                  let position = snapshot.timePos, position > 0.05 else { return }
            complete = true
            ready.fulfill()
        }
        defer { client.onBatch = nil }
        await fulfillment(of: [ready], timeout: 5)
        XCTAssertNil(store.lastError)
    }

    private func makeTrack(_ name: String, seconds: UInt32, in root: URL) throws -> MediaSource {
        let url = root.appendingPathComponent(name + ".wav")
        let samples = seconds * 8_000
        var wave = Data()
        func append(_ value: UInt32) {
            var field = value.littleEndian
            withUnsafeBytes(of: &field) { wave.append(contentsOf: $0) }
        }
        wave.append(contentsOf: "RIFF".utf8)
        append(36 + samples)
        wave.append(contentsOf: "WAVEfmt ".utf8)
        append(16)
        wave.append(contentsOf: [1, 0, 1, 0])
        append(8_000)
        append(8_000)
        wave.append(contentsOf: [1, 0, 8, 0])
        wave.append(contentsOf: "data".utf8)
        append(samples)
        wave.append(Data(repeating: 128, count: Int(samples)))
        try wave.write(to: url)
        return MediaSource(kind: .local, location: url.path)
    }
}
