import COKPCore
import Foundation
import Observation

@MainActor
@Observable
final class SubtitleServicesModel {
    enum Page: String, CaseIterable {
        case search = "Find subtitles"
        case scribe = "Scribe Library"
        case generate = "Create with Scribe"
    }

    struct Confirmation {
        let origin: String
        let choice: SubtitleAudio.Choice?
        let start, end: Double
        var youtube = false
        /// The viewer sends it although Scribe may have it already.
        var again = false
        var label: String { choice?.label ?? (youtube ? "Audio of this YouTube video" : "Jellyfin default audio") }
    }

    static let notConfigured = "Scribe is not configured. Enter the server address and an access token, or set up the trusted network route."
    static let canceled = "Transcription canceled."
    /// What will happen, and no more: without the token nobody can ask a server that wants one.
    static func comesByItself(lasting: Bool) -> String {
        lasting
            ? "You can close this window and the player. The text comes to this video by itself when it is ready."
            : "You can close this window. The text comes to this video by itself while the player runs. After a restart, open this window again and enter the token."
    }

    typealias Request = (Data) async -> SubtitleServicesReply
    typealias ServerRequest = @MainActor (String, Int32) async -> JellyfinSubtitleReply?

    private let source: MediaSource
    let displayName: String
    var isJellyfin: Bool { source.isJellyfinStream }
    /// A YouTube window only transcribes; subtitle searches stay with files and Jellyfin.
    let isYouTube: Bool
    var isStream: Bool { isJellyfin || isYouTube }
    var pages: [Page] { isYouTube ? [.generate, .scribe] : Page.allCases }
    let duration: Double
    var page: Page
    var title: String { didSet { if oldValue != title { releases = nil } } }
    /// The languages of the search, by the codes its providers take.
    static let languages = [("eng", "English"), ("rus", "Русский"), ("heb", "עברית"), ("spa", "Español"), ("fre", "Français"),
                            ("ger", "Deutsch"), ("ita", "Italiano"), ("jpn", "日本語"), ("all", "Any")]
    var language = "eng" { didSet { if oldValue != language { releases = nil } } }
    var wyzieKey = "" { didSet { if oldValue != wyzieKey { releases = nil } } }
    private(set) var releases: [SubtitleServicesReply.Release]?
    var trustedRoute: ScribeRoute?
    var trustedIP: String? { server == trustedRoute?.server && token.isEmpty ? trustedRoute?.ip : nil }
    var configured: Bool { !server.isEmpty && (trustedIP != nil || !token.isEmpty) }
    private(set) var watching: UInt64?
    var playhead = 0.0
    var server = "" {
        didSet {
            if oldValue != server {
                token = ""
                stopWatching()
                job = ""
                reference = ""
                confirmation = nil
                unsent = nil
                inDoubt = false
                isKnown = false
            }
        }
    }
    var token = "" { didSet { if oldValue != token { unsent = nil } } }
    var reference = ""
    var job = ""
    var offset = "0"
    var start = "0"
    var end: String
    var selectedTrack = 0
    var confirmation: Confirmation?
    /// Confirmed, but YouTube did not give the sound, so nothing was sent. It can be tried again
    /// without another confirmation.
    private(set) var unsent: Confirmation?
    /// Scribe may have this video. The viewer can look there, or send it all the same.
    private(set) var inDoubt = false
    /// The player knows of a job of this video, or of an upload. The viewer can have it forgotten.
    private(set) var isKnown = false
    private(set) var tracks: [SubtitleAudio.Choice] = []
    private(set) var serverTracks: [JellyfinSubtitleTrack] = []
    /// The one chosen on the page of the film.
    private var pageTrack: JellyfinSubtitleTrack?
    private(set) var serverTracksLoaded = false
    private(set) var serverTracksUnavailable = false
    private var listing: Task<JellyfinSubtitleReply?, Never>?
    private var serverGeneration = 0
    private(set) var preview: SubtitleServicesReply?
    private(set) var progress: String?
    private(set) var problem: String?
    private(set) var note: String?
    private(set) var uploading = false
    private(set) var extracting = false
    private var closed = false
    private let audio = SubtitleAudio()
    private let current: () -> String?
    private let privacy: () -> Bool
    private let attach: (URL) -> Bool
    private let send: Request
    private let serverRequest: ServerRequest
    private let playbackFiles: JellyfinSubtitleFiles
    private let playbackStore: SessionStore?
    private let cancelTranscription: () -> Void
    /// Told before a file is added to a Jellyfin film: it is kept under this name.
    var comes: (URL, JellyfinStoredSubtitles.Origin, String) -> Void = { _, _, _ in }
    private var origin = JellyfinStoredSubtitles.Origin.scribe
    /// Scribe has the audio of this YouTube video. The player follows the job, not this window.
    private let sent: (_ server: String, _ token: String) -> Void
    private let forgetVideo: () async -> Bool

    /// The search language for the subtitle language of Settings, such as `ru,rus`.
    static func language(preferred: String?) -> String {
        let codes = preferred?.lowercased().split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) } ?? []
        return codes.lazy.compactMap { code in languages.first { $0.0 == code }?.0 }.first ?? "eng"
    }

    init(source: MediaSource, mediaTitle: String? = nil, duration: Double, page: Page, current: @escaping () -> String?,
         privacy: @escaping () -> Bool, attach: @escaping (URL) -> Bool,
         playbackFiles: JellyfinSubtitleFiles? = nil, playbackStore: SessionStore? = nil,
         serverRequest: @escaping ServerRequest = JellyfinSubtitleReply.read,
         cancelTranscription: @escaping () -> Void = {},
         sent: @escaping (_ server: String, _ token: String) -> Void = { _, _ in },
         forgetVideo: @escaping () async -> Bool = { true },
         send: @escaping Request) {
        self.source = source
        self.cancelTranscription = cancelTranscription
        self.sent = sent
        self.forgetVideo = forgetVideo
        isYouTube = source.isYouTubeVideoPage
        let movieDuration = duration.isFinite ? max(duration, 0) : 0
        self.duration = movieDuration
        self.page = page
        self.current = current
        self.privacy = privacy
        self.attach = attach
        self.playbackFiles = playbackFiles ?? JellyfinSubtitleFiles()
        self.playbackStore = playbackStore
        self.serverRequest = serverRequest
        self.send = send
        if source.isJellyfinStream {
            // A Direct Play locator is an opaque, one-use playback capability.
            // Keep it out of labels and subtitle service requests.
            let name = mediaTitle?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let safe = !name.contains("/") && !name.contains("\\") && !name.contains("://")
                && name.rangeOfCharacter(from: .controlCharacters) == nil
            title = safe ? name : ""
            displayName = safe && !name.isEmpty ? name : "Jellyfin"
        } else if source.isYouTubeVideoPage {
            // Only a public title is shown or sent, never the page or a stream locator.
            let name = mediaTitle?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let safe = !name.utf8.contains(0) && name.withCString { okp_is_public_video_title($0) }
            title = safe ? name : ""
            displayName = safe ? name : "YouTube video"
        } else {
            let url = URL(fileURLWithPath: source.location)
            title = url.deletingPathExtension().lastPathComponent
            displayName = url.lastPathComponent
        }
        end = String(Int(min(movieDuration, 14_400)))
    }

    var privateSession: Bool { privacy() }
    var active: Bool { !closed && current() == source.location }
    var busy: Bool { progress != nil }

    func close() {
        closed = true
        stopWatching()
        wyzieKey = ""
        clearServerTracks()
        cancelExtraction()
        token = ""
        preview = nil
    }

    func enterPrivateSession() {
        clearServerTracks()
        stopWatching()
        cancelExtraction()
        confirmation = nil
        unsent = nil
        wyzieKey = ""
        token = ""
        releases = nil
        reference = ""
        job = ""
        back()
    }

    func clearServerTracks() {
        serverGeneration += 1
        listing?.cancel()
        listing = nil
        serverTracks = []
        pageTrack = nil
        serverTracksLoaded = false
        serverTracksUnavailable = false
    }

    /// A server listing can arrive before either the download or mpv's track update.
    /// Count each reported track once, even for several tracks in one language.
    var serverTrackStatus: (inMenu: [JellyfinSubtitleTrack], onServer: [JellyfinSubtitleTrack]) {
        guard active, !privateSession else { return ([], []) }
        var loaded: [String: Int] = [:]
        if let snapshot = playbackStore?.snapshot, snapshot.source == source {
            for track in snapshot.tracks where track.kind == .subtitle && track.isFromServer {
                loaded[track.lang?.lowercased() ?? "und", default: 0] += 1
            }
        }
        var inMenu: [JellyfinSubtitleTrack] = []
        var onServer: [JellyfinSubtitleTrack] = []
        // It opened with the film, so the list of the others does not have it.
        if let pageTrack, loaded[pageTrack.language, default: 0] > 0 {
            loaded[pageTrack.language, default: 0] -= 1
            inMenu.append(pageTrack)
        }
        for track in serverTracks {
            if playbackFiles.file(for: track.index, at: source.location) != nil,
               loaded[track.language, default: 0] > 0 {
                loaded[track.language, default: 0] -= 1
                inMenu.append(track)
            } else {
                onServer.append(track)
            }
        }
        return (inMenu.sorted { $0.index < $1.index }, onServer)
    }

    /// List the current edition independently of background subtitle downloads.
    func loadServerTracks() async {
        guard isJellyfin, active, !privateSession, !serverTracksLoaded, !Task.isCancelled else { return }
        let generation = serverGeneration
        serverTracksUnavailable = false
        let task = listing ?? Task { [serverRequest, source] in await serverRequest(source.location, -1) }
        listing = task
        let reply = await task.value
        guard generation == serverGeneration else { return }
        listing = nil
        guard active, !privateSession, !Task.isCancelled else { return }
        serverTracks = reply?.tracks ?? []
        if case .file(_, let index, let language)? = reply?.chosen { pageTrack = JellyfinSubtitleTrack(index: index, language: language) }
        serverTracksLoaded = reply?.tracks != nil
        serverTracksUnavailable = !serverTracksLoaded
    }

    func loadServerTrack(_ track: JellyfinSubtitleTrack) async {
        guard isJellyfin, active, !privateSession, !busy, preview == nil, !Task.isCancelled,
              serverTracks.contains(track) else { return }
        let generation = serverGeneration
        back()
        progress = "Loading subtitles from Jellyfin…"
        defer { progress = nil }
        let file: JellyfinSubtitleFile
        if let existing = playbackFiles.file(for: track.index, at: source.location) {
            file = existing
        } else {
            let reply = await serverRequest(source.location, track.index)
            guard active, !privateSession, generation == serverGeneration, !Task.isCancelled else { return }
            guard let content = reply?.content else {
                problem = "Jellyfin could not provide readable subtitles for this track."
                return
            }
            let copy = await JellyfinSubtitleFile.write(content.text, type: content.type, for: track)
            guard active, !privateSession, generation == serverGeneration, !Task.isCancelled else { return }
            guard let copy else {
                problem = "Could not create a temporary subtitle file for this playback."
                return
            }
            file = playbackFiles.file(for: track.index, at: source.location) ?? copy
        }
        let isNew = playbackFiles.file(for: track.index, at: source.location) == nil
        if isNew { playbackFiles.keep(file, index: track.index, at: source.location) }
        guard attach(file.url) else {
            if isNew { playbackFiles.forget(track.index) }
            problem = "The player could not add this Jellyfin subtitle track."
            return
        }
        note = "Requested subtitles for this playback · \(track.label)"
    }

    func cancelExtraction() {
        extracting = false
        audio.cancel()
        cancelTranscription()
    }

    /// Cancel stops the audio fetch or the upload before Scribe has the whole file.
    /// A job that Scribe already accepted keeps running there.
    var cancellable: Bool { extracting || (isYouTube && uploading) }

    func back() {
        preview = nil
        problem = nil
        note = nil
    }

    func suggest() async {
        if let reply = await perform("suggest", "Reading local metadata…") {
            if let value = reply.title { title = value }
        }
    }

    func search() async {
        guard active, !privateSession, !busy else { return }
        releases = nil
        let original = title, code = language
        var fields: [String: Any] = ["title": title, "language": language,
                                     "use_movie_id": isJellyfin && title == displayName]
        if !wyzieKey.isEmpty { fields["key"] = wyzieKey }
        guard !isYouTube,
              let reply = await perform("find", "Checking subtitle providers…", fields, online: true),
              original == title, code == language else { return }
        releases = reply.results ?? []
        if let notice = reply.notice, !notice.isEmpty { note = notice }
    }

    func download(_ release: SubtitleServicesReply.Release) async {
        guard releases?.contains(where: { $0.id == release.id }) == true else { return }
        guard let reply = await perform("download", "Checking subtitle timing…", ["id": release.id],
                                        online: true) else { return }
        origin = .found
        preview = reply
    }

    func generateFromHere() {
        back()
        page = .generate
        start = String(Int(max(0, min(duration - 1, playhead))))
        end = String(Int(min(duration, (Double(start) ?? 0) + 120)))
    }

    func fullMovie() {
        start = "0"
        end = String(Int(min(duration, 14_400)))
    }

    func local(_ url: URL) async {
        guard let reply = await perform("local", "Reading subtitles…", ["path": url.path]) else { return }
        origin = .added
        preview = reply
    }

    func fetch() async {
        guard configured, !reference.isEmpty else { return }
        guard let seconds = Double(offset), seconds.isFinite, seconds >= 0 else {
            problem = "Enter the clip start in seconds, or 0 for the full movie."
            return
        }
        guard let reply = await perform("fetch", "Fetching timed text…",
                                        ["server": server, "token": token, "reference": reference,
                                         "offset": seconds], online: true) else { return }
        origin = .scribe
        preview = reply
    }

    func save() async {
        guard preview != nil, let reply = await perform("save", isStream ? "Checking subtitles…" : "Saving subtitles…"),
              reply.path != nil || reply.srt != nil else { return }
        preview = nil
        if isStream, let srt = reply.srt {
            let track = playbackFiles.newTrack(language: reply.language ?? "und")
            let file = await JellyfinSubtitleFile.write(srt, for: track, name: reply.name)
            if let file { comes(file.url, origin, track.language) }
            guard let file, active, !privateSession, attach(file.url) else {
                problem = "Could not load the subtitles. Try another release."
                return
            }
            playbackFiles.keep(file, index: track.index, at: source.location)
            note = "Added to this playback."
            return
        }
        guard let path = reply.path else { return }
        let url = URL(fileURLWithPath: path)
        let name = url.lastPathComponent
        let accepted = attach(url)
        if isJellyfin {
            note = accepted ? "Requested \(name) for this playback." : "The player could not add \(name)."
        } else {
            note = accepted ? "Saved \(name) and requested playback." : "Saved \(name). The player could not add the track."
        }
    }

    func inspectTracks() async {
        guard source.kind == .local, active, !busy, !privateSession else { return }
        progress = "Reading local audio tracks…"
        defer { progress = nil }
        back()
        tracks = []
        do {
            let choices = try await audio.choices(for: source.location)
            guard active, !privateSession else { return }
            tracks = choices
            selectedTrack = 0
        } catch {
            problem = "macOS could not read an audio track in this file. Import a timed Scribe export instead."
        }
    }

    func prepare() async { confirmation = await checkedPlan(again: false) }

    /// The viewer knows that Scribe may have this video, and is asked once more before it is sent.
    func sendAgain() async {
        guard inDoubt else { return }
        confirmation = await checkedPlan(again: true)
    }

    /// Remove what this computer knows of the video. Scribe keeps its own.
    func forget() async {
        guard isKnown, !busy else { return }
        guard await forgetVideo() else {
            problem = "Could not remove the transcripts on this computer."
            return
        }
        stopWatching()
        isKnown = false
        inDoubt = false
        job = ""
        problem = nil
        note = "Forgotten on this computer. What Scribe has stays there. Sending this video again may cost money again."
    }

    func tryAgain() async {
        guard let agreed = unsent else { return }
        guard let plan = await checkedPlan(again: agreed.again) else { return }
        // The viewer agreed to this server and this interval, and to nothing else.
        if plan.origin == agreed.origin, plan.start == agreed.start, plan.end == agreed.end {
            await generate(plan)
        } else {
            confirmation = plan
        }
    }

    private func checkedPlan(again: Bool) async -> Confirmation? {
        guard active, !privateSession else { return nil }
        guard configured else {
            problem = Self.notConfigured
            return nil
        }
        let choice = tracks.first(where: { $0.id == selectedTrack })
        guard isStream || choice != nil,
              let reply = await perform("prepare", isYouTube ? "Checking the video…" : "Checking the interval…",
                                        ["server": server, "token": token, "start": start, "end": end,
                                         "duration": duration, "again": again], online: true) else { return nil }
        inDoubt = false
        if reply.doubt != nil {
            inDoubt = true
            isKnown = true
            unsent = nil
            problem = reply.message
            // The player goes on asking about a job that is there.
            if let id = reply.job, id > 0, reply.doubt != "failed" { sent(server, token) }
            return nil
        }
        if let known = reply.known {
            isKnown = true
            job = String(known)
            unsent = nil
            note = reply.ready == true
                ? "Scribe has transcribed this video already. Its text is in the subtitle menu when the video plays."
                : "This video is already at Scribe, job \(known). Nothing is sent again. \(Self.comesByItself(lasting: reply.lasting == true))"
            sent(server, token)
            return nil
        }
        guard let origin = reply.origin, let start = reply.start, let end = reply.end else { return nil }
        return Confirmation(origin: origin, choice: choice, start: start, end: end, youtube: isYouTube,
                            again: again)
    }

    /// No upload until the user has reviewed the origin, audio and archive policy.
    /// Extraction and upload are separate calls so a movie change or Cancel wins.
    func generate(_ plan: Confirmation) async {
        confirmation = nil
        guard active, !privateSession, !busy, !Task.isCancelled else { return }
        unsent = nil
        extracting = true
        var clip: SubtitleAudio.Clip?
        defer { clip?.remove(); extracting = false }
        if isStream {
            let reply = await perform("extract", isYouTube ? "Fetching the audio of this video…" : "Preparing audio on Jellyfin…",
                                      online: true)
            guard reply?.ready == true, extracting, active, !privateSession, !Task.isCancelled else {
                if isYouTube, active, !privateSession, let problem, problem != Self.canceled { unsent = plan }
                if let bytes = try? JSONSerialization.data(withJSONObject: [
                    "action": "discard", (isYouTube ? "youtube" : "jellyfin"): true, "private": true
                ] as [String: Any]) { _ = await send(bytes) }
                return
            }
        } else if let choice = plan.choice {
            progress = "Extracting the selected audio…"
            defer { progress = nil }
            do {
                clip = try await audio.export(.init(choice: choice, start: plan.start, end: plan.end))
            } catch {
                if extracting { problem = "Could not export this audio. Try a different track or interval." }
                return
            }
        } else { return }
        guard extracting, active, !privateSession, !Task.isCancelled else { return }
        extracting = false
        uploading = true
        defer { uploading = false }
        guard let reply = await perform("upload", "Sending audio to Scribe…",
                                        ["server": plan.origin, "token": token, "audio": clip?.url.path ?? ""],
                                        online: true) else {
            // The core knows for a YouTube video whether anything has left.
            if note == nil && problem != Self.canceled && !isYouTube {
                note = "Check Scribe Library before retrying. The server may have received the audio."
            }
            return
        }
        offset = String(plan.start)
        reference = ""
        if reply.remembered == true, reply.status != "failed", let id = reply.job {
            job = String(id)
            isKnown = true
            note = "Scribe job \(id) · \(reply.status ?? "queued"). \(Self.comesByItself(lasting: reply.lasting == true))"
            sent(plan.origin, token)
            return
        }
        updateJob(reply)
        if reply.status != "failed" { watching = reply.job }
    }

    func stopWatching() { watching = nil }

    func followJob(_ id: UInt64) async {
        defer { if watching == id { watching = nil } }
        for _ in 0..<720 {
            guard !Task.isCancelled, watching == id, active, job == String(id), configured, !privateSession else { return }
            if !reference.isEmpty {
                await fetch()
                return
            }
            try? await Task.sleep(for: .seconds(5))
            guard !Task.isCancelled, watching == id, active, job == String(id), configured, !privateSession else { return }
            if busy { continue }
            await check()
            if problem != nil { return }
        }
        note = "Still processing. Check this job again in Scribe Library."
    }

    func check() async {
        guard let id = UInt64(job), id > 0 else {
            problem = "Enter the number of a Scribe job."
            return
        }
        guard let reply = await perform("job", "Checking job \(id)…",
                                        ["server": server, "token": token, "id": id], online: true) else { return }
        updateJob(reply)
    }

    private func updateJob(_ reply: SubtitleServicesReply) {
        guard let id = reply.job, let status = reply.status else { return }
        job = String(id)
        let state = "Scribe job \(id) · \(status)"
        if let transcript = reply.transcript {
            page = .scribe
            reference = String(transcript)
            note = "\(state). Preview transcript \(transcript) to check the timing."
        } else if status == "failed" {
            problem = "\(state). Check the job in Scribe."
        } else {
            page = .scribe
            // The job could not be kept on this computer, and it may have cost money.
            note = isYouTube
                ? "\(state). Keep this video and this window open: the text arrives here. Otherwise find job \(id) in Scribe."
                : "\(state). Closing this window does not cancel the job."
        }
    }

    private func perform(_ action: String, _ message: String, _ fields: [String: Any] = [:],
                         online: Bool = false) async -> SubtitleServicesReply? {
        guard !busy, active, !(online && privateSession) else { return nil }
        if isStream && action == "suggest" { return nil }
        progress = message
        defer { progress = nil }
        note = nil
        problem = nil
        var request = fields
        request["action"] = action
        if fields["server"] != nil, let trustedIP { request["trusted_ip"] = trustedIP }
        if isYouTube { request["youtube"] = true }
        else if isJellyfin { request["jellyfin"] = true }
        else { request["media"] = source.location }
        request["private"] = privateSession
        guard let data = try? JSONSerialization.data(withJSONObject: request) else {
            problem = "Check the subtitle request."
            return nil
        }
        let reply = await send(data)
        guard active, !(online && privateSession) else {
            // Another video plays, but this one was accepted: the player follows it all the same.
            if reply.remembered == true, let server = fields["server"] as? String {
                sent(server, fields["token"] as? String ?? "")
            }
            if let id = reply.job, uploading, !closed, !privateSession {
                job = String(id)
                note = "Scribe accepted job \(id) for the previous movie. Check it in Scribe Library."
            }
            if !isJellyfin, let path = reply.path {
                note = "Saved \(URL(fileURLWithPath: path).lastPathComponent). Playback changed before it could be added."
            }
            return nil
        }
        if let error = reply.error {
            problem = error
            if reply.doubt != nil { (inDoubt, isKnown) = (true, true) }
            return nil
        }
        return reply
    }
}
