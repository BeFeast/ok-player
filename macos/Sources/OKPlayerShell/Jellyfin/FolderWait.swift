import Foundation

/// The core cannot tell yet whether a folder hides what was asked for. An empty answer is no answer then.
enum FolderWait {
    /// It is asked again by itself.
    case checking
    /// It was asked a few times. The viewer may ask once more.
    case stalled

    static let pauses: [TimeInterval] = [0.25, 0.5, 1]
    /// Nobody can ask for the next episode again by hand.
    static let episodePauses: [TimeInterval] = pauses + [2, 4, 8, 16]
    static let note = "Jellyfin folders are still loading."

    private struct Answer: Decodable { let foldersLoading: Bool? }

    static func holds(_ data: Data?) -> Bool {
        data.flatMap { try? JSONDecoder().decode(Answer.self, from: $0) }?.foldersLoading == true
    }

    /// The other films of an actor. What comes back can still be the answer that holds.
    @MainActor static func read(pause: @MainActor (TimeInterval) async -> Void = { try? await Task.sleep(for: .seconds($0)) },
                                _ load: @MainActor () async -> Data?) async -> Data? {
        var data = await load()
        for seconds in pauses {
            guard holds(data), !Task.isCancelled else { break }
            await pause(seconds)
            guard !Task.isCancelled else { break }
            data = await load()
        }
        return data
    }
}
