import SwiftUI

/// One folder by the library that it is listed under.
struct JellyfinFolderKey: Decodable, Hashable {
    let root, parent: String
}

/// What came to a folder that is listed here, and what went from it.
struct JellyfinFolderNews: Decodable {
    struct Added: Decodable {
        /// The row before it. None: it is the first.
        let after: String?
        let entry: JellyfinNode
    }

    let root, parent: String
    let removed: [String]
    let added: [Added]
    let nextOffset: Int?
    var key: JellyfinFolderKey { JellyfinFolderKey(root: root, parent: parent) }
}

/// The answer of the core to `news`. Its `folders` is a list, and a word in every other answer.
struct JellyfinNewsReply: Decodable {
    var error: String?
    var expired: Bool?
    var news: UInt64?
    var home: JellyfinHome?
    var movies: Bool?
    var moviesFrom: Int?
    var folders: [JellyfinFolderNews]?
    var reread: [JellyfinFolderKey]?
    var hiddenSet: Int?
    var closed: [JellyfinClosedFolder]?

    var reply: JellyfinReply {
        var reply = JellyfinReply(error: error, expired: expired, home: home)
        reply.closed = closed
        reply.hiddenSet = hiddenSet
        reply.news = news
        reply.movies = movies
        reply.moviesFrom = moviesFrom
        reply.folderNews = folders
        reply.reread = reread
        return reply
    }
}

/// A rail whose cards stay where they are when one comes or goes before them. At its beginning the new
/// one is shown.
private struct RailKeepsPlace: ViewModifier {
    let ids: [String]
    @State private var place: String?

    func body(content: Content) -> some View {
        content
            .scrollPosition(id: $place, anchor: .leading)
            .onChange(of: ids) { old, new in place = JellyfinRail.place(place, from: old, to: new) }
    }
}

enum JellyfinRail {
    /// The card at the left edge after the cards have changed from `old` to `new`.
    static func place(_ place: String?, from old: [String], to new: [String]) -> String? {
        guard let place, place != old.first else { return new.first }
        guard !new.contains(place), let index = old.firstIndex(of: place) else { return place }
        // It is gone. The next card that stays takes its place, or else the one before it.
        return old[index...].first(where: new.contains) ?? old[..<index].last(where: new.contains) ?? new.first
    }
}

extension View {
    /// For a horizontal scroll view whose stack is its `scrollTargetLayout`.
    func railKeepsPlace(of ids: [String]) -> some View { modifier(RailKeepsPlace(ids: ids)) }
}
