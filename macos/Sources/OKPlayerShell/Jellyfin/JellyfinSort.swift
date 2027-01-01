import Foundation

/// A server-side order for a library list. The core turns the raw value into
/// the `/Items` sort parameters, so every page continues one global order.
enum JellyfinSort: String, CaseIterable {
    case albumArtistYear = "album_artist_year"
    case albumArtistNewest = "album_artist_newest"
    case albumArtistTitle = "album_artist_title"
    case title
    case year
    case dateAdded = "date_added"

    /// Music -> Albums. The first one is the default.
    static let music: [JellyfinSort] = [.albumArtistYear, .albumArtistNewest, .albumArtistTitle, .title, .year, .dateAdded]
    /// Every other library folder. The first one is the default.
    static let directory: [JellyfinSort] = [.title, .dateAdded, .year]

    var label: String {
        switch self {
        case .albumArtistYear: "Artist · Oldest First"
        case .albumArtistNewest: "Artist · Newest First"
        case .albumArtistTitle: "Artist · Title"
        case .title: "Title A–Z"
        case .year: "Release Year"
        case .dateAdded: "Date Added"
        }
    }

    var explanation: String {
        switch self {
        case .albumArtistYear: "Each album artist A–Z, their albums from the oldest year"
        case .albumArtistNewest: "Each album artist A–Z, their albums from the newest year"
        case .albumArtistTitle: "Each album artist A–Z, their albums by title"
        case .title: "Alphabetical by title"
        case .year: "Newest release year first"
        case .dateAdded: "Most recently added first"
        }
    }
}

/// Library orders persist per account and per library. The core issues the
/// opaque account key; a private session has none and so writes nothing.
struct JellyfinSortStore {
    static let key = "JellyfinLibraryOrders"
    let defaults: UserDefaults

    func sort(profile: String, library: String) -> JellyfinSort? {
        let orders = defaults.dictionary(forKey: Self.key)?[profile] as? [String: String]
        return orders?[library].flatMap(JellyfinSort.init(rawValue:))
    }

    func save(_ sort: JellyfinSort, profile: String, library: String) {
        var all = defaults.dictionary(forKey: Self.key) ?? [:]
        var orders = all[profile] as? [String: String] ?? [:]
        orders[library] = sort.rawValue
        all[profile] = orders
        defaults.set(all, forKey: Self.key)
    }

    /// Whose sign-in the Keychain has, by the same digest.
    static let savedProfileKey = "JellyfinSavedProfile"
    var savedProfile: String? {
        get { defaults.string(forKey: Self.savedProfileKey) }
        nonmutating set { defaults.set(newValue, forKey: Self.savedProfileKey) }
    }

    /// Accounts whose files are still to be removed, as the disk took no word of that.
    static let leftProfilesKey = "JellyfinLeftProfiles"
    var leftProfiles: [String] {
        get { defaults.stringArray(forKey: Self.leftProfilesKey) ?? [] }
        nonmutating set { defaults.set(newValue.isEmpty ? nil : newValue, forKey: Self.leftProfilesKey) }
    }
}
