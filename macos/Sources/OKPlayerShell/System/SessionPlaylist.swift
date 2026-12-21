import Foundation

extension PlaylistState {
    /// Opening the page again would replace Up Next with a single URL.
    /// Jump to the failed occurrence, even if the same song appears twice.
    func retryURL(_ source: MediaSource) -> Command {
        guard items.count > 1, let index = currentIndex, items.indices.contains(index),
              items[index].source == source else { return .open(source: source) }
        return .playlist(action: .jump(index: index))
    }
}

/// Next and previous item over the session playlist (docs/session-abi.md, Playlist).
/// The session steps in play order and wraps at both ends whatever the repeat mode,
/// so both steps go somewhere exactly when the playlist has two items or more.
final class SessionPlaylist: PlaylistNavigation {
    /// The playlist as of the last drained batch (`SessionStore.playlist`).
    var state = PlaylistState()
    private let session: (Command) -> DispatchResult

    init(session: @escaping (Command) -> DispatchResult) {
        self.session = session
    }

    /// The current item's place among the items; a lone file, or no playlist yet,
    /// is item 1 of 1.
    var position: QueuePosition {
        guard let index = state.currentIndex, state.items.indices.contains(index) else { return .single }
        return QueuePosition(index: index, count: state.items.count)
    }

    var modes: PlaylistModes { PlaylistModes(repeat: state.repeat, shuffle: state.shuffle) }

    func canStep(_ step: PlaylistStep) -> Bool {
        state.items.count >= 2
    }

    func step(_ step: PlaylistStep) -> DispatchResult {
        session(.playlist(action: step == .next ? .next : .previous))
    }
}
