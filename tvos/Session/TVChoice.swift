import Foundation

// A choice by id and the controls of what plays, for a remote control and for an app that shows
// the library itself. Nothing here knows the protocol of either.

/// The playback clock and controls of the video on screen, without AVFoundation.
@MainActor
protocol TVTransport: AnyObject {
    /// Where playback is, or is going while it seeks.
    var position: Double { get }
    var duration: Double? { get }
    var paused: Bool { get }
    var seeking: Bool { get }
    /// Also before the first picture, when a player can stand still by itself.
    var pausedByViewer: Bool { get }
    func setPaused(_ paused: Bool)
    func seek(to seconds: Double)
}

extension TVTransport {
    var seeking: Bool { false }
    var pausedByViewer: Bool { paused }
}

/// A sound or subtitles of the open film, by the id of the core. It belongs to this film alone.
struct TVTrack: Decodable, Equatable {
    let id: String
    /// The language and the title.
    let name: String
}

/// What the core says about the tracks of the stream that it has opened.
struct TVTracks: Decodable, Equatable {
    var audio: [TVTrack] = []
    /// "Off" first. Empty: there is nothing to choose.
    var subtitles: [TVTrack] = []
    /// The sound in this stream.
    var audioOn: String?
    /// About subtitles that are not in the list.
    var note: String?
}

/// What the viewer chose for one film, for the next start of the app after an update. Nil: nothing was chosen.
struct TVKeptTracks: Codable, Equatable {
    /// The id of the core. Another file does not have it, and then it changes nothing.
    var sound: String?
    /// The name of the track. Empty: off.
    var subtitles: String?
}

/// The subtitles that the player has on, and not the ones that were asked for.
struct TVSubtitlesOn: Equatable {
    /// Nil: none.
    var name: String?
    var loading = false
    var problem: String?
}

/// A library row as the core's `row` action returns it.
struct TVRow: Decodable, Equatable {
    let id: String
    let title: String
    let kind: String
    var series: String?
    var season: Int?
    var episode: Int?
    var year: Int?

    var item: TVItem {
        TVItem(id: id, title: title, kind: kind, folder: false, collection: nil,
               video: TVVideo(id: id, series: series, season: season, episode: episode, year: year))
    }
}

extension TVPlayback.FailureStage {
    /// The sentence on the screen and on a phone. Never a server's own text.
    func message(on device: String) -> String {
        switch self {
        case .openStream: "Jellyfin could not open this video. Check the connection and try again."
        case .audioSession: "\(device) could not start the audio session."
        case .timeout: "The video took too long to load."
        case .player, .playToEnd: "The video stream could not be played."
        }
    }
}

/// What plays, as another screen than the video's shows it.
struct TVStanding: Equatable {
    enum Status { case idle, opening, playing, paused, error }
    var status = Status.idle
    var title: String?
    var item: String?
    var position = 0.0
    var duration: Double?
    var canSeek = false
    var message: String?
}

extension TVSession {
    var replaced: String { "Something else was chosen on the \(device.name)." }

    /// Play a row that was chosen by its id, on a phone or in a list of this device. It replaces
    /// what plays.
    /// `resumes`: open at the last place the core finds, here or on the server. `start` is the one a
    /// list showed, in the file `edition` if that is known.
    func playChosen(_ id: String, from start: Double, resumes: Bool = false, edition: String? = nil,
                    wanted: () -> Bool, failed: (String) -> Void) async {
        guard user != nil else { failed("Sign in to Jellyfin on the \(device.name)."); return }
        let before = opens
        let asked = clock()
        let reply = await send(["action": "row", "id": id])
        guard wanted(), before == opens, user != nil else { failed(replaced); return }
        guard reply.error == nil, let row = reply.items?.first else {
            failed("This list is out of date. Open it again.")
            return
        }
        present(row.item, from: start.isFinite ? max(0, start) : 0, resumes: resumes, edition: edition,
                asked: asked)
    }

    var standing: TVStanding {
        var now = TVStanding()
        guard let presentation else { return now }
        now.title = presentation.item.title
        now.item = presentation.item.video?.id
        if playback.phase == .failed {
            now.status = .error
            now.message = streamRefusal ?? (playback.failureStage ?? .player).message(on: device.name)
            return now
        }
        // A pause to load more later on is still playing.
        guard let transport, playback.hasVideo || playback.phase != .loading else {
            now.status = .opening
            // Another sound of the same film. It goes on where it was.
            if let change = soundChange { (now.position, now.duration) = (place, change.length) }
            return now
        }
        now.status = transport.paused ? .paused : .playing
        now.position = transport.position
        now.duration = transport.duration
        now.canSeek = transport.duration != nil
        return now
    }

    /// The player that takes a command now.
    private var controlled: TVTransport? { presentation != nil && playback.phase != .failed ? transport : nil }

    func stop() -> Bool {
        guard let presentation else { return false }
        closeVideo(presentation)
        return true
    }

    /// `nil` changes over.
    func pause(_ wanted: Bool?) -> Bool {
        guard let transport = controlled else { return false }
        let paused = wanted ?? !transport.paused
        if !paused || wanted == nil { release() }
        transport.setPaused(paused)
        return true
    }

    func move(to seconds: Double) -> Bool {
        guard let transport = controlled, seconds.isFinite, let duration = transport.duration else { return false }
        seek(transport, to: min(max(0, seconds), duration))
        return true
    }

    func skip(by seconds: Double) -> Bool {
        guard let transport = controlled else { return false }
        return move(to: transport.position + seconds)
    }
}
