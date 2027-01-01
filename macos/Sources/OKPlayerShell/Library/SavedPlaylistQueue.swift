import Foundation

/// Value snapshot taken only by Save. The two decoders have independent
/// queues. A parked album must not become part of a playing movie's list.
struct SavedPlaylistQueue: Equatable {
    enum Failure: String, LocalizedError {
        case unavailable = "Open something in the player, then try again."
        case uncheckedSongs = "No songs can be saved from this queue because Jellyfin has not checked them yet."
        case scanning = "Wait for Up Next to finish loading."
        case unsupported = "This queue includes a temporary stream. Save local media, YouTube videos or Jellyfin editions."
        case jellyfin = "Check your Jellyfin profile and the available editions, then try again."
        case otherProfile = "A title in the queue is from another Jellyfin account or other library settings. Switch back or remove it, then save again."
        case severalVersions = "These videos have no single playable file, so none was added."
        case changed = "The queue changed. Try saving it again."
        case playback = "This playlist could not be opened. Check its sources and try again."
        case privacy = "Playlists are unavailable in Private Session."

        var errorDescription: String? { rawValue }
    }

    let entries: [SavedPlaylistEntry]
    let originalURL: String?
    let suggestedName: String
    let omittedSongs: Int

    var saveNotice: String {
        switch omittedSongs {
        case 0: return "Saved to Playlists"
        case 1: return "Saved to Playlists. 1 song omitted because Jellyfin has not checked it yet."
        default: return "Saved to Playlists. \(omittedSongs) songs omitted because Jellyfin has not checked them yet."
        }
    }

    /// Jellyfin replies contain only stable references, in the same order
    /// as the requested grants.
    init(playlist: PlaylistState, jellyfin: [SavedPlaylistEntry], omitted: [Int] = []) throws {
        guard playlist.guest != true else { throw Failure.privacy }
        guard !playlist.scanning else { throw Failure.scanning }
        let streamCount = playlist.items.filter { $0.source.isJellyfinStream }.count
        let omittedIndices = Set(omitted)
        guard omittedIndices.count == omitted.count,
              omittedIndices.allSatisfy({ (0..<streamCount).contains($0) }),
              jellyfin.count == streamCount - omittedIndices.count,
              jellyfin.allSatisfy({ if case .jellyfin = $0.source { return true }; return false })
        else { throw Failure.jellyfin }
        var refs = jellyfin.makeIterator()
        var streamIndex = 0
        var rows: [SavedPlaylistEntry] = []
        for entry in playlist.items {
            let source = entry.source
            if source.isJellyfinStream {
                defer { streamIndex += 1 }
                if omittedIndices.contains(streamIndex) { continue }
                guard let pin = refs.next() else { throw Failure.jellyfin }
                rows.append(pin)
            } else if source.kind == .local {
                rows.append(SavedPlaylistEntry(label: entry.title, source: .local(path: source.location)))
            } else {
                // The session publishes the original page, never the extractor
                // result. Rust validates the video ID and strips sharing data.
                guard let page = URLComponents(string: source.location), let host = page.host?.lowercased(),
                      let scheme = page.scheme?.lowercased(), page.user == nil, page.password == nil,
                      ["http", "https"].contains(scheme),
                      host == "youtube.com" || host.hasSuffix(".youtube.com") || host == "youtu.be"
                else { throw Failure.unsupported }
                rows.append(SavedPlaylistEntry(label: entry.title, source: .youtube(url: source.location)))
            }
        }
        let safeEntries = rows.enumerated().map { $0.element.withSafeLabel(at: $0.offset) }
        guard let first = safeEntries.first else {
            throw omittedIndices.isEmpty ? Failure.unavailable : Failure.uncheckedSongs
        }
        omittedSongs = omittedIndices.count
        entries = safeEntries
        originalURL = playlist.originalUrl
        suggestedName = first.label
    }

    init(album: String, tracks: [SavedPlaylistEntry]) throws {
        guard !tracks.isEmpty, tracks.allSatisfy({ if case .jellyfin = $0.source { return true }; return false })
        else { throw Failure.jellyfin }
        entries = tracks.enumerated().map { $0.element.withSafeLabel(at: $0.offset) }
        originalURL = nil
        suggestedName = album
        omittedSongs = 0
    }

    /// Build one atomic command so an unavailable source never starts the
    /// wrong row or clears the current playback first.
    static func command(_ playlist: SavedPlaylist, at index: Int, streams: [String]) throws -> Command {
        switch playlist.content {
        case .original(let url):
            guard index == 0, streams.isEmpty else { throw Failure.playback }
            return .open(source: MediaSource(kind: .url, location: url))
        case .snapshot(let entries):
            guard entries.indices.contains(index) else { throw Failure.playback }
            var grants = streams.makeIterator()
            let sources = try entries.map { row -> MediaSource in
                switch row.source {
                case .local(let path): return MediaSource(kind: .local, location: path)
                case .youtube(let url): return MediaSource(kind: .url, location: url)
                case .jellyfin:
                    guard let stream = grants.next(), stream.hasPrefix("okpjellyfin://") else { throw Failure.jellyfin }
                    return MediaSource(kind: .url, location: stream)
                }
            }
            guard grants.next() == nil else { throw Failure.jellyfin }
            let titles = entries.map { row -> String? in
                if case .youtube = row.source { return row.label }
                return nil
            }
            return .playlist(action: .openSaved(sources: sources, index: index,
                                               youtubeTitles: titles.allSatisfy { $0 == nil } ? nil : titles))
        }
    }
}

extension PlayerApp {
    @MainActor
    func captureSavedPlaylistQueue() async throws -> SavedPlaylistQueue {
        try Task.checkCancellation()
        guard let client else { throw SavedPlaylistQueue.Failure.unavailable }
        let library = jellyfinLibrary
        guard !client.store.privateSession, !library.privateSession else { throw SavedPlaylistQueue.Failure.privacy }
        if let album = library.musicAlbum, let root = library.musicSession.root {
            let queue = library.musicQueue.map(\.id)
            let reply = try await library.playlistRequest([
                "action": "captureplaylist", "streams": [String](),
                "album": ["root": root.node.id, "parent": album.id, "tracks": queue] as [String: Any],
            ])
            guard !client.store.privateSession, library.musicAlbum === album, library.musicQueue.map(\.id) == queue,
                  let rows = reply.playlistEntries, rows.count == queue.count else { throw SavedPlaylistQueue.Failure.changed }
            return try SavedPlaylistQueue(album: album.title, tracks: rows)
        }
        guard case .playlist(let queue)? = client.query(.playlist) else { throw SavedPlaylistQueue.Failure.unavailable }
        guard queue.guest != true else { throw SavedPlaylistQueue.Failure.privacy }
        let streams = queue.items.compactMap { $0.source.isJellyfinStream ? $0.source.location : nil }
        var refs: [SavedPlaylistEntry] = []
        var omitted: [Int] = []
        if !streams.isEmpty {
            let reply = try await library.playlistRequest(["action": "captureplaylist", "streams": streams])
            guard !client.store.privateSession, library.musicTrack == nil,
                  case .playlist(let current)? = client.query(.playlist), current == queue else {
                throw SavedPlaylistQueue.Failure.changed
            }
            guard let entries = reply.playlistEntries else { throw SavedPlaylistQueue.Failure.jellyfin }
            refs = entries
            omitted = reply.playlistOmitted ?? []
        }
        return try SavedPlaylistQueue(playlist: queue, jellyfin: refs, omitted: omitted)
    }

    @MainActor
    func playSavedPlaylist(_ playlist: SavedPlaylist, at index: Int = 0) async throws {
        try Task.checkCancellation()
        guard let client else { throw SavedPlaylistQueue.Failure.unavailable }
        let library = jellyfinLibrary
        guard !client.store.privateSession, !library.privateSession else { throw SavedPlaylistQueue.Failure.privacy }
        let previous = navigation.openCount
        let section = navigation.section
        let destination = browser.chrome.destination
        let previousSong = library.musicTrack
        var batch: UUID?
        var streams: [String] = []
        if case .snapshot(let entries) = playlist.content {
            let pins = entries.compactMap { entry -> SavedPlaylistSource? in
                if case .jellyfin = entry.source { return entry.source }
                return nil
            }
            if !pins.isEmpty {
                let sources = try JSONSerialization.jsonObject(with: JSONEncoder().encode(pins))
                let reply = try await library.playlistRequest(["action": "prepareplaylist", "sources": sources])
                guard let id = reply.playlistBatch, let grants = reply.playlistStreams,
                      grants.count == pins.count else { throw SavedPlaylistQueue.Failure.jellyfin }
                batch = id
                streams = grants
            }
        }
        try Task.checkCancellation()
        guard self.client === client, !client.store.privateSession, !library.privateSession,
              navigation.openCount == previous, navigation.section == section, browser.chrome.destination == destination,
              library.musicTrack === previousSong else { throw CancellationError() }
        let command = try SavedPlaylistQueue.command(playlist, at: index, streams: streams)
        let result = client.dispatch(command)
        statusLayer.opened(result)
        switch result {
        case .accepted, .applied:
            if let batch { library.activateSavedPlaylist(batch) }
            showOpening(playlist.label)
        default:
            throw SavedPlaylistQueue.Failure.playback
        }
    }
}
