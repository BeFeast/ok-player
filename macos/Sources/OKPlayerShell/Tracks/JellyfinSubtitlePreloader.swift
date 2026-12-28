import Foundation

/// Register server sidecars as real mpv tracks, so the menu bar, popover,
/// second language and keyboard shortcuts all use the same IDs and selection.
@MainActor
final class JellyfinSubtitlePreloader {
    typealias Read = @MainActor (String, Int32) async -> JellyfinSubtitleReply?
    private(set) var pending: Task<Void, Never>?
    private var location: String?
    /// Tracks of this playback that could not be loaded.
    private(set) var failed: Set<Int32> = []
    /// A track that somebody may wait for has failed.
    var onFailure: (() -> Void)?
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
        guard case .subtitleSettings(let settings)? = client.query(.subtitleSettings),
              settings.autoLoadExternal else {
            stop()
            return
        }
        // A Direct Play locator is unique to this playback.
        guard location != source.location,
              case .sceneSelection(_, _, let generation)? = client.query(.sceneSelection) else { return }
        start(source.location, generation: generation, files: files) { [weak client] command in
            guard let client, !client.store.privateSession,
                  client.store.snapshot.source == source,
                  case .applied = client.dispatch(command) else { return false }
            return true
        }
    }

    func start(_ source: String, generation: UInt64, files: JellyfinSubtitleFiles,
               submit: @escaping (Command) -> Bool) {
        guard location != source else { return }
        stop()
        location = source
        pending = Task { [weak self, read] in
            guard !Task.isCancelled, let tracks = await read(source, -1)?.tracks else { return }
            // One in-flight sidecar at a time keeps server order stable and
            // leaves the video stream and seeks in control of the connection.
            for track in tracks {
                guard !Task.isCancelled else { return }
                guard files.file(for: track.index, at: source) == nil else { continue }
                var file: JellyfinSubtitleFile?
                if let srt = await read(source, track.index)?.srt, !Task.isCancelled, !srt.isEmpty {
                    file = await JellyfinSubtitleFile.write(srt, for: track)
                }
                guard !Task.isCancelled else { return }
                guard let file else {
                    self?.failed.insert(track.index)
                    self?.onFailure?()
                    continue
                }
                // Get Subtitles can explicitly select this track during either await.
                guard files.file(for: track.index, at: source) == nil else { continue }
                let action = SubtitleAction.preloadJellyfin(path: file.url.path, language: track.language,
                                                           sourceGeneration: generation)
                guard submit(.subtitles(action: action)) else { return }
                files.keep(file, index: track.index, at: source)
            }
        }
    }
}
