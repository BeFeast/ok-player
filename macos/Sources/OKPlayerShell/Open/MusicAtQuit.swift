import Foundation

/// One notice when an open album could not be saved at quit.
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
