import COKPCore
import Foundation
import Observation

enum MusicQueueEdit: String {
    case playNext, moveToEnd, remove
}

enum MusicPrimaryPause {
    case idle, paused, waiting(MediaSource), unavailable
}

struct MusicSnapshot: Decodable {
    let index: Int
    let next: Int?
    let position: Double?
    let paused, failed, finished: Bool
    let codec: String?
    var prepared: Int?
    var order: [Int]?
    /// Why the song stopped before its end. It waits at `position` for a new stream of its own.
    var broken: String?
}

protocol MusicDecoding: AnyObject {
    func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double)
    func stop(_ completion: @escaping () -> Void)
    func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void)
    func discard(_ stream: String)
}

extension MusicDecoding {
    /// Give back a stream that nobody plays. It opens once, and would wait for that otherwise.
    func discard(_ stream: String) { stream.withCString { okp_music_discard($0) } }
}

enum MusicFreeze {
    case reply(MusicSnapshot?)
    case timedOut
}

protocol MusicResuming: MusicDecoding {
    func freeze() -> MusicFreeze
    func openPaused(_ stream: String, index: Int, count: Int, position: Double, volume: Double)
}

struct AlbumReturn: Codable, Equatable {
    let profile: String
    let path, songs: [String]
    let index: Int
    let position: Double
    let parked, canReturn: Bool
}

/// The decoder has its own serial worker. Artwork and album requests may take
/// seconds on a remote server and must never delay Pause or Seek.
final class MusicDecoder: MusicResuming {
    private let worker: DispatchQueue
    private var handle: OpaquePointer?

    init(worker: DispatchQueue = DispatchQueue(label: "OKPlayer.Album", qos: .userInitiated)) {
        self.worker = worker
    }

    deinit { okp_music_free(handle) }

    func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) {
        worker.async { [self] in
            okp_music_free(handle)
            handle = stream.withCString { okp_music_new($0, UInt(index), UInt(count), silent, volume) }
        }
    }

    func freeze() -> MusicFreeze {
        // Serialize with pending edits, seeks and automatic advancement, ahead of stop.
        var snapshot: MusicSnapshot?
        let pause = DispatchWorkItem { [self] in
            snapshot = execute(["op": "pause", "paused": true])
        }
        worker.async(execute: pause)
        // Leave time for persistence and the session switch. Only read the result
        // after completion. A late pause stays ahead of stop on the serial queue.
        guard pause.wait(timeout: .now() + .milliseconds(350)) == .success else { return .timedOut }
        return .reply(snapshot)
    }

    func openPaused(_ stream: String, index: Int, count: Int, position: Double, volume: Double) {
        worker.async { [self] in
            okp_music_free(handle)
            handle = stream.withCString { okp_music_open_paused($0, UInt(index), UInt(count), position, volume) }
        }
    }

    func stop(_ completion: @escaping () -> Void) {
        worker.async { [self] in
            okp_music_free(handle)
            handle = nil
            DispatchQueue.main.async { completion() }
        }
    }

    func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) {
        worker.async { [self] in
            let state = execute(command)
            DispatchQueue.main.async { reply(state) }
        }
    }

    private func execute(_ command: [String: Any]) -> MusicSnapshot? {
        guard let handle, let bytes = try? JSONSerialization.data(withJSONObject: command),
              let raw = String(decoding: bytes, as: UTF8.self).withCString({ okp_music_request(handle, $0) }) else { return nil }
        defer { okp_string_free(raw) }
        return try? JSONDecoder().decode(MusicSnapshot.self, from: Data(String(cString: raw).utf8))
    }
}

/// A browsing selection never owns the playing queue. Keep the original
/// objects so a delayed response cannot select a same-ID song after sign-out.
@Observable
final class JellyfinMusicSession {
    var root: JellyfinDirectory?
    var playing: JellyfinDirectory?
    @ObservationIgnored var onPresenceChange: (Bool) -> Void = { _ in }
    @ObservationIgnored var onTransportChange: () -> Void = {}
    var track: JellyfinNode? {
        didSet {
            if (oldValue == nil) != (track == nil) { onPresenceChange(track != nil) }
            if oldValue !== track { onTransportChange() }
        }
    }
    private(set) var parkedTrack: JellyfinNode?
    private var editedQueue: [JellyfinNode]?
    var queue: [JellyfinNode] { editedQueue ?? playing?.entries ?? [] }
    var position: Double = 0
    var paused = false {
        didSet { if oldValue != paused { onTransportChange() } }
    }
    var loading = false
    var error: String?
    /// The connection was lost in the middle of the song, or why Retry came to nothing.
    private(set) var breakMessage: String? {
        didSet { if (oldValue == nil) != (breakMessage == nil) { onBreakChange(breakMessage != nil) } }
    }
    private(set) var retrying = false
    @ObservationIgnored var onBreakChange: (Bool) -> Void = { _ in }
    var canReturn = false
    var level: Double = 100
    @ObservationIgnored var updateVolume: ((Double) -> Void)?
    @ObservationIgnored var suspendPlayer: () -> MusicPrimaryPause = { .idle }
    @ObservationIgnored var schedulePauseTimeout: (@escaping () -> Void) -> Void = { timeout in
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { timeout() }
    }
    @ObservationIgnored var scheduleOpenTimeout: (@escaping () -> Void) -> Void = { timeout in
        DispatchQueue.main.asyncAfter(deadline: .now() + 15) { timeout() }
    }
    @ObservationIgnored private var confirmingOpen = false
    @ObservationIgnored private var awaitingPause: (source: MediaSource, start: () -> Void)?
    @ObservationIgnored private var resumingSource: MediaSource?
    @ObservationIgnored var restorePlayer: () -> Void = {}
    @ObservationIgnored var volume: () -> Double = { 100 }
    @ObservationIgnored var decoder: MusicDecoding = MusicDecoder()
    @ObservationIgnored private var parking = false
    @ObservationIgnored private var request = 0
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var requestedNext: Int?
    /// The stream of a song that waits for the video to pause.
    @ObservationIgnored private var waitingStream: String?
    @ObservationIgnored private var pending: (JellyfinDirectory, JellyfinDirectory, JellyfinNode?)?
    /// The list that was chosen last, until its song opens.
    @ObservationIgnored private var starting: (root: JellyfinDirectory, page: JellyfinDirectory)?
    /// Why the list that plays is closed. It plays on only until the start of another one ends.
    @ObservationIgnored private var closedMessage: String?
    @ObservationIgnored private var awaitingPlayback = false
    private(set) var recentAlbums: [JellyfinLibrary.HomeItem] = []

    func clearRecentAlbums() {
        awaitingPlayback = false
        recentAlbums = []
    }

    func cancelStart() {
        resetStart()
        endClosed()
    }

    /// Whatever was asked for before is of no interest any more, and so its answer ends nothing either.
    private func newGeneration() {
        generation &+= 1
        confirmingOpen = false
        retrying = false
    }

    private func discard(_ reply: JellyfinReply) {
        if let stream = reply.stream { decoder.discard(stream) }
    }

    private func discardWaitingStream() {
        if let waitingStream { decoder.discard(waitingStream) }
        waitingStream = nil
    }

    private func resetStart() {
        request &+= 1
        awaitingPause = nil
        discardWaitingStream()
        pending = nil
        starting = nil
        loading = false
    }

    /// The start that was to replace a closed list came to nothing, so that list ends now.
    private func endClosed() {
        guard let closedMessage else { return }
        let reason = error ?? closedMessage
        stop(keepingReturn: true)
        error = reason
    }

    /// End what needs a folder that the server refuses. Returns whether something was playing or
    /// starting from it.
    func withdraw(_ closed: (_ root: JellyfinNode, _ folder: JellyfinNode) -> Bool, message: String) -> Bool {
        recentAlbums.removeAll { closed($0.root, $0.node) }
        if let root, let playing, closed(root.node, playing.node) { closedMessage = message }
        var ended = false
        if loading, let starting {
            // A start from another folder replaces the closed list by itself.
            guard closed(starting.root.node, starting.page.node) else { return false }
            resetStart()
            ended = true
        }
        if closedMessage != nil {
            stop(keepingReturn: true)
            ended = true
        }
        return ended
    }

    func stop(keepingReturn: Bool = false, then completion: (() -> Void)? = nil) {
        resetStart()
        closedMessage = nil
        awaitingPlayback = false
        resumingSource = nil
        newGeneration()
        let hadPlayer = playing != nil
        parking = false
        parkedTrack = nil
        editedQueue = nil
        if !keepingReturn { canReturn = false }
        playing = nil
        track = nil
        root = nil
        error = nil
        mend()
        requestedNext = nil
        position = 0
        paused = false
        if hadPlayer {
            decoder.stop { [weak self, epoch = generation] in
                if self?.generation == epoch { completion?() }
            }
        } else {
            completion?()
        }
    }

    func freeze(profile: String, path: [String]) -> AlbumReturn? {
        guard track != nil || parkedTrack != nil, let playing, let decoder = decoder as? MusicResuming else { return nil }
        let result = decoder.freeze()
        if case .timedOut = result {
            // The last acknowledged queue already reflects edits and removals.
            let songs = queue
            guard let current = track ?? parkedTrack,
                  let index = songs.firstIndex(where: { $0 === current }) else { return nil }
            return AlbumReturn(profile: profile, path: path, songs: songs.map(\.id),
                               index: index, position: position, parked: parkedTrack != nil, canReturn: canReturn)
        }
        guard case .reply(let state?) = result, state.paused, !state.failed, !state.finished,
              let order = state.order, let index = order.firstIndex(of: state.index),
              order.allSatisfy({ playing.entries.indices.contains($0) }) else { return nil }
        return AlbumReturn(profile: profile, path: path, songs: order.map { playing.entries[$0].id },
                           index: index, position: state.position ?? 0, parked: parkedTrack != nil, canReturn: canReturn)
    }

    var recoveryTurn: Int { request }

    func restore(_ album: AlbumReturn, index: Int, root grid: JellyfinDirectory, page: JellyfinDirectory,
                 library: JellyfinLibrary, turn: Int) {
        guard let decoder = decoder as? MusicResuming, request == turn, playing == nil, !loading,
              page.entries.indices.contains(index) else { return }
        let song = page.entries[index]
        library.requestSong(root: grid, album: page.node, track: song) { [weak self, weak library] reply in
            guard let self, let stream = reply.stream else { return }
            guard let library, request == turn, playing == nil, !loading,
                  library.pendingAlbum() == album else { discard(reply); return }
            newGeneration()
            // Reserve the decoder so stop() also cancels an open still on its worker.
            playing = page
            level = volume()
            decoder.openPaused(stream, index: index, count: page.entries.count,
                               position: album.position, volume: level)
            let epoch = generation
            confirmingOpen = true
            // The deadline also covers a state request that never calls back.
            scheduleOpenTimeout { [weak self] in
                guard let self, generation == epoch, confirmingOpen else { return }
                stop()
            }
            confirmOpen(album, index: index, root: grid, library: library, epoch: epoch)
        }
    }

    /// loadfile is asynchronous. Even a parked track needs a state read before
    /// it can consume the checkpoint, since it has no regular transport poll.
    private func confirmOpen(_ album: AlbumReturn, index: Int, root grid: JellyfinDirectory,
                             library: JellyfinLibrary, epoch: Int) {
        decoder.send(["op": "state"]) { [weak self, weak library] state in
            guard let self, let library, generation == epoch, let playing else { return }
            guard let state, !state.failed, !state.finished, state.broken == nil,
                  state.index == index, library.pendingAlbum() == album else {
                stop()
                return
            }
            guard state.paused, state.codec?.isEmpty == false else {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self, weak library] in
                    guard let self, let library, generation == epoch else { return }
                    confirmOpen(album, index: index, root: grid, library: library, epoch: epoch)
                }
                return
            }
            confirmingOpen = false
            position = album.position
            paused = true
            root = grid
            canReturn = album.canReturn
            let song = playing.entries[index]
            if album.parked { parkedTrack = song } else { track = song }
            library.forgetAlbum()
            if !album.parked { poll(library) }
        }
    }

    func start(_ page: JellyfinDirectory, from song: JellyfinNode?, in grid: JellyfinDirectory,
               library: JellyfinLibrary) {
        guard !parking else { return }
        if let song, !page.entries.contains(where: { $0 === song }) { return }
        resetStart()
        error = nil
        loading = true
        pending = (grid, page, song)
        starting = (grid, page)
        // While the list is read again the core does not grant all of its songs.
        if page.nextOffset != nil { library.loadMore(page) }
        else if !page.renewing { ready(page, library: library) }
    }

    /// Whether the music plays from this list, or is about to. The core grants its songs by the rows that it
    /// has read, and the decoder counts them, so the list stays as it is until the music is over.
    func uses(_ list: JellyfinNode) -> Bool {
        [playing, pending?.1, loading ? starting?.page : nil].contains { $0?.node.id == list.id }
    }

    /// Whether a start is waiting for every page of this list to arrive.
    func awaits(_ page: JellyfinDirectory) -> Bool { pending?.1 === page }

    func ready(_ page: JellyfinDirectory, library: JellyfinLibrary) {
        guard let (grid, requestedPage, song) = pending, requestedPage === page else { return }
        pending = nil
        // A playlist or folder can mix videos and subfolders with its songs.
        // Queue only the songs, in the order the server listed them.
        let queue: JellyfinDirectory
        if page.entries.allSatisfy(\.playableTrack) {
            queue = page
        } else {
            let songs = JellyfinDirectory(page.node)
            songs.entries = page.entries.filter(\.playableTrack)
            songs.nextOffset = nil
            queue = songs
        }
        // The chosen row can be a new object by now: the list was read again while the start waited.
        guard page.error == nil, page.nextOffset == nil,
              let index = song.map({ song in queue.entries.firstIndex { $0.id == song.id } }) ?? queue.entries.indices.first
        else {
            loading = false
            error = page.error ?? "This album has no available songs."
            endClosed()
            return
        }
        let first = queue.entries[index]
        library.requestSong(root: grid, album: queue.node, track: first) {
            [weak self, weak library, token = request] reply in
            guard let self else { return }
            guard let library, token == request else { discard(reply); return }
            loading = false
            guard let stream = reply.stream, stream.hasPrefix("okpjellyfin://") else {
                error = reply.error ?? "Could not open the original recording."
                endClosed()
                return
            }
            waitingStream = stream
            afterPrimaryPause { [weak self, weak library] in
                guard let self, let library else { return }
                waitingStream = nil
                // Opening replaces the decoder on its worker. Do not briefly
                // hide the transport or close Up Next between two songs.
                newGeneration()
                requestedNext = nil
                editedQueue = nil
                parkedTrack = nil
                mend()
                position = 0
                paused = false
                root = grid
                playing = queue
                starting = nil
                closedMessage = nil
                awaitingPlayback = !library.privateSession
                level = volume()
                track = first
                decoder.open(stream, index: index, count: queue.entries.count, silent: false, volume: level)
                poll(library)
                library.albumAppeared(page.node)
            }
        }
    }

    /// An accepted pause only means that the command reached the main
    /// player. Do not start the other decoder until its source is silent.
    private func afterPrimaryPause(_ start: @escaping () -> Void) {
        if track != nil { start(); return }
        if let source = resumingSource {
            // The last paused snapshot predates the movie's resume command.
            // Only ask for a new pause after that resume reaches the decoder.
            loading = true
            awaitingPause = (source, start)
            return
        }
        switch suspendPlayer() {
        case .idle:
            canReturn = false
            start()
        case .paused:
            canReturn = true
            start()
        case .unavailable:
            discardWaitingStream()
            error = "Could not pause the current video. Try again."
            endClosed()
        case .waiting(let source):
            loading = true
            awaitingPause = (source, start)
            schedulePauseTimeout { [weak self, token = request] in
                guard let self, request == token, awaitingPause != nil else { return }
                cancelStart()
                error = "The video did not pause in time. Try again."
            }
        }
    }

    func primaryWillResume(_ source: MediaSource) {
        resumingSource = source
        schedulePauseTimeout { [weak self, epoch = generation] in
            guard let self, generation == epoch, resumingSource == source else { return }
            resumingSource = nil
            if awaitingPause != nil {
                cancelStart()
                error = "The video did not resume in time. Try again."
            }
        }
    }

    func primaryChanged(_ snapshot: SessionSnapshot) {
        if let source = resumingSource {
            if snapshot.source == source && snapshot.status == .paused { return }
            resumingSource = nil
            if let handoff = awaitingPause, snapshot.source == source, snapshot.status == .playing {
                awaitingPause = nil
                loading = false
                afterPrimaryPause(handoff.start)
                return
            }
        }
        guard let handoff = awaitingPause else { return }
        guard snapshot.source == handoff.source, snapshot.status == .playing || snapshot.status == .paused else {
            cancelStart()
            error = "Playback changed before the album could start."
            return
        }
        guard snapshot.status == .paused else { return }
        awaitingPause = nil
        loading = false
        canReturn = true
        handoff.start()
    }

    /// Suspend the album in place. The worker may have already changed
    /// songs or accepted a queue edit since the last UI poll.
    func returnToPlayer() {
        guard canReturn, !parking else { return }
        cancelStart()
        guard track != nil else {
            canReturn = false
            restorePlayer()
            return
        }
        parking = true
        newGeneration()
        requestedNext = nil
        decoder.send(["op": "pause", "paused": true]) { [weak self, epoch = generation] state in
            guard let self, epoch == generation else { return }
            parking = false
            guard let state, state.paused, apply(state) else {
                stop(then: restorePlayer)
                return
            }
            canReturn = false
            parkedTrack = track
            track = nil
            restorePlayer()
        }
    }

    func resume(in library: JellyfinLibrary, whenReady: @escaping () -> Void) {
        guard let song = parkedTrack, track == nil, playing != nil, root != nil, awaitingPause == nil else { return }
        cancelStart()
        guard playing != nil else { return }
        error = nil
        afterPrimaryPause { [weak self, weak library] in
            guard let self, let library else { return }
            newGeneration()
            parkedTrack = nil
            track = song
            library.syncMusicVolume()
            command(["op": "pause", "paused": false], library: library, pollAgain: true)
            whenReady()
        }
    }

    func edit(_ song: JellyfinNode, _ edit: MusicQueueEdit, in library: JellyfinLibrary) {
        guard !loading, let track, let playing, track !== song,
              queue.contains(where: { $0 === song }),
              let current = playing.entries.firstIndex(where: { $0 === track }),
              let target = playing.entries.firstIndex(where: { $0 === song }) else { return }
        command(["op": "edit", "action": edit.rawValue, "current": current, "target": target], library: library)
    }

    private func apply(_ state: MusicSnapshot) -> Bool {
        guard !state.failed, !state.finished, let entries = playing?.entries,
              entries.indices.contains(state.index) else { return false }
        if let order = state.order {
            guard order.allSatisfy({ entries.indices.contains($0) }),
                  order.contains(state.index) else { return false }
            let updated = order.map { entries[$0] }
            if !queue.elementsEqual(updated, by: { $0 === $1 }) {
                editedQueue = updated
                onTransportChange()
            }
        }
        if track !== entries[state.index] {
            position = 0
            track = entries[state.index]
        }
        if let time = state.position, time.isFinite, time >= 0 { position = time }
        paused = state.paused
        if let reason = state.broken {
            if breakMessage == nil {
                // One message is enough, and the next song could not be prepared either. What fails
                // later is about something else.
                error = nil
                breakMessage = reason
            }
        } else {
            mend()
        }
        return true
    }

    private func mend() {
        breakMessage = nil
        retrying = false
    }

    /// Go on in the song that broke off, where it stopped. It needs a stream of its own again.
    func retry(in library: JellyfinLibrary) {
        guard breakMessage != nil, !retrying, !parking, let track, let playing, let root else { return }
        retrying = true
        library.requestSong(root: root, album: playing.node, track: track) {
            [weak self, weak library, epoch = generation] reply in
            guard let self else { return }
            guard let library, epoch == generation, breakMessage != nil else { discard(reply); return }
            retrying = false
            guard let stream = reply.stream, stream.hasPrefix("okpjellyfin://") else {
                breakMessage = reply.error ?? "Could not open the original recording."
                return
            }
            command(["op": "retry", "stream": stream], library: library)
        }
    }

    private func poll(_ library: JellyfinLibrary) {
        command(["op": "state"], library: library, pollAgain: true)
    }

    func command(_ payload: [String: Any], library: JellyfinLibrary, pollAgain: Bool = false) {
        guard !parking, track != nil, let playing, let root else { return }
        decoder.send(payload) { [weak self, weak library, epoch = generation] state in
            guard let self, let library, epoch == generation else { return }
            guard let state, apply(state) else {
                stop(keepingReturn: true)
                if state?.finished != true { error = "Could not play this recording. Choose a song to try again." }
                return
            }
            // A stream grant and an open command can both precede a decoder
            // failure. Record the album once, after the playback clock moves.
            if awaitingPlayback, !state.paused, let time = state.position, time.isFinite, time > 0 {
                awaitingPlayback = false
                if !library.privateSession { library.forgetAlbum() }
                // Home reopens a recent album through its Music library only.
                if library.homeAvailable, root.node.collection?.lowercased() == "music",
                   library.libraries.contains(where: { $0 === root.node }) {
                    recentAlbums.removeAll { $0.node === playing.node }
                    recentAlbums.insert(.init(root: root.node, node: playing.node), at: 0)
                    if recentAlbums.count > 12 { recentAlbums.removeLast() }
                }
            }
            if payload["op"] as? String == "seek" { onTransportChange() }
            if state.next == nil { requestedNext = nil }
            if let next = state.next, requestedNext != next, playing.entries.indices.contains(next) {
                requestedNext = next
                library.requestSong(root: root, album: playing.node, track: playing.entries[next]) {
                    [weak self, weak library] reply in
                    guard let self else { return }
                    guard let library, epoch == generation, requestedNext == next else { discard(reply); return }
                    guard let stream = reply.stream, stream.hasPrefix("okpjellyfin://") else {
                        error = reply.error ?? "The next song is unavailable."
                        return
                    }
                    command(["op": "append", "stream": stream, "index": next], library: library)
                }
            }
            if pollAgain {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self, weak library] in
                    guard let self, let library, epoch == generation else { return }
                    poll(library)
                }
            }
        }
    }
}

extension JellyfinLibrary {
    var musicAlbum: JellyfinNode? { musicTrack == nil ? nil : musicSession.playing?.node }
    var musicQueue: [JellyfinNode] { musicTrack == nil ? [] : musicSession.queue }
    var parkedMusicTrack: JellyfinNode? { musicSession.parkedTrack }
    var parkedMusicAlbum: JellyfinNode? { parkedMusicTrack == nil ? nil : musicSession.playing?.node }
    var musicTrack: JellyfinNode? { musicSession.track }
    var musicPosition: Double { musicSession.position }
    var musicPaused: Bool { musicSession.paused }
    var musicCanReturn: Bool { musicSession.canReturn }
    var musicLoading: Bool { musicSession.loading }
    var musicError: String? { musicSession.error }
    var musicBreak: String? { musicSession.breakMessage }

    func finishAlbumPage(_ page: JellyfinDirectory) { musicSession.ready(page, library: self) }

    func playMusic(_ album: JellyfinNode, from song: JellyfinNode?) {
        clearRefusal()
        if let page = albumPage(album), let grid = musicGrid {
            musicSession.start(page, from: song, in: grid, library: self)
        } else if let page = directory, page.node === album, musicGrid == nil {
            playTracks(in: page, from: song)
        } else if let playing = musicSession.playing, playing.node === album, let root = musicSession.root {
            musicSession.start(playing, from: song, in: root, library: self)
        }
    }

    func editMusicQueue(_ song: JellyfinNode, _ edit: MusicQueueEdit) {
        musicSession.edit(song, edit, in: self)
    }

    func playQueuedMusic(_ song: JellyfinNode) {
        guard let album = musicAlbum, let root = musicSession.root,
              musicQueue.contains(where: { $0 === song }) else { return }
        // Capture the working order without changing the browser page.
        let page = JellyfinDirectory(album)
        page.entries = musicQueue
        page.nextOffset = nil
        musicSession.start(page, from: song, in: root, library: self)
    }

    func stepMusic(_ offset: Int) {
        if offset == -1, musicTrack === musicQueue.first { seekMusic(0); return }
        guard offset == -1 || offset == 1, musicTrack != nil,
              let index = musicQueue.firstIndex(where: { $0 === musicTrack }),
              musicQueue.indices.contains(index + offset) else { return }
        playQueuedMusic(musicQueue[index + offset])
    }

    func toggleMusic() {
        if musicBreak != nil { retryMusic() } else { musicSession.command(["op": "toggle"], library: self) }
    }

    /// Play and Pause that say which one they are, as from a headset.
    func setMusicPaused(_ paused: Bool) {
        if musicBreak == nil { musicSession.command(["op": "pause", "paused": paused], library: self) }
        else if !paused { retryMusic() }
    }

    func retryMusic() { musicSession.retry(in: self) }

    func syncMusicVolume() {
        let volume = musicSession.volume()
        guard volume != musicSession.level else { return }
        musicSession.level = volume
        musicSession.command(["op": "volume", "volume": volume], library: self)
    }

    func seekMusic(_ seconds: Double) {
        guard seconds.isFinite, seconds >= 0 else { return }
        musicSession.command(["op": "seek", "seconds": seconds], library: self)
    }

    func returnToPlaylist() { musicSession.returnToPlayer() }

    func resumeMusic(whenReady: @escaping () -> Void = {}) {
        musicSession.resume(in: self, whenReady: whenReady)
    }
}

extension JellyfinMusicSession {
    /// Keep the chosen level in the primary session. Only the album decoder
    /// receives zero gain while muted, including when it opens the next song.
    func bindVolume(to chrome: BrowserChrome, snapshot: @escaping () -> SessionSnapshot?,
                    dispatch: @escaping (Command) -> Bool) {
        chrome.toggleMute = {
            guard let state = snapshot() else { return }
            _ = dispatch(.setMute(muted: !state.mute))
        }
        updateVolume = { value in
            guard let state = snapshot(), dispatch(.setVolume(volume: value)) else { return }
            // Never expose the previous gain when editing a muted level.
            if state.mute { _ = dispatch(.setMute(muted: false)) }
        }
        volume = {
            guard let state = snapshot() else { return 100 }
            return state.mute ? 0 : state.volume ?? 100
        }
    }
}
