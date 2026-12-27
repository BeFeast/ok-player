import Foundation

/// Whether this Mac names the actors on screen. It is not part of an account: it stays
/// over a sign-out and a quit. Without an entry it is on.
struct JellyfinSceneStore {
    static let key = "JellyfinShowWhoIsOnScreen"
    let defaults: UserDefaults

    var isOn: Bool { defaults.object(forKey: Self.key) as? Bool ?? true }

    func save(_ on: Bool) { defaults.set(on, forKey: Self.key) }
}
