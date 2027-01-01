import Foundation

/// A sound or subtitles of what plays. The id belongs to one film, so that a command which comes late
/// finds nothing in the next one.
public struct PlayerTrack: Decodable, Equatable, Identifiable, Sendable {
    public var id: String
    /// The language and the title.
    public var name: String

    public init(id: String, name: String) {
        self.id = id
        self.name = name
    }
}

/// Both lists of a player with `tracks` among its capabilities. They say what is on, not what was tapped.
public struct PlayerTracks: Decodable, Equatable, Sendable {
    public var audio: [PlayerTrack]
    /// "Off" is the first one. Empty when there is nothing to choose.
    public var subtitles: [PlayerTrack]
    public var audioOn: String?
    public var subtitlesOn: String?
    /// Chosen, and not on yet.
    public var pending: String?
    /// One sentence about subtitles that are not in the list.
    public var note: String?
    /// One sentence for a while after a choice that did not work.
    public var problem: String?

    enum CodingKeys: String, CodingKey {
        case audio, subtitles, pending, note, problem
        case audioOn = "audio_on"
        case subtitlesOn = "subtitles_on"
    }

    public init(audio: [PlayerTrack] = [], subtitles: [PlayerTrack] = [], audioOn: String? = nil, subtitlesOn: String? = nil,
                pending: String? = nil, note: String? = nil, problem: String? = nil) {
        self.audio = audio
        self.subtitles = subtitles
        self.audioOn = audioOn
        self.subtitlesOn = subtitlesOn
        self.pending = pending
        self.note = note
        self.problem = problem
    }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        audio = try box.decodeIfPresent([PlayerTrack].self, forKey: .audio) ?? []
        subtitles = try box.decodeIfPresent([PlayerTrack].self, forKey: .subtitles) ?? []
        audioOn = try box.decodeIfPresent(String.self, forKey: .audioOn)
        subtitlesOn = try box.decodeIfPresent(String.self, forKey: .subtitlesOn)
        pending = try box.decodeIfPresent(String.self, forKey: .pending)
        note = try box.decodeIfPresent(String.self, forKey: .note)
        problem = try box.decodeIfPresent(String.self, forKey: .problem)
    }

    /// One of the two lists, as a button and its menu show it.
    public struct List: Equatable, Sendable {
        public var rows: [PlayerTrack]
        public var on: String?
        /// Nil unless the chosen one is in this list.
        public var pending: String?
        /// Under the rows.
        public var note: String?

        /// What is on, by name.
        public var current: String? { rows.first { $0.id == on }?.name }
    }

    public var audioList: List { list(audio, audioOn, nil) }
    public var subtitleList: List { list(subtitles, subtitlesOn, note) }

    private func list(_ rows: [PlayerTrack], _ on: String?, _ note: String?) -> List {
        List(rows: rows, on: on, pending: rows.contains { $0.id == pending } ? pending : nil, note: note)
    }
}

extension PlayerLink {
    /// The lists of what plays. Nil for a player that does not say that it has them: an older one.
    public var tracks: PlayerTracks? {
        guard hasItem, info?.capabilities?.contains("tracks") == true else { return nil }
        return state?.tracks
    }
}
