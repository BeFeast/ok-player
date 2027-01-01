import Foundation

/// The show of the episode that plays, from a player that finds the others.
public struct PlayingShow: Decodable, Equatable, Sendable {
    /// The list of all its episodes.
    public var node: String
    /// The id of the one that plays.
    public var current: String

    public init(node: String, current: String) {
        self.node = node
        self.current = current
    }
}

/// The episodes of one season, as the list shows them.
public struct EpisodeSeason: Equatable, Identifiable, Sendable {
    /// Nil: the server does not say which season it is.
    public var number: Int?
    public var episodes: [BrowseItem]

    public var id: Int { number ?? -1 }
    public var title: String { number.map { $0 == 0 ? "Specials" : "Season \($0)" } ?? "Episodes" }

    /// In the order of the player. It names specials first or between two seasons, and here they stand at the end.
    public static func all(_ items: [BrowseItem]) -> [EpisodeSeason] {
        var seasons: [EpisodeSeason] = []
        for item in items where item.kind == .video {
            if let at = seasons.firstIndex(where: { $0.number == item.season }) {
                seasons[at].episodes.append(item)
            } else {
                seasons.append(EpisodeSeason(number: item.season, episodes: [item]))
            }
        }
        return seasons.filter { $0.number != 0 } + seasons.filter { $0.number == 0 }
    }
}

extension PlayerLink {
    /// Nil for a film, and for a player that does not say that it finds episodes: an older one.
    public var show: PlayingShow? { says("episodes") ? state?.episodes : nil }

    /// The id of "Skip intro" while that is on the screen of the player.
    public var skipIntro: String? { says("skip_intro") && phase == .connected ? state?.skipIntro : nil }

    private func says(_ capability: String) -> Bool {
        hasItem && info?.capabilities?.contains(capability) == true
    }
}
