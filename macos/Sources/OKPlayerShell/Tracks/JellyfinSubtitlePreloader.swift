import Foundation

/// Register server sidecars as real mpv tracks, so the menu bar, popover,
/// second language and keyboard shortcuts all use the same IDs and selection.
@MainActor
final class JellyfinSubtitlePreloader {
    typealias Read = @MainActor (String, Int32) async -> JellyfinSubtitleReply?
    private(set) var pending: Task<Void, Never>?
    private var location: String?
    private var opening: UInt64?
    /// Tracks of this playback that could not be loaded.
    private(set) var failed: Set<Int32> = []
    /// A track that somebody may wait for has been handed over or failed.
    var onChange: (() -> Void)?
    private let read: Read

    init(read: @escaping Read = JellyfinSubtitleReply.read) {
        self.read = read
    }

    func stop() {
        pending?.cancel()
        pending = nil
        location = nil
        failed = []
    }

    func observe(_ client: SessionClient, files: JellyfinSubtitleFiles) {
        let snapshot = client.store.snapshot
        guard let source = snapshot.source, source.isJellyfinStream,
              !client.store.privateSession, snapshot.status == .playing || snapshot.status == .paused else {
            stop()
            return
        }
        guard case .sceneSelection(_, _, let generation, _, _)? = client.query(.sceneSelection) else { return }
        guard case .subtitleSettings(let settings)? = client.query(.subtitleSettings),
              settings.autoLoadExternal else {
            stop()
            giveBack(at: source.location, generation: generation, files: files) { client.dispatch($0) != .noOp }
            return
        }
        // A row of a playlist opened again: the player has none of the files any more.
        if opening != nil, opening != generation { files.clearUnlessPlaying(nil) }
        start(source.location, generation: generation, files: files) { [weak client] command in
            guard let client, !client.store.privateSession,
                  client.store.snapshot.source == source,
                  case .applied = client.dispatch(command) else { return false }
            return true
        }
    }

    /// Nothing is loaded by itself. A film that opens again at the same address gets back the files
    /// that the viewer had in it: the player has none of them any more. `submit` is false when the
    /// film does not play yet, and then the next change of the player asks again.
    func giveBack(at source: String, generation: UInt64, files: JellyfinSubtitleFiles, submit: (Command) -> Bool) {
        guard opening != nil, opening != generation else { opening = generation; return }
        for file in files.sidecars(at: source) {
            guard FileManager.default.fileExists(atPath: file.url.path) else { files.forget(file.index); continue }
            let action = SubtitleAction.preloadJellyfin(path: file.url.path, language: file.language, name: file.name,
                                                       sourceGeneration: generation, kept: true, location: source)
            guard submit(.subtitles(action: action)) else { return }
        }
        opening = generation
    }

    func start(_ source: String, generation: UInt64, files: JellyfinSubtitleFiles,
               submit: @escaping (Command) -> Bool) {
        guard location != source || opening != generation else { return }
        stop()
        (location, opening) = (source, generation)
        pending = Task { [weak self, read] in
            guard !Task.isCancelled, let tracks = await read(source, -1)?.tracks else { return }
            // One in-flight sidecar at a time keeps server order stable and
            // leaves the video stream and seeks in control of the connection.
            for track in tracks {
                guard !Task.isCancelled else { return }
                guard files.file(for: track.index, at: source) == nil else { continue }
                var file: JellyfinSubtitleFile?
                if let content = await read(source, track.index)?.content, !Task.isCancelled {
                    file = await JellyfinSubtitleFile.write(content.text, type: content.type, for: track)
                }
                guard !Task.isCancelled else { return }
                guard let file else {
                    self?.failed.insert(track.index)
                    self?.onChange?()
                    continue
                }
                // Get Subtitles can explicitly select this track during either await.
                guard files.file(for: track.index, at: source) == nil else { continue }
                let action = SubtitleAction.preloadJellyfin(path: file.url.path, language: track.language, name: track.name,
                                                           sourceGeneration: generation, location: source)
                guard submit(.subtitles(action: action)) else { return }
                files.keep(file, index: track.index, at: source)
                self?.onChange?()
            }
        }
    }
}
