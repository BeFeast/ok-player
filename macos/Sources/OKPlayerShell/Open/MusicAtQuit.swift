import Foundation

/// Whether an album was open at the last quit. Its queue is not kept, and the next plain launch
/// says so once. Nothing of the album itself is written down.
enum MusicAtQuit {
    static let key = "musicOpenAtQuit"
    static let text = "Your music did not come back. Play it again from Jellyfin."

    static func note(playing: Bool, privateSession: Bool, in defaults: UserDefaults = .standard) {
        if playing && !privateSession {
            defaults.set(true, forKey: key)
        } else {
            defaults.removeObject(forKey: key)
        }
    }

    /// Any launch takes the note away, also one that opens a file.
    static func take(from defaults: UserDefaults = .standard) -> Bool {
        defer { defaults.removeObject(forKey: key) }
        return defaults.bool(forKey: key)
    }
}
