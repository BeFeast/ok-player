import AppKit
import COKPCore
import Observation

extension MediaSource {
    var isJellyfinStream: Bool { kind == .url && location.hasPrefix("okpjellyfin://") }
    /// The core lets it play on under a new content policy, as a film of the library.
    var outlivesPolicy: Bool { isJellyfinStream && location.withCString { okp_jellyfin_outlives_policy($0) } }
}

struct JellyfinTitle: Decodable, Identifiable, Equatable {
    let id, title, kind: String
    let series, overview: String?
    let year, season, episode: Int?
    let duration, position, progress: Double
    let artwork: Bool
    var artworkTag: String?
    /// The cover of the series an episode belongs to; `artwork` is a still of the episode.
    var seriesPoster: SeriesPoster? = nil
    var thumbTag: String?
    var genres: [String]? = nil
    var played: Bool? = nil
    var favorite: Bool? = nil
    var backdrop: Bool? = nil
    var multiple: Bool? = nil
    /// The edition the place belongs to, when it was kept on this computer. Opaque.
    var edition: String? = nil
    var lastPlayed: Double? = nil
    var remoteID, seriesID, device: String?
    var nextEpisode: Bool? = nil
    var previewFrom: Double? = nil
    var verifiedPath: String? = nil
    var filmHint: String? = nil
    var container, movieKey: String?
    var copies: [JellyfinTitle]?
    var dismissalKey: String?
    var dismissalDate: Int64?
    /// Out of ten, by the viewers.
    var rating: Double? = nil
    /// The series of an episode.
    var show: String? = nil

    struct SeriesPoster: Decodable, Equatable { let id, artworkTag: String }

    var caption: String {
        if let series, let season, let episode { return "\(series) · S\(season) E\(episode)" }
        return [kind, year.map { String($0) }].compactMap { $0 }.joined(separator: " · ")
    }

    /// Whether playing it asks for the version first. The core opens the one that the place belongs
    /// to at once, and every label has to say the same.
    var asksForVersion: Bool { multiple == true && edition == nil }

    var localStart: Double {
        !asksForVersion && position > 0 && (duration <= 0 || position < duration) ? position : 0
    }
}

struct JellyfinVersion: Decodable, Identifiable {
    let id, label: String
    var name, revision: String?
    /// The last place in the title is one in this file. Its name in `edition` can be a former one.
    var kept: Bool? = nil
    var audio, subtitles: [MovieStream]?
    /// What the file is made of.
    var facts: [MediaFact]? = nil
}

struct JellyfinPage: Decodable {
    let offset, first, last, total: Int
    let previous, next: Int?
}

struct JellyfinPairing: Equatable {
    let code: String
    let browserURL: URL?

    init(code: String, browserURL: URL?) {
        self.code = code
        // Only hand web URLs to Launch Services. The core owns server and route selection.
        self.browserURL = browserURL.flatMap { url in
            guard let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http",
                  url.host?.isEmpty == false, url.user == nil, url.password == nil else { return nil }
            return url
        }
    }
}

struct JellyfinHome: Decodable {
    let continuing, recent: [JellyfinTitle]
    /// The films that were added last, the newest first. Asked for with `films`.
    var films: [JellyfinTitle]? = nil
    /// The episode after one that was finished.
    var next: [JellyfinTitle]? = nil
    /// What is shown as added last: films, where the core has told them apart.
    var added: [JellyfinTitle] { films ?? recent }
    /// The rest of what was added last. None while `added` still has it.
    var episodes: [JellyfinTitle] { films == nil ? [] : recent.filter { $0.kind != "Movie" } }
}

/// A folder that a refusal has closed, under the library that listed it.
struct JellyfinClosedFolder: Decodable, Hashable {
    let root, id: String
}

private struct PlaylistPolicyFailure: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

struct JellyfinReply: Decodable {
    var error: String?
    var expired: Bool?
    var serverChanged: Bool?
    var otherProfile: Bool?
    var policyRefusal: Bool?
    var code, user: String?
    var server, credential: String?
    var quickConnectURL: URL?
    var libraries: [JellyfinNode]?
    var entries: [JellyfinNode]?
    var nextOffset: Int?
    var sortable: Bool?
    var preferenceProfile: String?
    var accessDenied: Bool?
    var closed: [JellyfinClosedFolder]?
    var items: [JellyfinTitle]?
    var home: JellyfinHome?
    /// What came to each library lately.
    var fresh: [JellyfinArrival]?
    /// How far the list of hidden folders is: `loading`, `ready`, or `later` with the seconds until then.
    var folders: String?
    var missing: String?
    var reloadFolder: Bool?
    var again: Double?
    /// The number of the set of hidden folders. With another one, all that is shown is asked for again.
    var hiddenSet: Int?
    var refill: Bool?
    /// The number of the news that this answer is right for.
    var news: UInt64?
    /// The list behind `discover` is another one. With `moviesFrom` its pages are read again from there.
    var movies: Bool?
    var moviesFrom: Int?
    var folderNews: [JellyfinFolderNews]?
    var reread: [JellyfinFolderKey]?
    var searchItems: [JellyfinTitle]?
    var images: [String: Data]?
    var details: MovieDetails?
    var multiple: Bool?
    var versions: [JellyfinVersion]?
    var version: String?
    var stream: String?
    var canResume: Bool?
    var page: JellyfinPage?
    var genres: [String]?
    var years: [Int]?
    var scopeCounts, genreCounts: [String: Int]?
    var hint: String?
    var verifiedLAN: Bool?
    var viewing, writable, sync, saved, reported, revokePending, watching, unknown: Bool?
    var resumeAt, previewFrom: Double?
    /// The row that Play Next puts into the queue of the session.
    var queueStream: String?
    var playlistProfile: String?
    var playlistEntries: [SavedPlaylistEntry]?
    var playlistVersionChoices: [JellyfinPlaylistVersionChoice]?
    var playlistStreams: [String]?
    var playlistBatch: UUID?
    var ticket: String?
    var checked, total: Double?
    var identical, canReport: Bool?
    var verifiedPath: String?
}

struct JellyfinPlaylistVersionChoice: Decodable {
    let item: UUID
    let label: String
}

/// A single opaque value from the core. Only the core interprets its origin and expiry.
struct JellyfinHintCache {
    let directory: URL
    var file: URL { directory.appendingPathComponent("address-hint") }

    private func valid(_ hint: String) -> Bool {
        (1...256).contains(hint.utf8.count) && Data(base64Encoded: hint)?.base64EncodedString() == hint
    }

    private func fileType(at url: URL) -> FileAttributeType? {
        let attributes = try? FileManager.default.attributesOfItem(atPath: url.path)
        return attributes?[.type] as? FileAttributeType
    }

    private var regularFile: Bool {
        fileType(at: directory) == .typeDirectory && fileType(at: file) == .typeRegular
    }

    func load() -> String? {
        guard regularFile, let input = try? FileHandle(forReadingFrom: file) else { return nil }
        defer { try? input.close() }
        guard let bytes = try? input.read(upToCount: 257),
              let hint = String(data: bytes, encoding: .utf8), valid(hint) else { return nil }
        return hint
    }

    func save(_ hint: String) {
        guard valid(hint) else { return }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        guard fileType(at: directory) == .typeDirectory else { return }
        try? Data(hint.utf8).write(to: file, options: .atomic)
    }

    func clear() {
        guard regularFile else { return }
        try? FileManager.default.removeItem(at: file)
    }
}

/// The sign-outs as the core has numbered them. A sign-in says after which one it was asked for: one that
/// was asked for before the last is over before it begins.
struct JellyfinSignOuts {
    private var last: UInt64 = 0

    /// The request as the core wants it. `signOut` is called when it leaves the account.
    mutating func passes(_ request: [String: Any], signOut: () -> UInt64) -> [String: Any] {
        let action = request["action"] as? String ?? ""
        if ["logout", "disconnect", "connect", "login"].contains(action) { last = signOut() }
        guard ["connect", "login", "restore"].contains(action) else { return request }
        return request.merging(["after": last]) { _, new in new }
    }
}

/// What the library needs of the core. The tests of the wiring put their own in its place.
protocol JellyfinClient: AnyObject {
    func send(_ request: [String: Any], reply: @escaping (JellyfinReply) -> Void)
    func cancelPendingObservations()
    func allowScenes(_ allowed: Bool)
    func authorizeQueue(of session: OpaquePointer)
    func share(with server: OpaquePointer)
    func news() -> UInt64
    func networkChanged()
}

/// One serial queue owns the opaque client. A stream is a single-use local
/// reference. Neither the server's URL nor its token is passed to the decoder.
private final class JellyfinConnection: JellyfinClient {
    private let queue = DispatchQueue(label: "OKPlayer.Jellyfin", qos: .userInitiated)
    private let handle = okp_jellyfin_new()
    private let lock = NSLock()
    private var viewingEpoch = 0
    private var signOuts = JellyfinSignOuts()

    deinit { if let handle { okp_jellyfin_free(handle) } }

    func cancelPendingObservations() {
        lock.withLock {
            viewingEpoch &+= 1
            // A stop can already be checking the edition and server position.
            // Revoke its grant now, without waiting for the serial queue.
            if let handle { okp_jellyfin_cancel_reports(handle) }
        }
    }

    /// At once, ahead of what waits in the queue: a download may be running.
    func allowScenes(_ allowed: Bool) {
        if let handle { okp_jellyfin_allow_scenes(handle, allowed) }
    }

    /// The session asks this client on its own worker, never on the caller.
    func authorizeQueue(of session: OpaquePointer) {
        if let handle { okp_session_set_jellyfin(session, handle) }
    }

    /// Phones browse with this client on the server's threads.
    func share(with server: OpaquePointer) {
        if let handle { okp_remote_set_jellyfin(server, handle) }
    }

    /// Grows when something new has been read from the server. It waits for nothing.
    func news() -> UInt64 { handle.map { okp_jellyfin_news($0) } ?? 0 }

    func networkChanged() {
        if let handle { okp_jellyfin_network_changed(handle) }
    }

    /// What the last account gave out ends here, not when the queue comes to this request: the server
    /// may say nothing for long.
    private func leavesAccount(_ request: [String: Any]) -> [String: Any] {
        guard let handle else { return request }
        return lock.withLock { signOuts.passes(request) { okp_jellyfin_sign_out(handle) } }
    }

    func send(_ request: [String: Any], reply: @escaping (JellyfinReply) -> Void) {
        let request = leavesAccount(request)
        let sample = request["action"] as? String == "observe"
        let epoch = lock.withLock { viewingEpoch }
        queue.async { [self] in
            // A previous request may have blocked this queue during sign-out,
            // revocation, a history clear or a transition to Private Session.
            if sample, lock.withLock({ epoch != viewingEpoch }) {
                DispatchQueue.main.async { reply(JellyfinReply()) }
                return
            }
            let result = execute(request)
            DispatchQueue.main.async { reply(result) }
        }
    }

    private func execute(_ request: [String: Any]) -> JellyfinReply {
        let failure = JellyfinReply(error: "Could not read the library response.")
        guard let handle, let bytes = try? JSONSerialization.data(withJSONObject: request),
              let raw = String(decoding: bytes, as: UTF8.self).withCString({ okp_jellyfin_request(handle, $0) })
        else { return failure }
        defer { okp_string_free(raw) }
        if request["action"] as? String == "news" {
            let news = try? JSONDecoder().decode(JellyfinNewsReply.self, from: Data(String(cString: raw).utf8))
            return news?.reply ?? failure
        }
        return (try? JSONDecoder().decode(JellyfinReply.self, from: Data(String(cString: raw).utf8))) ?? failure
    }
}

@Observable
final class JellyfinLibrary {
    typealias Send = ([String: Any], @escaping (JellyfinReply) -> Void) -> Void
    enum Shelf: String, CaseIterable {
        case home = "Home"
        case movies = "Movies"
        case tonight = "Tonight"

        var label: String {
            switch self {
            case .home: "Overview"
            case .movies: "All films"
            case .tonight: "Tonight"
            }
        }
        var symbol: String {
            switch self {
            case .home: "rectangle.grid.2x2"
            case .movies: "film.stack"
            case .tonight: "moon.stars"
            }
        }
    }
    enum Scope: String, CaseIterable {
        case all = "All", unseen = "Unwatched", started = "In progress", favorites = "Favorites"
        var key: String {
            switch self {
            case .all: "all"
            case .unseen: "unseen"
            case .started: "started"
            case .favorites: "favorites"
            }
        }
    }
    enum Order: String, CaseIterable {
        case year = "Newest first", title = "Title A–Z", shortest = "Time left"
        var key: String {
            switch self {
            case .title: "title"
            case .year: "year"
            case .shortest: "shortest"
            }
        }
    }

    var keepSignedIn = true
    private(set) var restoring = false
    private(set) var sessionNotice: String?
    private(set) var canRetryRestore = false
    private(set) var needsFreshLogin = false
    var canForgetSignIn: Bool { canRetryRestore || needsFreshLogin }
    var supportsSavedLogin: Bool { sessionStore != nil }
    @ObservationIgnored private var sessionStore: JellyfinSessionStore?
    @ObservationIgnored private var sessionGeneration = 0
    @ObservationIgnored private var usingSavedLogin = false
    @ObservationIgnored private var pendingSignInWrites = 0
    /// The saved sign-in while its server cannot be reached. It is taken up again by itself: see `tryAgain`.
    @ObservationIgnored private var unreached: JellyfinSavedSession?
    @ObservationIgnored private var unreachedNotice: String?
    /// Counts the waits. Only the last one that was begun ends in something.
    @ObservationIgnored private var comeback = 0
    @ObservationIgnored private var comebackTries = 0
    /// One request at a time: a server that is silent holds it for some seconds.
    @ObservationIgnored private var comebackRuns = false
    @ObservationIgnored private var networkWatch: AnyObject?
    @ObservationIgnored private var wakeWatch: NSObjectProtocol?

    var server = ""
    private var configuredServer: String?
    var isConfiguredServer: Bool { !server.isEmpty && server == configuredServer }
    private(set) var verifiedLAN = false
    var username = ""
    var query = ""
    var selection: JellyfinTitle? {
        get { selectedTitle }
        set {
            // A context menu can outlive the shelf that presented it.
            if let newValue, !containsResult(newValue) && !viewingHistory.contains(newValue)
                && !containsLookup(newValue) && !offered.contains(newValue) && !containsVideo(newValue) && nextEpisode != newValue
                && !continuing.contains(newValue) && !next.contains(newValue) && !fresh.contains(where: { $0.title == newValue }) { return }
            if newValue != nil { clearRefusal() }
            let opens = glancing && !takesGlance && newValue?.id == selectedTitle?.id
            glancing = takesGlance && newValue != nil
            selectedTitle = newValue
            if opens, !glancing { tellOpened() }
        }
    }
    /// The title is on the big screen because the pointer or an arrow key came to it. Nothing was opened:
    /// the list beside it goes on as it was. Its tracks can be chosen and it plays from there.
    private(set) var glancing = false
    @ObservationIgnored private var takesGlance = false
    /// The viewer has opened the title.
    var isOpen: Bool { selectedTitle != nil && !glancing }
    let cinema: CinemaModel

    func glance(_ item: JellyfinTitle) {
        // What is opened stays, and so does a title that is about to play.
        guard user != nil, !applyingVisibility, !policyOwed, !busy, !isOpen, selectedTitle?.id != item.id else { return }
        takesGlance = true
        selection = item
        takesGlance = false
        if selectedTitle?.id == item.id { cinema.node = nil }
    }

    /// An entry that is no title. Its picture comes on the screen.
    func glance(_ node: JellyfinNode) {
        guard user != nil, !applyingVisibility, !busy, !isOpen, cinema.node !== node else { return }
        if glancing { selection = nil }
        cinema.node = node
    }

    private func tellOpened() {
        guard let opened = selectedTitle, asksForFolders, !previewing, !applyingVisibility, !policyOwed else { return }
        // Its page goes on to open it, also when a folder hides it later.
        send(["action": "opened", "id": opened.id]) { _ in }
    }
    private var selectedTitle: JellyfinTitle? {
        didSet {
            guard selectedTitle?.id != oldValue?.id else { return }
            if selectedTitle == nil { glancing = false }
            if !glancing { tellOpened() }
            versions = []
            followingEpisode = nil
            failedPlay = nil
            details = nil
            similar = []
            keepsPage = false
            if selectedTitle == nil {
                trail = []
                offered = []
            }
            movieVersions = []
            selectedVersion = nil
            multipleSources = false
            detailsFailed = false
            if oldValue != nil {
                revision += 1
                busy = false
                problem = nil
            }
        }
    }
    private(set) var similar: [JellyfinTitle] = []
    // Films offered by the pages opened since the last shelf, and the way back.
    private var offered: [JellyfinTitle] = []
    private var trail: [JellyfinTitle] = []

    func loadSimilar(_ item: JellyfinTitle) {
        guard !previewing, selection == item, similar.isEmpty, !applyingVisibility, user != nil else { return }
        send(["action": "similar", "id": item.id]) { [weak self, current = revision, epoch = account] reply in
            guard let self, epoch == account, selection == item else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard current <= revision, let items = reply.items else { return }
            offered += items.filter { !self.offered.contains($0) }
            similar = items
        }
    }

    func openSimilar(_ item: JellyfinTitle) {
        guard let from = selection, similar.contains(item) else { return }
        trail.append(from)
        selection = item
    }

    /// Return to the film that led here, then to the shelf.
    func closeSelection() {
        if let previous = trail.popLast() {
            selectedTitle = previous
        } else if directory != nil || !searchTerm.isEmpty {
            // It stays on the screen beside its list.
            glancing = selectedTitle != nil
        } else { selection = nil }
    }

    @ObservationIgnored private var keepsPage = false

    /// A trailer is part of reading about the film. Leaving it returns here.
    func keepPageOnce() { keepsPage = selection != nil }

    @ObservationIgnored private var scouted: (account: Int, ahead: Bool)?

    /// Whether the actors on screen are named. Of this Mac, not of the account.
    private(set) var namesScenes = true
    @ObservationIgnored private var sceneStore: JellyfinSceneStore?
    @ObservationIgnored var allowScenes: (Bool) -> Void = { _ in }
    /// The switch was used. The player asks again for what it needs, and In Focus follows.
    @ObservationIgnored var namesScenesChanged: () -> Void = {}

    func useSceneStore(_ store: JellyfinSceneStore) {
        sceneStore = store
        namesScenes = store.isOn
        allowScenes(namesScenes)
    }

    func setNamesScenes(_ on: Bool) {
        guard on != namesScenes else { return }
        namesScenes = on
        sceneStore?.save(on)
        // The core stops here, also a download. Nothing waits for the server.
        allowScenes(on)
        scouted = nil
        namesScenesChanged()
    }

    /// Who is on screen in `source`. Nil while the switch is off and in a private session, where
    /// nobody looks: then In Focus has only the cast.
    func onScreen(_ source: MediaSource, at seconds: Double,
                  ask: (String, Double) -> FocusOverlay.OnScreen? = FocusRequest.onScreen) -> FocusOverlay.OnScreen? {
        namesScenes && !privateSession && source.isJellyfinStream ? ask(source.location, seconds) : nil
    }

    /// The rest of the library waits while the player or an album plays.
    func prepareScenes(during status: Status, plentiful: @autoclosure () -> Bool) {
        let resting = status != .opening && status != .playing && (musicTrack == nil || musicPaused)
        prepareScenes(ahead: resting && plentiful())
    }

    /// Let the core work out who is on screen in an open film and, while power
    /// is plentiful, in the rest of the library ahead of time.
    func prepareScenes(ahead: Bool) {
        guard namesScenes, user != nil, !applyingVisibility, !policyOwed, !privateSession, !previewing,
              scouted?.account != account || scouted?.ahead != ahead else { return }
        scouted = (account, ahead)
        send(["action": "scout", "library": ahead]) { _ in }
    }

    private(set) var details: MovieDetails?
    private(set) var detailsFailed = false
    private(set) var failedPlay: String?
    private(set) var movieVersions: [JellyfinVersion] = []
    private(set) var multipleSources = false
    var selectedVersion: String? {
        didSet {
            audioIndex = nil
            subtitleIndex = nil
            if selectedVersion != oldValue { cancelComparison() }
        }
    }
    var audioIndex: Int?
    var subtitleIndex: Int?
    var chosen: JellyfinVersion? { movieVersions.first { $0.id == selectedVersion } }

    func loadDetails(_ item: JellyfinTitle) {
        guard !previewing, selection == item, user != nil, !applyingVisibility, details == nil, !busy else { return }
        detailsFailed = false
        send(["action": "details", "id": item.id]) { [weak self, current = revision, epoch = account] reply in
            guard let self, epoch == account, current == revision, selection == item else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard let page = reply.details else { detailsFailed = true; return }
            details = page
            movieVersions = reply.versions ?? []
            multipleSources = reply.multiple == true
            // A place kept here names its edition. Nothing else picks one of several.
            selectedVersion = multipleSources
                ? movieVersions.first(where: { item.edition != nil && ($0.kept == true || $0.revision == item.edition) })?.id
                : movieVersions.first?.id
            versions = []
        }
    }

    private(set) var versions: [JellyfinVersion] = []
    private(set) var user: String?
    private(set) var showAdult = false
    private(set) var applyingVisibility = false
    var canChangeVisibility: Bool { user != nil && !applyingVisibility }
    /// The server has not answered the content policy, so nothing is listed. The account stays and what plays
    /// goes on. The next request sends the policy again, ahead of itself.
    private(set) var policyOwed = false
    /// Why, while it is owed.
    private(set) var policyProblem: String?
    /// The owed policy is on its way again. What is asked for meanwhile waits for its answer.
    private(set) var payingPolicy = false
    /// Goes up with each content policy that is about to be sent.
    @ObservationIgnored private(set) var policyTurn = 0
    /// Titles of Play Next whose rows the core has not given out yet.
    @ObservationIgnored private var pendingRows = 0
    /// Rows that came while a policy was on its way. The session holds the titles that it has by then, and
    /// would show these by name.
    @ObservationIgnored private var lateRows: [() -> Void] = []
    /// Goes up when the viewer signs out or the sign-in has ended. An account that is only put aside, as
    /// for a private session, comes back, and what waits for it stays.
    @ObservationIgnored private(set) var accountEnds = 0
    /// The account of a private session is another sign-in than the one from before it.
    var detachesInPrivate: Bool { sessionStore != nil }
    /// The viewer asked for a refresh while it was on its way, perhaps after a library was hidden.
    @ObservationIgnored private var refreshesAgain = false
    @ObservationIgnored private var afterPolicy: [(request: [String: Any], reply: (JellyfinReply) -> Void)] = []
    /// The last policy that got through showed adult content: what plays may be of it.
    @ObservationIgnored private var adultApplied = false
    /// A policy that is owed is sent again after this time by itself: a phone and a film that plays wait for it too.
    static let policyRetry: TimeInterval = 30
    @ObservationIgnored var later: (TimeInterval, @escaping () -> Void) -> Void = { delay, work in
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }
    @ObservationIgnored private var policyTries = 0
    let quickConnectCopy = QuickConnectCopy()
    @ObservationIgnored var quickConnectPollInterval: TimeInterval = 5
    @ObservationIgnored var openQuickConnectURL: (URL) -> Bool = { NSWorkspace.shared.open($0) }
    private(set) var browserFailed = false
    private(set) var pairing: JellyfinPairing? {
        didSet {
            guard oldValue != pairing else { return }
            quickConnectCopy.dismiss()
            browserFailed = false
        }
    }
    var code: String? { pairing?.code }
    private var requestProblem: String?
    // A list refresh must leave the result of album recovery visible.
    private var albumRecoveryProblem: String?
    private(set) var problem: String? {
        get { albumRecoveryProblem ?? requestProblem }
        set { requestProblem = newValue }
    }
    /// The message of the last refused folder. It leaves when another one is opened.
    @ObservationIgnored private var refusal: String?
    func clearLoginProblem() { if user == nil { problem = nil } }
    private(set) var busy = false
    private(set) var shelf = Shelf.home
    private(set) var searchTerm = ""
    // Keep the entire ordered discovery result. Switching between Tonight's
    // two views must not reshuffle or issue another request.
    private var results: [JellyfinTitle] = []
    private func containsResult(_ item: JellyfinTitle) -> Bool {
        results.contains { $0 == item || $0.copies?.contains(item) == true }
    }

    private func containsLookup(_ item: JellyfinTitle) -> Bool {
        lookupResults.contains { $0 == item || $0.copies?.contains(item) == true }
    }

    func copies(for item: JellyfinTitle) -> [JellyfinTitle] {
        if let directory {
            let files = directory.files(of: item)
            return files.count > 1 ? files : []
        }
        let matches: (JellyfinTitle) -> Bool = {
            $0.id == item.id || $0.copies?.contains(where: { $0.id == item.id }) == true
        }
        guard let card = results.first(where: matches) ?? lookupResults.first(where: matches),
              let copies = card.copies, !copies.isEmpty else { return [] }
        return [card] + copies
    }
    static let quickPickLimit = 3
    var showAllTonight = false
    private var isTonight: Bool { shelf == .tonight && searchTerm.isEmpty }
    var tonightMatchCount: Int { isTonight ? results.count : 0 }
    var canExpandTonight: Bool { tonightMatchCount > Self.quickPickLimit }
    var showingTonightPicks: Bool { isTonight && !(showAllTonight && canExpandTonight) }
    var items: [JellyfinTitle] {
        showingTonightPicks ? Array(results.prefix(Self.quickPickLimit)) : results
    }
    private(set) var page: JellyfinPage?
    private(set) var posters: [String: NSImage] = [:]
    private(set) var failedHomePosters: Set<String> = []
    private(set) var backdrops: [String: NSImage] = [:]
    private(set) var continuing: [JellyfinTitle] = []
    private(set) var recent: [JellyfinTitle] = []
    private(set) var newEpisodes: [JellyfinTitle] = []
    private(set) var next: [JellyfinTitle] = []
    /// The film or episode that was watched last and not to its end.
    var begun: JellyfinTitle? {
        privateSession ? nil : continuing.first { ($0.kind == "Movie" || $0.kind == "Episode") && $0.localStart > 0 }
    }
    private(set) var fresh: [JellyfinArrival] = [] {
        didSet { newTitles = fresh.isEmpty ? [:] : CinemaShelves.news(fresh, isPrivate: privateSession) }
    }
    /// How many titles are new in each library, by its ID.
    private(set) var newTitles: [String: Int] = [:]
    /// Videos that are neither a film nor part of a series are in the same rail.
    var newEpisodesTitle: String {
        newEpisodes.contains { $0.kind == "Video" } ? "New episodes and videos" : "New episodes"
    }
    private var homeTitles: [JellyfinTitle] { continuing + recent + newEpisodes }
    private(set) var genres: [String] = []
    private(set) var years: [Int] = []
    private(set) var year: Int?
    private(set) var scopeCounts: [String: Int] = [:]
    private(set) var genreCounts: [String: Int] = [:]
    private(set) var loading = false
    var genre = ""
    var scope = Scope.all
    var order = Order.year
    var minutes = 90
    var keep: String?
    private var previous: [String] = []
    private var homeReady = false
    private var seed: UInt32 = .random(in: .min ... .max)
    private var movieList: [JellyfinTitle] = []
    private var indexed = false
    // Movie pages are owned by the account, independently of the current
    // search. Keep one request in flight and resume at its next server offset.
    private var fetchingMovies = false
    private var hasMovieRows = false
    private var projectedThrough = 0
    private struct GridFilter: Equatable {
        let order: Order
        let scope: Scope
        let genre: String
        let year: Int?
    }
    private var cachedFilter: GridFilter?
    private var gridFilter: GridFilter { GridFilter(order: order, scope: scope, genre: genre, year: year) }
    /// Changes when the viewer wants another list of films, not when the server has another one.
    var gridOrder: String {
        [order.key, scope.key, genre, year.map { String($0) } ?? "", String(minutes)].joined(separator: "|")
    }
    private var onMovieShelf: Bool { shelf != .home && searchTerm.isEmpty }
    @ObservationIgnored private var revision = 0
    @ObservationIgnored private var browsing = 0
    @ObservationIgnored private var projection = 0
    @ObservationIgnored private var account = 0
    @ObservationIgnored private var appliedPrivateLibraries = Set<String>()
    @ObservationIgnored private var imageOrder: [String] = []
    @ObservationIgnored private var presentedPosters: [UUID: String] = [:]
    @ObservationIgnored private var imageVersions: [String: String] = [:]
    @ObservationIgnored private var waiting: [String] = []
    @ObservationIgnored private var loadingImages = false
    @ObservationIgnored private var imageRetries: Set<String> = []
    @ObservationIgnored private var requested: Set<String> = []
    @ObservationIgnored private var wideRequests: Set<String> = []
    @ObservationIgnored private var previewing = false
    @ObservationIgnored private let transport: Send
    @ObservationIgnored var lanRoute: () -> [String: String]? = { nil }
    @ObservationIgnored var hintCache: () -> JellyfinHintCache? = { nil }
    @ObservationIgnored var privateLibraries: () throws -> [String] = { [] }
    @ObservationIgnored var stopDirectPlay: () -> Void = {}
    @ObservationIgnored var hasPlaylistStreams: () -> Bool = { false }
    @ObservationIgnored var visibilityChanged: (() -> Void)?
    @ObservationIgnored var viewingChanged: (() -> Void)?
    /// The offered episode is about to open as this.
    @ObservationIgnored var nextEpisodeOpens: ((MediaSource) -> Void)?
    /// The regular profile is ready, or there is no sign-in to wait for.
    @ObservationIgnored var signInSettled: (() -> Void)?
    /// Lets a session authorize the Jellyfin rows of its restored queue.
    @ObservationIgnored private(set) var authorizeQueue: (OpaquePointer) -> Void = { _ in }
    /// Lets the remote-control server browse with this library's client.
    @ObservationIgnored private(set) var shareClient: (OpaquePointer) -> Void = { _ in }
    @ObservationIgnored var editViewingHistory: ((HistoryAction) -> DispatchResult)?
    @ObservationIgnored var libraryVisible: () -> Bool = { false }
    @ObservationIgnored private var viewingDirectory: URL?
    @ObservationIgnored private var viewingDataDirectory: URL?
    @ObservationIgnored private var posterCacheDirectory: URL?
    @ObservationIgnored private var retentionDays = 0
    @ObservationIgnored private var viewingRequest = 0
    @ObservationIgnored private var lookupRequest = 0
    @ObservationIgnored private var lookupResults: [JellyfinTitle] = []
    /// Direct Play issues a new route on every open. Window fitting compares
    /// editions within this account generation, never the single-use URL.
    struct PlaybackEdition: Equatable {
        let account: Int
        let item: String
        let version: String?
    }
    @ObservationIgnored private var openedEdition: (source: MediaSource, edition: PlaybackEdition, title: JellyfinTitle)?
    @ObservationIgnored private var thumbnailSource: MediaSource?
    @ObservationIgnored private var thumbnailEpoch = 0
    @ObservationIgnored var playbackThumbnailChanged: ((MediaSource, CGImage?) -> Void)?

    func playbackEdition(for source: MediaSource?) -> PlaybackEdition? {
        guard !privateSession, let openedEdition, openedEdition.source == source,
              openedEdition.edition.account == account else { return nil }
        return openedEdition.edition
    }

    /// The film an open stream belongs to, for the subtitles chosen there. A film that came back
    /// with the player can play before its account is known.
    func subtitleFilm(_ listing: JellyfinSubtitleReply?) -> JellyfinSubtitleMemory.Film {
        guard !privateSession else { return .nobody }
        guard let listing else { return .unknown }
        guard let item = listing.item, let edition = listing.edition else { return .nobody }
        guard let preferenceProfile else { return user == nil || applyingVisibility ? .unknown : .nobody }
        return .film(JellyfinSubtitleMemory.digest(account: preferenceProfile, item: item, version: edition))
    }

    /// The same film by its names, for the files that are kept for it. None while the files from before a
    /// sign-out are still to be marked for removal: a new one would go with them.
    func subtitleEdition(_ listing: JellyfinSubtitleReply?) -> JellyfinStoredSubtitles.Edition? {
        guard !privateSession, let preferenceProfile, let item = listing?.item, let edition = listing?.edition,
              sortStore?.leftProfiles.contains(preferenceProfile) != true
        else { return nil }
        return .init(account: preferenceProfile, item: item, edition: edition)
    }

    /// The viewer signed out of this account, and nothing of it stays here. Not when it has only expired. False
    /// when its files could not even be marked for removal.
    @ObservationIgnored var accountSignedOut: ((String) -> Bool)?
    /// The account that is here, or was until its sign-in ended.
    @ObservationIgnored private var knownProfile: String?

    /// Whose sign-in the Keychain has. It can be forgotten in a launch that did not reach its server, and it need
    /// not be the account that was used last.
    private func keychainHas(_ profile: String?) { sortStore?.savedProfile = profile }

    private func leaves(_ account: String) {
        guard accountSignedOut?(account) == false else { return }
        sortStore?.leftProfiles.append(account)
        sessionNotice = "Signed out. The subtitles kept for this account could not be removed yet. Free some space on the disk, then open OK Player again."
    }

    /// Those of an earlier launch that could not be marked then.
    func removeLeftAccounts() {
        guard let sortStore, let accountSignedOut else { return }
        let left = sortStore.leftProfiles
        guard !left.isEmpty else { return }
        sortStore.leftProfiles = left.filter { !accountSignedOut($0) }
    }

    func subtitleChoicesRemain() { problem = "The saved subtitle choices could not be removed." }

    /// What this library opened as `source`, while its account is signed in.
    func playbackTitle(for source: MediaSource?) -> JellyfinTitle? {
        playbackEdition(for: source) == nil ? nil : openedEdition?.title
    }

    private func clearPlaybackThumbnail() {
        guard let source = thumbnailSource else { return }
        thumbnailSource = nil
        thumbnailEpoch &+= 1
        playbackThumbnailChanged?(source, nil)
    }

    /// Only the library that issued this stream can resolve its
    /// picture. Now Playing gets the picture, never this opaque route.
    func updatePlaybackThumbnail(_ snapshot: SessionSnapshot, guestQueue: Bool) {
        guard !guestQueue, !privateSession, snapshot.hasActiveMedia, !applyingVisibility, !previewing,
              user != nil, let source = snapshot.source, source.isJellyfinStream,
              playbackThumbnailChanged != nil else {
            clearPlaybackThumbnail()
            return
        }
        guard let edition = playbackEdition(for: source), let item = openedEdition?.title else {
            updateSavedThumbnail(snapshot, source: source)
            return
        }
        guard thumbnailSource != source else { return }
        clearPlaybackThumbnail()
        thumbnailSource = source

        let id = edition.item
        // Show an available cover immediately, including while a higher
        // priority wide image is being fetched. Never replace it with nil.
        let poster = imageVersions[id] == item.artworkTag ? posters[id] : nil
        let wide = item.backdrop == true ? backdrops[id] : nil
        if let cached = wide ?? poster, let image = Self.videoCrop(cached) {
            playbackThumbnailChanged?(source, image)
            if wide != nil || (item.thumbTag == nil && item.backdrop != true) { return }
        }
        guard item.artwork || item.backdrop == true || item.thumbTag != nil else { return }
        requestThumbnail(["action": "videothumbnail", "id": id], key: id, source: source) {
            $0.playbackEdition(for: source) == edition
        }
    }

    // Saved queues can open without browsing. Wait for an actual video
    // reader before asking the core to verify this opaque occurrence.
    private func updateSavedThumbnail(_ snapshot: SessionSnapshot, source: MediaSource) {
        guard let profile = playlistProfile, snapshot.status != .opening, snapshot.video != nil else {
            clearPlaybackThumbnail()
            return
        }
        guard thumbnailSource != source else { return }
        clearPlaybackThumbnail()
        thumbnailSource = source
        requestThumbnail(["action": "playlistthumbnail", "stream": source.location],
                         key: "current", source: source) { $0.playlistProfile == profile }
    }

    private func requestThumbnail(_ request: [String: Any], key: String, source: MediaSource,
                                  isValid: @escaping (JellyfinLibrary) -> Bool) {
        send(request) { [weak self, epoch = account, generation = thumbnailEpoch] reply in
            guard let self, epoch == account, !privateSession else { return }
            // Expiration applies to the login even after skipping to a local
            // file. Only the image belongs to the original queue row.
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard generation == thumbnailEpoch, thumbnailSource == source,
                  !applyingVisibility, isValid(self),
                  let bytes = reply.images?[key], let image = NSImage(data: bytes),
                  let thumbnail = Self.videoCrop(image) else { return }
            playbackThumbnailChanged?(source, thumbnail)
        }
    }

    private static func videoCrop(_ image: NSImage) -> CGImage? {
        guard let frame = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else { return nil }
        let w = CGFloat(frame.width), h = CGFloat(frame.height)
        let width = min(w, h * 16 / 9), height = min(h, w * 9 / 16)
        return frame.cropping(to: CGRect(x: (w - width) / 2, y: (h - height) / 2,
                                         width: width, height: height)) ?? frame
    }

    @ObservationIgnored private var armed: String?
    /// What was followed when a new content policy was sent, and where it is since. It is followed again once the
    /// policy got through, also when it is paused by then.
    /// `rounds`: how often it played to its end meanwhile.
    @ObservationIgnored private var followed: (sample: ViewingSample, moved: Bool, rounds: Int)?
    /// What was open when the viewer cleared the places or switched the private session, or what the
    /// core refused: it is not followed again until it is opened anew.
    @ObservationIgnored private var clearedStream: String?
    /// Tells the core what happens to a film whose place may have to stay out of the history. Not a request
    /// of the client: it waits for no server.
    @ObservationIgnored var filmEvent: ([String: Any]) -> Bool = { event in
        guard let bytes = try? JSONSerialization.data(withJSONObject: event) else { return false }
        return String(decoding: bytes, as: UTF8.self).withCString { okp_jellyfin_film_event($0) }
    }
    /// How often the viewer cleared the places.
    @ObservationIgnored private var clearings = 0
    /// The film the player has open, also when nothing is kept of it.
    @ObservationIgnored private var openFilm: String?
    @ObservationIgnored private var openFilmSettles = false
    @ObservationIgnored private var lastSample: ViewingSample?
    @ObservationIgnored var seekClock: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    @ObservationIgnored private var lastSent: TimeInterval = 0
    @ObservationIgnored private var checkpoints = 0
    /// The checkpoints on their way. The clock waits for all of them, a pause for all but one: a server
    /// that is silent for seconds would collect them, with every library request behind.
    @ObservationIgnored private var checking: Set<Int> = []
    /// The last checkpoint the core was told.
    @ObservationIgnored private var told: ViewingSample?
    @ObservationIgnored private var cancelPendingObservations: () -> Void = {}
    @ObservationIgnored private var pendingStops = 0
    @ObservationIgnored private var quitCallbacks: [() -> Void] = []
    private(set) var viewingHistory: [JellyfinTitle] = []
    private(set) var privateSession = false
    private(set) var viewingAvailable = false
    private(set) var playlistProfile: String?
    private(set) var viewingWritable = false
    private(set) var syncEnabled = false
    private(set) var changingConsent = false
    private(set) var revokePending = false
    /// Puts a row of the library behind what plays. The queue is the session's (#1827).
    @ObservationIgnored var playNext: (MediaSource) -> Void = { _ in }
    /// The titles of the rows that Play Next has given out, by their address. An address ends with the
    /// account and with the player, and so does this.
    private var nextTitles: [String: JellyfinTitle] = [:]
    /// The address of the row that plays next.
    private var nextRow: String?
    /// The viewer has chosen what comes next: a film of Play Next, or whatever waits with nothing open.
    @ObservationIgnored private var nextIsChosen = false
    /// An album plays, opens or stands paused beside a film, in a decoder that the session does not see.
    var musicIsOpen: Bool { musicTrack != nil || musicLoading || parkedMusicTrack != nil }
    private(set) var viewingProblem: String?
    struct ContinueRemoval: Equatable {
        let title: String
        fileprivate let key: String
        fileprivate let date: Int64
        fileprivate let account: Int
    }
    private(set) var continueRemoval: ContinueRemoval?
    @ObservationIgnored private var homeEdit = 0
    /// The player asks its core for the hidden folders. A test does that only when it is about them.
    @ObservationIgnored var asksForFolders = false
    @ObservationIgnored private var folderTurn = 0
    @ObservationIgnored private var askingFolders = false
    /// The set of hidden folders that is applied to what is shown. An open search follows it.
    private(set) var hiddenSet = 0
    private(set) var folderStatus: String?
    /// The one Recently Added was filled up for.
    @ObservationIgnored private var filledSet = 0
    private(set) var comparisonProblem: String?
    private(set) var comparisonProgress: Double?
    @ObservationIgnored private var comparisonRequest = 0
    @ObservationIgnored private var verifiedFile: (path: String, token: String)?
    @ObservationIgnored private var approvedPaths: Set<String> = []
    @ObservationIgnored private var episodeSource: (stream: String, item: JellyfinTitle)?
    @ObservationIgnored private var episodeRequest = 0
    /// The offered episode while its page is open: it can ask for a version before it plays.
    @ObservationIgnored private var followingEpisode: String?
    @ObservationIgnored var episodePromptChanged: (Bool) -> Void = { _ in }
    private(set) var nextEpisode: JellyfinTitle? {
        didSet { episodePromptChanged(nextEpisode != nil) }
    }

    convenience init() {
        self.init(connection: JellyfinConnection(), defaults: .standard)
        asksForFolders = true
        asksForNews = true
    }

    /// The whole wiring to the core and to what this Mac remembers.
    convenience init(connection: some JellyfinClient, defaults: UserDefaults) {
        self.init(send: connection.send, cinema: CinemaModel(defaults: defaults))
        cancelPendingObservations = connection.cancelPendingObservations
        authorizeQueue = connection.authorizeQueue
        shareClient = connection.share
        newsNumber = connection.news
        connectNews = connection.networkChanged
        sortStore = JellyfinSortStore(defaults: defaults)
        allowScenes = connection.allowScenes
        useSceneStore(JellyfinSceneStore(defaults: defaults))
    }
    convenience init(send: @escaping Send) { self.init(send: send, cinema: CinemaModel()) }
    private init(send: @escaping Send, cinema: CinemaModel) {
        transport = send
        self.cinema = cinema
        cinema.load = { [weak self] id, done in self?.loadWide(id, done: done) }
    }

    /// What the core answers without a policy: the sign-in itself, and the place of a film that plays.
    private static let needsNoPolicy: Set<String> = ["connect", "login", "poll", "restore", "disconnect", "logout",
                                                     "visibility", "observe", "cancelcompare"]

    private func send(_ request: [String: Any], reply: @escaping (JellyfinReply) -> Void) {
        guard policyOwed, !Self.needsNoPolicy.contains(request["action"] as? String ?? "") else {
            transport(request, reply)
            return
        }
        guard !privateSession else { reply(JellyfinReply(error: policyProblem)); return }
        afterPolicy.append((request, reply))
        payPolicy()
    }

    /// Prefill an explicitly configured server without initiating a connection.
    func useConfiguredServerIfEmpty() {
        guard server.isEmpty, user == nil, let route = lanRoute(),
              let base = route["server"], let url = URLComponents(string: base),
              url.scheme == "https", url.host?.isEmpty == false, url.user == nil,
              url.password == nil, url.query == nil, url.fragment == nil else { return }
        configuredServer = base
        server = base
    }

    func configureSignInStore(_ store: JellyfinSessionStore) {
        guard sessionStore == nil else { return }
        sessionStore = store
        restoreSignIn()
    }

    func retryRestore() {
        guard canRetryRestore else { return }
        endTry()
        restoreSignIn()
    }

    private func restoreSignIn() {
        guard let sessionStore, !privateSession, !previewing, user == nil, !busy, pairing == nil else { return }
        sessionGeneration += 1
        busy = true
        restoring = true
        canRetryRestore = false
        sessionNotice = nil
        problem = nil
        sessionStore.read { [weak self, generation = sessionGeneration] result in
            guard let self, generation == sessionGeneration, !privateSession, restoring else { return }
            switch result {
            case .failure(JellyfinStoreError.denied):
                restoreFailed("Keychain denied access to your saved sign-in. Sign in again.", retry: false)
            case .failure(JellyfinStoreError.locked):
                restoreFailed("Can’t access your saved Jellyfin sign-in. Unlock Keychain, then retry.")
            case .failure:
                restoreFailed("Couldn’t read your Jellyfin sign-in. Retry or sign in again.")
            case .success(nil):
                busy = false
                restoring = false
                signInSettled?()
            case .success(let saved?):
                guard saved.valid else { expireSignIn(); return }
                server = saved.server
                send(restoreRequest(saved)) { [weak self] reply in
                    guard let self, generation == sessionGeneration, !privateSession, restoring else { return }
                    if reply.expired == true { expireSignIn(); return }
                    guard reply.error == nil, let name = reply.user else {
                        // The core supplies fixed, sanitized messages, including
                        // when this address now belongs to a different server.
                        let reason = reply.error ?? "Couldn’t reconnect to Jellyfin."
                        restoreFailed(reason + " Your sign-in is still saved.", retry: reply.serverChanged != true,
                                      saved: saved)
                        return
                    }
                    unreached = saved // until the first policy has been applied as well
                    verifiedLAN = reply.verifiedLAN == true
                    applyVisibility(false, user: name, hint: reply.hint)
                }
            }
        }
    }

    private func restoreRequest(_ saved: JellyfinSavedSession) -> [String: Any] {
        var request: [String: Any] = ["action": "restore", "server": saved.server, "credential": saved.credential,
                                      "gives_way": true]
        if let route = lanRoute() { request["route"] = route }
        if let hint = hintCache()?.load() { request["hint"] = hint }
        return request
    }

    /// Between two tries: every 2 s for a minute, then every 5 s, and after ten minutes every 30 s. The
    /// server can come back without a word from the network.
    static func comebackPause(_ tries: Int) -> TimeInterval {
        tries < 30 ? 2 : tries < 140 ? 5 : 30
    }

    /// The network has changed, or this Mac was asleep: what could not be reached may be there again.
    func networkChanged() {
        comebackTries = 0
        if asksForNews { connectNews() }
        // An address comes a moment before the way to it, and often several come at once.
        waitForServer(0.5)
    }

    /// Whether a title that waits for the account can still get its address without a new sign-in.
    var mayAnswer: Bool { user != nil || restoring || unreached != nil }
    /// The server has refused the saved sign-in, it is waited for again, or the viewer has signed in. The queue does not change with that.
    @ObservationIgnored var mayAnswerChanged: (() -> Void)?

    /// The viewer pressed Play on a title that waits for the server: it is asked now, not at the next try.
    func askNow() {
        guard unreached != nil else { return }
        comebackTries = 0
        waitForServer(0)
    }

    /// Follows the network for as long as the library is there.
    func followNetwork() {
        guard networkWatch == nil else { return }
        networkWatch = RemoteNetworkWatch { [weak self] in self?.networkChanged() }
        wakeWatch = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didWakeNotification, object: nil, queue: .main) { [weak self] _ in
            self?.networkChanged()
        }
    }

    /// The viewer does something, and a silent server would hold it up for some seconds. The core ends a
    /// restore that hangs. One that has just come through is only left: the saved sign-in stays good.
    private func endTry() {
        if comebackRuns { send(["action": "disconnect"]) { _ in } }
    }

    /// The viewer did not get in anywhere else, so the saved sign-in is waited for as before.
    private func goBackToWaiting(_ saved: JellyfinSavedSession?) {
        guard let saved, user == nil, !privateSession, !restoring else { return }
        unreached = saved
        canRetryRestore = true
        sessionNotice = unreachedNotice
        mayAnswerChanged?()
        waitForServer(Self.comebackPause(comebackTries))
    }

    /// The first policy of a new sign-in failed. A saved one that is waited for is not part of that.
    private func leaveNewSignIn() {
        guard let saved = unreached else { signOut(byViewer: false); return }
        reset()
        send(["action": "logout"]) { _ in }
        goBackToWaiting(saved)
    }

    private func waitForServer(_ delay: TimeInterval) {
        comeback += 1
        later(delay) { [weak self, turn = comeback] in
            guard let self, turn == comeback else { return }
            if unreached != nil { tryAgain() } else { homeMayBeOld() }
        }
    }

    /// Take the saved sign-in up again without a press of Retry. Nothing on the screen moves until the
    /// server has answered, so whoever is signing in somewhere else is not disturbed.
    private func tryAgain() {
        guard let saved = unreached, !privateSession, !previewing, user == nil else { return }
        // The viewer is at it. If that fails, it goes on after this pause.
        guard !busy, pairing == nil, !comebackRuns else { waitForServer(Self.comebackPause(comebackTries)); return }
        comebackTries += 1
        comebackRuns = true
        send(restoreRequest(saved)) { [weak self, generation = sessionGeneration] reply in
            guard let self else { return }
            comebackRuns = false
            // Signed out, signed in elsewhere, or private by now. What was asked for since is behind
            // this in the queue, and the core has taken that instead.
            guard generation == sessionGeneration, unreached != nil, !privateSession, !busy, user == nil else { return }
            if reply.expired == true { restoring = true; expireSignIn(); return }
            if reply.serverChanged == true {
                restoreFailed((reply.error ?? "Couldn’t reconnect to Jellyfin.") + " Your sign-in is still saved.", retry: false)
                return
            }
            guard reply.error == nil, let name = reply.user else {
                waitForServer(Self.comebackPause(comebackTries))
                return
            }
            busy = true
            restoring = true
            canRetryRestore = false
            sessionNotice = nil
            problem = nil
            server = saved.server
            verifiedLAN = reply.verifiedLAN == true
            applyVisibility(false, user: name, hint: reply.hint)
        }
    }

    /// The same account, after a time in which the server could not tell what is new. Home is replaced in
    /// place. A list that could not be read is read again.
    func homeMayBeOld() {
        guard user != nil, !privateSession, !previewing, !applyingVisibility else { return }
        if policyOwed { payPolicy(); return }
        if onMovieShelf, !indexed, !fetchingMovies, problem != nil { loadMovies() }
        send(["action": "recent", "browse": true, "films": true]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            if let home = reply.home {
                if shelf == .home, searchTerm.isEmpty { problem = nil }
                applyHome(home)
                loadFresh()
            }
        }
    }

    /// `saved`: only the server could not be reached. The other failures wait for the viewer.
    private func restoreFailed(_ message: String, retry: Bool = true, saved: JellyfinSavedSession? = nil) {
        // Closing the local client is different from revoking the device on
        // the server. Keep the saved sign-in through temporary failures.
        let disconnect = applyingVisibility || user != nil
        reset(returns: true)
        if disconnect { send(["action": "disconnect"]) { _ in } }
        canRetryRestore = retry
        needsFreshLogin = !retry
        sessionNotice = message
        unreached = retry ? saved : nil
        unreachedNotice = message
        mayAnswerChanged?()
        if unreached != nil { waitForServer(Self.comebackPause(comebackTries)) }
    }

    private func expireSignIn() {
        let discard = (restoring || usingSavedLogin) && !privateSession
        reset()
        if discard {
            forgetSignIn()
            sessionNotice = "Your saved Jellyfin sign-in has expired. Sign in again."
            signInSettled?()
        }
    }

    private func forgetSignIn() {
        guard !privateSession, let sessionStore else { return }
        pendingSignInWrites += 1
        sessionStore.forget { [weak self, generation = sessionGeneration] success in
            guard let self else { return }
            defer { signInWriteCompleted() }
            if success { keychainHas(nil) }
            guard generation == sessionGeneration, !privateSession, !success else { return }
            sessionNotice = "Couldn’t remove the old Jellyfin sign-in from Keychain."
        }
    }

    private func finishSignIn(remember: Bool) {
        guard let sessionStore, !privateSession else { return }
        // A different successful sign-in supersedes the previous profile,
        // including when saving this one is declined or Keychain is locked.
        forgetSignIn()
        guard remember else { return }
        usingSavedLogin = true
        pendingSignInWrites += 1
        let generation = sessionGeneration
        let complete: (Bool) -> Void = { [weak self] success in
            guard let self else { return }
            defer { signInWriteCompleted() }
            guard generation == sessionGeneration, !privateSession else { return }
            usingSavedLogin = success
            if success { keychainHas(knownProfile) }
            if !success { sessionNotice = "Signed in for this session only. Couldn’t save the Jellyfin sign-in in Keychain." }
        }
        send(["action": "credential"]) { [weak self] reply in
            guard let self, generation == sessionGeneration, !privateSession, user != nil else { complete(false); return }
            if reply.expired == true { expireSignIn(); complete(false); return }
            guard reply.error == nil, let server = reply.server, let credential = reply.credential else {
                complete(false)
                return
            }
            let session = JellyfinSavedSession(server: server, credential: credential)
            guard session.valid else { complete(false); return }
            self.server = server
            sessionStore.save(session, completion: complete)
        }
    }

    private func signInWriteCompleted() {
        pendingSignInWrites -= 1
        finishQuitIfReady()
    }

    func connect(password: String? = nil, allowLANHTTP: Bool = false) {
        guard !restoring else { return }
        let waiting = unreached
        endTry()
        pairing = nil
        var request: [String: Any] = ["server": server.trimmingCharacters(in: .whitespacesAndNewlines),
                                      "action": "connect"]
        if let password {
            request["action"] = "login"
            request["username"] = username
            request["password"] = password
        } else if allowLANHTTP {
            request["allow_lan_http"] = true
        }
        if user != nil || applyingVisibility { reset() }
        sessionGeneration += 1
        // Until the viewer is in somewhere else.
        unreached = waiting
        sessionNotice = nil
        canRetryRestore = false
        needsFreshLogin = false
        if let route = lanRoute() { request["route"] = route }
        let cache = privateSession ? nil : hintCache()
        if let hint = cache?.load() { request["hint"] = hint }
        authenticate(request, mayCache: cache != nil, remember: keepSignedIn && !privateSession && !allowLANHTTP)
    }

    func openQuickConnect(_ displayed: JellyfinPairing) {
        guard pairing == displayed, let url = displayed.browserURL else { return }
        browserFailed = !openQuickConnectURL(url)
    }

    private func authenticate(_ request: [String: Any], mayCache: Bool, remember: Bool) {
        start(request) { library, reply in
            if let name = reply.user {
                library.pairing = nil
                library.verifiedLAN = reply.verifiedLAN == true
                library.applyVisibility(false, user: name, hint: mayCache ? reply.hint : nil, remember: remember)
            } else if let code = reply.code {
                library.pairing = JellyfinPairing(code: code, browserURL: reply.quickConnectURL)
                let current = library.revision
                DispatchQueue.main.asyncAfter(deadline: .now() + library.quickConnectPollInterval) { [weak library] in
                    guard let library, current == library.revision else { return }
                    library.authenticate(["action": "poll"], mayCache: mayCache, remember: remember)
                }
            } else {
                library.pairing = nil
                library.problem = "Could not sign in."
                library.goBackToWaiting(library.unreached)
            }
        }
    }

    func setShowAdult(_ enabled: Bool) {
        guard let user, canChangeVisibility, enabled != showAdult else { return }
        if previewing {
            showAdult = enabled
            visibilityChanged?()
            return
        }
        applyVisibility(enabled, user: user)
    }

    private func policyRequest(_ enabled: Bool, libraries: [String]) -> [String: Any] {
        var request: [String: Any] = ["action": "visibility", "show_adult": enabled, "private_libraries": libraries, "libraries": true]
        if asksForFolders { request["check_folders"] = true }
        if asksForNews { request["live"] = true }
        if privateSession {
            request["private_session"] = true
        } else if let directory = viewingDirectory {
            var config: [String: Any] = ["directory": directory.path, "retention_days": retentionDays]
            if let viewingDataDirectory { config["data_directory"] = viewingDataDirectory.path }
            if let posterCacheDirectory { config["cache_directory"] = posterCacheDirectory.path }
            request["viewing"] = config
        }
        return request
    }

    private func policyApplied(_ reply: JellyfinReply, showsAdult: Bool, roots: Set<String>) {
        preferenceProfile = privateSession ? nil : reply.preferenceProfile
        if let preferenceProfile {
            knownProfile = preferenceProfile
            // Before this account keeps anything new.
            if sortStore?.leftProfiles.contains(preferenceProfile) == true { removeLeftAccounts() }
            if restoring { keychainHas(preferenceProfile) }
        }
        viewingAvailable = !privateSession && reply.viewing == true
        playlistProfile = viewingAvailable ? reply.playlistProfile : nil
        viewingWritable = viewingAvailable && reply.writable == true
        revokePending = viewingAvailable && reply.revokePending == true
        syncEnabled = viewingWritable && !revokePending && reply.sync == true
        libraries = reply.libraries ?? []
        navigator.setLibraries(libraries)
        appliedPrivateLibraries = roots
        showAdult = showsAdult
        adultApplied = showsAdult
        policyOwed = false
        policyProblem = nil
        applyingVisibility = false
        busy = false
        if let playlistProfile {
            _ = albumRequest(["op": "signed_in", "profile": playlistProfile])
        }
        addLateRows()
        restoreAlbum()
        guard let film = followed, !privateSession, viewingWritable else { return }
        followed = nil
        guard armed == nil, film.sample.stream != clearedStream else { return }
        armed = film.sample.stream
        guard film.moved else { return }
        lastSample = film.sample
        lastSent = ProcessInfo.processInfo.systemUptime
        sendRounds(film.rounds, of: film.sample)
        sendSample(film.sample, stopped: false, finished: false)
    }

    /// A library that was hidden since may hold what plays. Its rows go with it.
    private func endHidden(_ roots: Set<String>) {
        guard !showAdult, !roots.isSubset(of: appliedPrivateLibraries) else { return }
        followed = nil
        stopDirectPlay()
        viewingChanged?()
    }

    /// The account stays signed in. The old lists may hold what the new policy hides, so they are gone already.
    private func policyIsOwed(_ error: String?) {
        policyOwed = true
        policyProblem = (error ?? "Couldn’t verify access to your library.") + " You are still signed in to Jellyfin."
        applyingVisibility = false
        busy = false
        addLateRows()
        policyTries += 1
        later(Self.policyRetry) { [weak self, epoch = account, tries = policyTries] in
            guard let self, epoch == account, tries == policyTries else { return }
            payPolicy()
        }
        visibilityChanged?()
    }

    private func policyExpired(_ reply: JellyfinReply) {
        if restoring || usingSavedLogin { expireSignIn(); return }
        leaveNewSignIn()
        problem = reply.error ?? "Could not apply the Jellyfin content filter. Sign in again."
    }

    /// Send the owed policy, once for everything that waits for it.
    private func payPolicy() {
        guard policyOwed, !payingPolicy, !privateSession, user != nil else { return }
        refreshesAgain = false
        let roots: Set<String>
        do {
            roots = Set(try privateLibraries())
        } catch {
            policyIsOwed("Couldn’t read the Jellyfin private library list.")
            answerWaiting(JellyfinReply(error: policyProblem))
            return
        }
        payingPolicy = true
        policyTurn += 1
        endHidden(roots)
        // The session hears of the policy before the core does.
        viewingChanged?()
        transport(policyRequest(showAdult, libraries: Array(roots))) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            payingPolicy = false
            if reply.expired == true { policyExpired(reply); return }
            // Try Again is answered by this one when it is good and about the same private libraries.
            // Sent once more, the core would drop the Play Next that it has just given back.
            if refreshesAgain, reply.error != nil || (try? privateLibraries()).map(Set.init) != roots {
                payPolicy()
                return
            }
            if let error = reply.error {
                policyIsOwed(error)
                answerWaiting(JellyfinReply(error: policyProblem))
                return
            }
            policyApplied(reply, showsAdult: showAdult, roots: roots)
            visibilityChanged?()
            if playlistProfile != nil {
                viewingChanged?()
                signInSettled?()
            }
            let waiting = afterPolicy
            afterPolicy = []
            for (request, reply) in waiting { send(request, reply: reply) }
            // The page asks for itself, or shows what it did before.
            followFolders()
            if !waiting.contains(where: { $0.request["browse"] as? Bool == true }) { refreshSearch() }
            refreshViewingHistory()
        }
    }

    private func answerWaiting(_ answer: JellyfinReply) {
        let waiting = afterPolicy
        afterPolicy = []
        for (_, reply) in waiting { reply(answer) }
    }

    private func applyVisibility(_ enabled: Bool, user name: String, hint: String? = nil, refreshing: Bool = false,
                                 remember: Bool? = nil) {
        let stop = adultApplied && !enabled
        let savedQuery = refreshing ? query : ""
        let savedGenre = refreshing ? genre : ""
        let savedYear = refreshing ? year : nil
        let savedPin = refreshing ? keep : nil
        let libraries: [String]
        do {
            libraries = try privateLibraries()
        } catch {
            if restoring || usingSavedLogin {
                send(["action": "disconnect"]) { _ in }
                reset(returns: true)
                canRetryRestore = true
                sessionNotice = "Couldn’t read the Jellyfin private library list. Check its configuration, then retry."
                return
            }
            leaveNewSignIn()
            problem = "Could not read the Jellyfin private library list. Check its configuration and sign in again."
            return
        }
        let roots = Set(libraries)
        // Reapplying visibility revokes the entire client, including the
        // queue and all active readers. Never do that for a routine refresh
        // during playback. A newly hidden root must still take effect now.
        if refreshing, !policyOwed, enabled || roots.isSubset(of: appliedPrivateLibraries),
           armed != nil || lastSample != nil || pendingStops > 0 || pendingRows > 0 || hasPlaylistStreams() ||
           musicTrack != nil || parkedMusicTrack != nil || musicLoading || busy || changingConsent || comparisonProgress != nil {
            refreshViewingHistory()
            problem = "Library refresh is available after playback and queued actions finish."
            return
        }
        // An existing stream might belong to a newly hidden folder.
        let hides = (refreshing || policyOwed) && !enabled && !roots.isSubset(of: appliedPrivateLibraries)
        // A film that plays from its verified copy goes on. The core asks the new policy about it.
        let copy = privateSession ? nil : verifiedFile
        let closed = stop || hides ? lastPlace(besides: copy?.token) : nil
        var goesOn = followed
        if goesOn == nil, let stream = lastSample?.stream ?? armed {
            goesOn = (lastSample ?? ViewingSample(stream: stream, position: 0, duration: 0, playing: false), false, 0)
        }
        clearCatalogue()
        let ends = privateSession || ((stop || hides) && goesOn?.sample.stream != copy?.token)
        followed = ends ? nil : goesOn
        verifiedFile = copy
        // Ahead of the policy, so the one the film was watched under still keeps its place.
        if let closed { sendSample(closed, stopped: true, finished: false) }
        applyingVisibility = true
        busy = true
        policyTurn += 1
        viewingChanged?()
        if stop {
            showAdult = false
            adultApplied = false
            stopDirectPlay()
        }
        visibilityChanged?()
        if hides { stopDirectPlay() }
        let guest = privateSession
        send(policyRequest(enabled, libraries: libraries)) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { policyExpired(reply); return }
            guard reply.error == nil else {
                if user != nil {
                    showAdult = enabled
                    query = savedQuery
                    genre = savedGenre
                    year = savedYear
                    keep = savedPin
                    policyIsOwed(reply.error)
                    return
                }
                // The first policy of a sign-in: there is nowhere to go but back.
                if restoring {
                    let reason = reply.error ?? "Couldn’t verify access to your library."
                    restoreFailed(reason + " Your sign-in is still saved.", saved: unreached)
                    return
                }
                leaveNewSignIn()
                problem = reply.error ?? "Could not apply the Jellyfin content filter. Sign in again."
                return
            }
            // A privacy transition may race the very first visibility response,
            // before the account name has reached the UI.
            if guest != privateSession {
                applyVisibility(false, user: name)
                return
            }
            if let hint, !guest { hintCache()?.save(hint) }
            user = name
            policyApplied(reply, showsAdult: enabled, roots: roots)
            query = savedQuery
            genre = savedGenre
            year = savedYear
            keep = savedPin
            unreached = nil
            comebackTries = 0
            if restoring {
                restoring = false
                usingSavedLogin = true
            } else if let remember, !guest {
                finishSignIn(remember: remember)
            }
            mayAnswerChanged?()
            visibilityChanged?()
            if playlistProfile != nil {
                viewingChanged?()
                signInSettled?()
            }
            followFolders()
            refreshSearch()
            refreshViewingHistory()
        }
    }

    // The Rust client validates the root, each parent and every page offset.
    // A path belongs to a root object from the current visibility snapshot.
    // Different libraries can have identical names or share folder IDs.
    let navigator = JellyfinNavigator()
    @ObservationIgnored var directoryControls: (([String: HistoryControl]) -> Void)?
    private(set) var libraries: [JellyfinNode] = []
    private(set) var folders: [JellyfinDirectory] = []
    @ObservationIgnored private var savedPaths: [ObjectIdentifier: [JellyfinDirectory]] = [:]
    var directory: JellyfinDirectory? { folders.last }
    var musicGrid: JellyfinDirectory? {
        guard let grid = folders.first, grid.node.collection?.lowercased() == "music" else { return nil }
        return grid
    }
    let musicSession = JellyfinMusicSession()
    @ObservationIgnored private var albumPages: [ObjectIdentifier: JellyfinDirectory] = [:]
    /// Persists library orders. Without a store a choice lasts for the session.
    @ObservationIgnored var sortStore: JellyfinSortStore?
    @ObservationIgnored private var preferenceProfile: String?
    @ObservationIgnored private var sessionSorts: [String: JellyfinSort] = [:]

    private func isMusic(_ node: JellyfinNode) -> Bool { node.collection?.lowercased() == "music" }

    /// This account's order for a library: the choice made in this session,
    /// then the saved one, then the library's default.
    func preferredSort(for root: JellyfinNode) -> JellyfinSort {
        let options = isMusic(root) ? JellyfinSort.music : JellyfinSort.directory
        if let chosen = sessionSorts[root.id] { return chosen }
        if !privateSession, let preferenceProfile,
           let saved = sortStore?.sort(profile: preferenceProfile, library: root.id), options.contains(saved) {
            return saved
        }
        return options[0]
    }

    /// The orders offered for a list on screen. Seasons, playlists and album
    /// tracks keep their own order and offer none.
    func sortOptions(for page: JellyfinDirectory) -> [JellyfinSort] {
        guard page.sort != nil, page.sortable == true, let root = folders.first,
              page === musicGrid || (page === directory && !isMusic(root.node)) else { return [] }
        return isMusic(root.node) ? JellyfinSort.music : JellyfinSort.directory
    }

    func selectSort(_ sort: JellyfinSort, for page: JellyfinDirectory) {
        guard user != nil, !applyingVisibility, let root = folders.first, page.sort != sort,
              sortOptions(for: page).contains(sort) else { return }
        sessionSorts[root.node.id] = sort
        if !privateSession, let preferenceProfile {
            sortStore?.save(sort, profile: preferenceProfile, library: root.node.id)
        }
        page.restart(sort)
        fetchChildren(page, in: root)
    }
    /// The folder path of each playlist or folder whose songs were started,
    /// keyed by its node. Its last page is the complete list the core granted.
    @ObservationIgnored private var trackLists: [ObjectIdentifier: [JellyfinDirectory]] = [:]

    /// A Home card holds this profile's exact route, never a reusable server ID.
    final class HomeItem: Identifiable {
        let root: JellyfinNode
        let node: JellyfinNode

        init(root: JellyfinNode, node: JellyfinNode) {
            self.root = root
            self.node = node
        }
    }

    var homeAvailable: Bool {
        user != nil && !privateSession && !applyingVisibility && !previewing && !libraries.isEmpty
    }

    private var seenPhotos: [HomeItem] = []

    /// Only offer a preview already drawn in a visited folder. Once its image
    /// is evicted or its path is no longer restorable, drop it from Home.
    var homePhotos: [HomeItem] {
        guard homeAvailable else { return [] }
        return seenPhotos.filter { item in
            guard posters[item.node.id] != nil else { return false }
            let path = folders.first?.node === item.root ? folders : savedPaths[ObjectIdentifier(item.root)]
            return path?.last?.entries.contains(where: { $0 === item.node }) == true
        }
    }

    func selectHomeItem(_ item: HomeItem) -> Bool {
        guard homeAvailable, libraries.contains(where: { $0 === item.root }) else { return false }
        let album = item.node.kind == "MusicAlbum"
        let cards = album ? musicSession.recentAlbums : homePhotos
        guard cards.contains(where: { $0 === item }) else { return false }
        navigator.query = ""
        openLibrary(item.root)
        guard folders.first?.node === item.root else { return false }
        if album {
            guard let grid = musicGrid, grid.holds(item.node) else { return false }
            if !item.node.matchesMusicSearch(grid.filter) { grid.filter = "" }
            openAlbum(item.node)
            return directory?.node === item.node
        }
        guard let directory, directory.entries.contains(where: { $0 === item.node }) else { return false }
        directory.photo = item.node
        return true
    }

    // Home refreshes replace the recent rows in place. A mounted card can
    // still hold the previous snapshot, so identity is the movie ID.
    private func currentHomeMovie(_ movie: JellyfinTitle, for epoch: Int) -> JellyfinTitle? {
        guard account == epoch, homeAvailable, movie.kind == "Movie" else { return nil }
        return recent.first { $0.id == movie.id && $0.kind == "Movie" }
    }

    // The first six prefetched titles can all belong to Continue Watching.
    // Resolve each mounted Movies card against the current profile instead.
    func requestHomePoster(_ movie: JellyfinTitle, for epoch: Int) {
        guard let current = currentHomeMovie(movie, for: epoch) else { return }
        posterAppeared(current)
    }

    func selectHomeMovie(_ movie: JellyfinTitle, for epoch: Int) -> Bool {
        guard currentHomeMovie(movie, for: epoch) != nil else { return false }
        if directory != nil || shelf != .home || !searchTerm.isEmpty || !query.isEmpty {
            show(.home)
        }
        guard account == epoch, homeAvailable,
              let current = recent.first(where: { $0.id == movie.id && $0.kind == "Movie" }) else { return false }
        selection = current
        return selection == current
    }

    func albumPage(_ album: JellyfinNode) -> JellyfinDirectory? {
        guard let grid = musicGrid, grid.holds(album),
              album.kind == "MusicAlbum", album.folder else { return nil }
        let key = ObjectIdentifier(album)
        if let existing = albumPages[key] { return existing }
        let page = JellyfinDirectory(album)
        albumPages[key] = page
        return page
    }

    func openAlbum(_ album: JellyfinNode) {
        if album === musicAlbum || album === parkedMusicAlbum,
           let path = trackLists[ObjectIdentifier(album)], path.first === musicSession.root {
            restoreList(path)
            return
        }
        if album === musicAlbum, let root = musicSession.root, root !== musicGrid {
            openLibrary(root.node)
            guard musicGrid === root else { return }
        }
        guard let grid = musicGrid, let page = albumPage(album) else { return }
        clearRefusal()
        folders = [grid, page]
        albumAppeared(album)
        loadMore(page)
    }

    func albumAppeared(_ album: JellyfinNode) {
        guard !applyingVisibility, !previewing, user != nil,
              album === musicAlbum || musicGrid?.holds(album) == true ||
                (homeAvailable && musicSession.recentAlbums.contains(where: { $0.node === album })) else { return }
        queueImage(album.id, artwork: album.artwork == true, tag: album.artworkTag)
        drainImages()
    }

    /// Start the songs of the open playlist or folder outside a Music library.
    /// The rest of the list loads first, so Next and Up Next see every song.
    func playTracks(in page: JellyfinDirectory, from song: JellyfinNode?) {
        guard user != nil, !applyingVisibility, !isOpen, directory === page,
              let root = folders.first, musicGrid == nil,
              song?.playableTrack ?? page.entries.contains(where: \.playableTrack) else { return }
        clearRefusal()
        trackLists[ObjectIdentifier(page.node)] = folders
        musicSession.start(page, from: song, in: root, library: self)
    }

    private func grantedSong(root: JellyfinDirectory, album: JellyfinNode, track: JellyfinNode) -> Bool {
        if root.holds(album), let page = albumPages[ObjectIdentifier(album)] {
            return page.nextOffset == nil && page.entries.contains(where: { $0 === track })
        }
        guard let path = trackLists[ObjectIdentifier(album)], path.first === root,
              let page = path.last, page.nextOffset == nil else { return false }
        return track.playableTrack && page.entries.contains(where: { $0 === track })
    }

    /// Reopen the playing list where it was started, not a fresh first page.
    private func restoreList(_ path: [JellyfinDirectory]) {
        guard user != nil, !applyingVisibility, let root = path.first,
              libraries.contains(where: { $0 === root.node }) else { return }
        clearRefusal()
        selection = nil
        if shelf != .home || !searchTerm.isEmpty { show(.home) } else { query = "" }
        if let current = folders.first, current !== root { savePath() }
        savedPaths[ObjectIdentifier(root.node)] = nil
        folders = path
        newsOwed += path // nobody named them while they were closed
    }

    @ObservationIgnored private weak var musicClient: SessionClient?

    func connectMusicRecovery(_ client: SessionClient) {
        musicClient = client
        client.beforePrivateSession = { [weak self] in _ = self?.parkMusic() }
    }

    private func albumRequest(_ request: [String: Any]) -> Data? {
        guard let handle = musicClient?.handle,
              let data = try? JSONSerialization.data(withJSONObject: request),
              let reply = String(decoding: data, as: UTF8.self).withCString({ okp_session_album_handoff(handle, $0) })
        else { return nil }
        defer { okp_string_free(reply) }
        return Data(bytes: reply, count: strlen(reply))
    }

    func parkMusic() -> Bool {
        guard !privateSession, musicClient != nil, let profile = playlistProfile,
              let root = musicSession.root, let page = musicSession.playing else { return false }
        let path = trackLists[ObjectIdentifier(page.node)] ?? [root, page]
        guard let album = musicSession.freeze(profile: profile, path: path.map { $0.node.id }),
              let data = try? JSONEncoder().encode(album),
              let payload = try? JSONSerialization.jsonObject(with: data),
              let result = albumRequest(["op": "park", "album": payload]) else { return false }
        return (try? JSONDecoder().decode(Bool.self, from: result)) == true
    }

    func pendingAlbum() -> AlbumReturn? {
        guard !privateSession, let profile = playlistProfile,
              let data = albumRequest(["op": "read", "profile": profile]) else { return nil }
        return try? JSONDecoder().decode(AlbumReturn.self, from: data)
    }

    /// A film can open before sign-in, or while its parked album is still being authorized.
    func leaveFrontAlbum() {
        if !privateSession, let data = albumRequest(["op": "leave_front"]),
           (try? JSONDecoder().decode(Bool.self, from: data)) == true, musicTrack == nil, !musicSession.loading { return }
        if parkedMusicTrack == nil { musicSession.stop() }
    }

    func forgetAlbum() {
        _ = albumRequest(["op": "forget"])
    }

    /// Rebuild the path from this account's visible root. The old nodes, titles and
    /// stream grants never cross a privacy switch or a launch.
    private func restoreAlbum() {
        guard let album = pendingAlbum(), let root = libraries.first(where: { $0.id == album.path.first }),
              musicSession.playing == nil, !musicSession.loading else { return }
        readAlbum(album, path: [JellyfinDirectory(root)], turn: musicSession.recoveryTurn)
    }

    private struct RestoredQueue: Decodable {
        let slots: [Int]
        let index: Int?
    }

    /// Says over whatever page is open that the saved queue has come back shorter, or not at all.
    @ObservationIgnored var queueChanged: (String) -> Void = { _ in }

    private func readAlbum(_ album: AlbumReturn, path: [JellyfinDirectory], turn: Int) {
        guard let root = path.first, let page = path.last, let offset = page.nextOffset else { return }
        var request: [String: Any] = ["action": "children", "root": root.node.id,
                                      "parent": page.node.id, "offset": offset]
        if isMusic(root.node) { request["music"] = true }
        send(request) { [weak self, epoch = account] reply in
            guard let self, account == epoch, !privateSession, playlistProfile == album.profile,
                  musicSession.recoveryTurn == turn, !musicSession.loading, musicSession.playing == nil else { return }
            if reply.expired == true { expireSignIn(); return }
            guard reply.error == nil, let entries = reply.entries,
                  reply.nextOffset.map({ $0 > offset }) ?? true else { return }
            page.append(entries)
            page.since = reply.news
            page.nextOffset = reply.nextOffset
            if path.count < album.path.count,
               let child = entries.first(where: { $0.folder && $0.id == album.path[path.count] }) {
                readAlbum(album, path: path + [JellyfinDirectory(child)], turn: turn)
            } else if page.nextOffset != nil {
                readAlbum(album, path: path, turn: turn)
            } else if path.count == album.path.count {
                let tracks = Dictionary(uniqueKeysWithValues: page.entries.filter(\.playableTrack).map { ($0.id, $0) })
                let saved = album.songs.map { tracks[$0] }
                guard pendingAlbum() == album,
                      let data = albumRequest(["op": "resolve", "profile": album.profile,
                                               "available": saved.map { $0 != nil }]),
                      let restored = try? JSONDecoder().decode(RestoredQueue.self, from: data) else { return }
                guard let index = restored.index else {
                    forgetAlbum()
                    let message = "The saved song is no longer available in this album."
                    albumRecoveryProblem = message
                    queueChanged(message)
                    return
                }
                let queue = JellyfinDirectory(page.node)
                queue.entries = restored.slots.compactMap { saved[$0] }
                queue.nextOffset = nil
                let gone = saved.filter { $0 == nil }.count
                if gone > 0 {
                    queueChanged(gone == 1 ? "1 song of “\(page.node.title)” is no longer on the server. The others are back."
                                 : "\(gone) songs of “\(page.node.title)” are no longer on the server. The others are back.")
                }
                trackLists[ObjectIdentifier(page.node)] = path
                musicSession.restore(album, index: index, root: root, page: queue, library: self, turn: turn)
            }
        }
    }

    func requestSong(root: JellyfinDirectory, album: JellyfinNode, track: JellyfinNode,
                     completion: @escaping (JellyfinReply) -> Void) {
        guard user != nil, !applyingVisibility, libraries.contains(where: { $0 === root.node }),
              grantedSong(root: root, album: album, track: track) else {
            completion(JellyfinReply(error: "This song is no longer available."))
            return
        }
        send(["action": "playmusic", "root": root.node.id, "parent": album.id, "id": track.id]) {
            [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            completion(reply)
        }
    }

    private func savePath() {
        guard let root = folders.first else { return }
        savedPaths[ObjectIdentifier(root.node)] = folders
        folders = []
    }

    func openLibrary(_ node: JellyfinNode) {
        // A menu can remain open while a different profile or visibility policy loads.
        guard user != nil, !applyingVisibility, node.folder,
              libraries.contains(where: { $0 === node }) else { return }
        clearRefusal()
        selection = nil
        if shelf != .home || !searchTerm.isEmpty {
            show(.home)
        } else {
            query = ""
            guard folders.first?.node !== node else { return }
            savePath()
        }
        openFolder(node)
    }

    func openFolder(_ node: JellyfinNode) {
        if glancing { selection = nil }
        guard user != nil, !applyingVisibility, selection == nil, shelf == .home, searchTerm.isEmpty,
              node.folder, (directory?.entries ?? libraries).contains(where: { $0 === node }),
              !folders.contains(where: { $0.node.id == node.id }) else { return }
        clearRefusal()
        if folders.isEmpty, let path = savedPaths.removeValue(forKey: ObjectIdentifier(node)) {
            folders = path
            return
        }
        // Reloading the playing list's first page would retire the core's
        // grants for its later songs while they are still queued.
        let playing = musicSession.playing?.node === node ? trackLists[ObjectIdentifier(node)] : nil
        if let playing, playing.dropLast().elementsEqual(folders, by: { $0 === $1 }), let list = playing.last {
            folders.append(list)
            newsOwed.append(list) // nobody named it while it was closed
            return
        }
        let root = folders.first?.node ?? node
        let page = JellyfinDirectory(node, sort: preferredSort(for: root))
        folders.append(page)
        loadMore(page)
    }

    func backToParent() {
        guard !folders.isEmpty else { return }
        clearRefusal()
        selection = nil
        if let page = directory, page.photo != nil { page.photo = nil; return }
        if folders.count == 1 { savePath() }
        else { folders.removeLast() }
    }

    func loadMore(_ page: JellyfinDirectory, retry: Int? = nil) {
        guard let root = folders.first, user != nil, !applyingVisibility else { return }
        let grid = musicGrid
        let album = albumPages[ObjectIdentifier(page.node)] === page &&
            grid?.holds(page.node) == true
        guard directory === page || grid === page || album else { return }
        if let retry, page.missingPages[retry] == nil { return }
        if retry != nil, page.reloadFolder {
            guard !page.loading, !musicSession.uses(page.node) else { return }
            page.restart(page.sort)
            fetchChildren(page, in: root)
            return
        }
        fetchChildren(page, in: root, retry: retry)
    }

    /// The page that the last search was for. The core knows what that one found, and no other.
    @ObservationIgnored private weak var searchedPage: JellyfinDirectory?
    @ObservationIgnored private var findTurn = 0

    /// Whether the folders below this page can be searched. Music has a search of its own, and a
    /// folder that has not been listed yet is not known to the core.
    func findsBelow(_ page: JellyfinDirectory) -> Bool {
        guard let root = folders.first, user != nil, !applyingVisibility, directory === page else { return false }
        return !isMusic(root.node) && page.nextOffset != 0 && !page.entries.contains(where: \.playableTrack)
    }

    /// Look for the text of the filter in the folders below the page. Without `again` once for each
    /// text.
    func find(in page: JellyfinDirectory, again: Bool = false) {
        let term = page.term
        guard findsBelow(page), term.count > 1, again || page.currentFound == nil,
              let root = folders.first else { return }
        if searchedPage !== page { searchedPage?.found = nil }
        searchedPage = page
        findTurn += 1
        page.found = JellyfinFound(query: term)
        send(["action": "find", "root": root.node.id, "parent": page.node.id, "query": term]) {
            [weak self, weak page, epoch = account, turn = findTurn] reply in
            guard let self, account == epoch else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            // Another text or page was asked for since, or what may be listed has changed.
            guard turn == findTurn, let page, page.found?.query == term else { return }
            guard reply.error == nil, let items = reply.items else {
                page.found = JellyfinFound(query: term, searching: false,
                                           error: reply.error ?? "Could not search this folder.")
                return
            }
            page.found = JellyfinFound(query: term, rows: items.map(JellyfinNode.init(found:)), searching: false)
        }
    }

    /// Other folders are hidden than before.
    private func findAgain() {
        guard let page = searchedPage else { return }
        if findsBelow(page), page.currentFound != nil {
            find(in: page, again: true)
        } else {
            page.found = nil // it is looked for again when the page is back, or has been listed
        }
    }

    private func fetchChildren(_ page: JellyfinDirectory, in root: JellyfinDirectory, retry: Int? = nil) {
        guard !page.loading, let offset = retry ?? page.nextOffset else { return }
        if page.renewing { page.wantsMore = true; return }
        // A page that is asked for now would be cut elsewhere than the rows that are on their way.
        if offset > 0, newsPages.contains(where: { $0 === page }) {
            afterNews.append { [weak self, weak page, weak root, generation = page.generation] in
                guard let self, let page, let root, page.generation == generation else { return }
                goOn(with: page, in: root, retry: retry)
            }
            return
        }
        let album = albumPages[ObjectIdentifier(page.node)] === page
        page.loading = true
        page.error = nil
        var request: [String: Any] = ["action": "children", "root": root.node.id, "parent": page.node.id, "offset": offset]
        if retry != nil { request["retry"] = true }
        if isMusic(root.node) { request["music"] = true }
        // Album tracks always arrive in Disc -> Track order.
        if !album, let sort = page.sort { request["sort"] = sort.rawValue }
        let asked = JellyfinClosedFolder(root: root.node.id, id: page.node.id)
        send(request) { [weak self, weak root, weak page, epoch = account, generation = page.generation] reply in
            guard let self, account == epoch else { return }
            if reply.expired == true { reset(); problem = reply.error; return }
            if reply.accessDenied == true {
                withdraw(reply, asked: asked)
                return
            }
            // The core advances the cursor when it returns a page. Finish a
            // hidden path's own request once, but never revive a popped folder.
            guard let root, let page else { return }
            // A page requested before the order changed belongs to another list.
            guard page.generation == generation else { return }
            let path = folders.first === root ? folders : savedPaths[ObjectIdentifier(root.node)]
            guard path?.first === root,
                  path?.contains(where: { $0 === page }) == true || albumPages[ObjectIdentifier(page.node)] === page
                  || trackLists[ObjectIdentifier(page.node)]?.last === page
            else { return }
            page.loading = false
            guard reply.error == nil, let entries = reply.entries, reply.nextOffset.map({ $0 > offset }) ?? true else {
                page.error = reply.error ?? "Could not read this folder."
                finishAlbumPage(page)
                return
            }
            if reply.reloadFolder == true { page.reloadFolder = true }
            page.showPage(entries, offset: offset, retry: retry != nil, missing: reply.missing)
            if retry != nil { return }
            // The rows before this page are still to be read again.
            if offset == 0 || page.since != .max { page.since = reply.news }
            page.nextOffset = reply.nextOffset
            if let sortable = reply.sortable { page.sortable = sortable }
            // Starting a playlist reads its remaining pages without scrolling.
            let chained = album || musicSession.awaits(page)
            if chained, page.nextOffset != nil {
                fetchChildren(page, in: root)
            } else if chained {
                finishAlbumPage(page)
            }
        }
    }

    /// A page that had to wait, or the end of the list for a start that waits for it.
    private func goOn(with page: JellyfinDirectory, in root: JellyfinDirectory, retry: Int? = nil) {
        if retry == nil, page.nextOffset == nil, !page.renewing {
            if musicSession.awaits(page) { finishAlbumPage(page) }
        } else {
            fetchChildren(page, in: root, retry: retry)
        }
    }

    /// The server refused a folder. The core has closed it and what only it led to, and names all of
    /// that. The rest stays as it is, also what plays. The library stays on the list and is asked for
    /// again when it is opened.
    private func withdraw(_ reply: JellyfinReply, asked: JellyfinClosedFolder? = nil) {
        let named = Set(reply.closed ?? []).union(asked.map { [$0] } ?? [])
        let closed = { (root: JellyfinNode, node: JellyfinNode) in
            named.contains(JellyfinClosedFolder(root: root.id, id: node.id))
        }
        /// The part of a path that is still open, and the pages behind it.
        func split(_ path: [JellyfinDirectory]) -> (open: [JellyfinDirectory], left: [JellyfinDirectory]) {
            guard let root = path.first?.node else { return ([], []) }
            let depth = path.firstIndex { closed(root, $0.node) } ?? path.count
            for page in path[..<depth] {
                for node in page.withdraw({ closed(root, $0) }) { albumPages[ObjectIdentifier(node)] = nil }
            }
            for node in path[depth...].flatMap(\.held) { albumPages[ObjectIdentifier(node)] = nil }
            return (Array(path[..<depth]), Array(path[depth...]))
        }
        let message = reply.error ?? "Jellyfin does not allow access to this folder."
        let shown = [directory, musicGrid], rows = shown.map { $0?.entries.count }
        let ended = musicSession.withdraw(closed, message: message)
        for (list, path) in trackLists {
            // The same list can be open through another folder. Only the way to it is shorter then.
            guard let root = path.first?.node, let last = path.last, !closed(root, last.node) else {
                trackLists[list] = nil
                continue
            }
            trackLists[list] = split(path.filter { !closed(root, $0.node) }).open
        }
        for (root, path) in savedPaths {
            let open = split(path).open
            savedPaths[root] = open.isEmpty ? nil : open
        }
        let (open, left) = split(folders)
        // The viewer looks at a page that has lost a row.
        let missed = left.isEmpty && !isOpen && directory?.photo == nil
            && shown.map { $0?.entries.count } != rows
        if !left.isEmpty {
            // Films that were opened from this one go with it.
            if let film = trail.first ?? selection, left.contains(where: { page in
                page.entries.contains { $0.video == film } || page.files.values.contains { $0.contains(film) }
                    || page.found?.rows.contains { $0.video == film } == true
            }) { selection = nil }
            folders = open
        }
        // The core has let go of what a search found, for any closed folder may have it.
        searchedPage?.found = nil
        // Whoever has gone elsewhere is told when they open it again.
        guard ended || missed || !left.isEmpty else { return }
        problem = message
        refusal = message
    }

    /// The viewer has gone on to something that was not refused.
    func clearRefusal() {
        albumRecoveryProblem = nil
        if refusal != nil, problem == refusal { problem = nil }
        refusal = nil
    }

    func selectVideo(_ node: JellyfinNode) {
        guard let video = node.video, directory.map({ lists(node, in: $0) }) == true else { return }
        selection = video
    }

    private func lists(_ node: JellyfinNode, in page: JellyfinDirectory) -> Bool {
        page.entries.contains { $0 === node } || page.found?.rows.contains { $0 === node } == true
    }

    private func containsVideo(_ item: JellyfinTitle) -> Bool {
        guard let directory else { return false }
        if directory.found?.rows.contains(where: { $0.video == item }) == true { return true }
        if item.movieKey != nil { return !directory.files(of: item).isEmpty }
        return directory.entries.contains(where: { $0.video == item })
    }

    func show(_ shelf: Shelf) {
        guard !applyingVisibility else { return }
        if self.shelf != shelf { showAllTonight = false }
        self.shelf = shelf
        query = ""
        search()
    }

    func play(_ item: JellyfinTitle, version: JellyfinVersion? = nil, fromStart: Bool = false, chapter: Double? = nil,
              preview: Bool = false, phone: PhoneChoice? = nil, ready: @escaping (MediaSource, Double) -> Void) {
        guard !applyingVisibility, !busy, selection == item, user != nil else {
            phone?.failed("The library is busy. Try again in a moment.")
            return
        }
        var request: [String: Any] = ["action": "play", "id": item.id]
        if !privateSession, let path = item.verifiedPath, approvedPaths.contains(path), chapter == nil {
            request["allow_copy"] = true
        }
        let picked = version ?? chosen
        if let picked { request["version"] = picked.id }
        else if !privateSession, let edition = item.edition { request["edition"] = edition }
        if let revision = picked?.revision {
            var settings: [String: Any] = ["revision": revision]
            if let audioIndex { settings["audio"] = audioIndex }
            if let subtitleIndex { settings["subtitle"] = subtitleIndex }
            request["selection"] = settings
        }
        if chapter != nil && (multipleSources || picked?.revision == nil) { return }
        failedPlay = nil
        let asked = clearings
        start(request, failed: phone?.failed) { library, reply in
            guard library.selection == item else { phone?.failed(PhoneChoice.replaced); return }
            if let versions = reply.versions, let first = versions.first {
                // A phone has no page to choose on: Direct Play the first one listed. The place its list
                // showed can be of a file that is gone, so only what the core says of this one counts.
                if let phone, version == nil {
                    library.play(item, version: first, fromStart: fromStart, phone: phone, ready: ready)
                    return
                }
                library.versions = versions
                phone?.failed("Choose a version on the player.")
                return
            }
            if !library.privateSession, let path = reply.verifiedPath, path == item.verifiedPath,
               library.approvedPaths.contains(path) {
                ready(MediaSource(kind: .local, location: path), library.startPosition(reply, item: item, asked: asked, fromStart: fromStart,
                                                                                       preview: preview))
                return
            }
            let source = MediaSource(kind: .url, location: reply.stream ?? "")
            guard source.isJellyfinStream else {
                library.problem = "Could not open the original file from Jellyfin."
                phone?.failed("Could not open the original file from Jellyfin.")
                return
            }
            let start = library.startPosition(reply, item: item, asked: asked, fromStart: fromStart, preview: preview,
                                              explicitVersion: version != nil)
            library.arm(source, item: item, version: picked?.id ?? reply.version)
            if library.followingEpisode == item.id { library.nextEpisodeOpens?(source) }
            library.followingEpisode = nil
            ready(source, chapter ?? start)
        }
    }

    /// Who waits for a play that no click on this Mac started.
    struct PhoneChoice {
        static let replaced = "Something else was chosen on the player."
        var failed: (String) -> Void
    }

    /// Play a row a phone chose by its id as if it had been selected here: the same
    /// title, history and rules. A page that was open comes back if nothing opens.
    func playChosen(_ id: String, fromStart: Bool, wanted: @escaping () -> Bool,
                    failed: @escaping (String) -> Void, ready: @escaping (MediaSource, Double) -> Void) {
        guard user != nil else { failed("Sign in to Jellyfin on the player."); return }
        guard !applyingVisibility else { failed("The library is still loading. Try again in a moment."); return }
        send(["action": "row", "id": id]) { [weak self, epoch = account] reply in
            guard let self else { return }
            guard wanted() else { failed(PhoneChoice.replaced); return }
            guard epoch == account, user != nil, !applyingVisibility, let item = reply.items?.first else {
                failed(reply.error ?? "This list is out of date. Open it again.")
                return
            }
            let page = selectedTitle
            if page?.id == item.id {
                // The newest choice wins over a play that is still being prepared.
                revision += 1
                busy = false
            }
            glancing = false
            selectedTitle = item
            let phone = PhoneChoice { [weak self] message in
                if let self, epoch == account, selectedTitle?.id == item.id, page?.id != item.id { selectedTitle = page }
                failed(message)
            }
            play(item, fromStart: fromStart, phone: phone) { source, start in
                guard wanted() else { phone.failed(PhoneChoice.replaced); return }
                ready(source, start)
            }
        }
    }

    private func start(_ request: [String: Any], failed: ((String) -> Void)? = nil,
                       then: @escaping (JellyfinLibrary, JellyfinReply) -> Void) {
        revision += 1
        busy = true
        albumRecoveryProblem = nil
        problem = nil
        let isPlay = request["action"] as? String == "play"
        let hasSelection = request["selection"] != nil
        send(request) { [weak self, current = revision, epoch = account] reply in
            guard let self, epoch == account else { failed?(PhoneChoice.replaced); return }
            if reply.expired == true && user != nil {
                expireSignIn()
                problem = reply.error
                failed?(reply.error ?? "Sign in to Jellyfin on the player.")
                return
            }
            guard current == revision else { failed?(PhoneChoice.replaced); return }
            busy = false
            if let error = reply.error {
                defer { failed?(error) }
                let waiting = unreached
                if reply.expired == true { expireSignIn() }
                pairing = nil
                problem = error
                goBackToWaiting(waiting)
                if isPlay { failedPlay = selection?.id }
                if hasSelection, let item = selection, !applyingVisibility {
                    // Refresh the page after a stale source. Never replay the
                    // failed request against a new edition or stream layout.
                    details = nil
                    selectedVersion = nil
                    movieVersions = []
                    loadDetails(item)
                }
            } else { then(self, reply) }
        }
    }

    func refresh() {
        guard let user, !applyingVisibility, !previewing else { return }
        if policyOwed, !privateSession {
            guard payingPolicy else { payPolicy(); return }
            refreshesAgain = true
            if let roots = try? privateLibraries() { endHidden(Set(roots)) }
            return
        }
        // Refresh the core's root membership snapshot before asking for rows.
        applyVisibility(showAdult, user: user, refreshing: true)
    }

    func search() {
        guard !applyingVisibility else { return }
        albumRecoveryProblem = nil
        refreshSearch()
    }

    private func refreshSearch() {
        savePath()
        selection = nil
        browsing += 1
        projection += 1
        arranging = false
        problem = nil
        searchTerm = query.trimmingCharacters(in: .whitespacesAndNewlines)
        loading = false
        if !searchTerm.isEmpty {
            results = []
            fetch(["action": "search", "query": searchTerm]) { library, reply in
                library.results = reply.items ?? []
                library.prefetch(library.items.prefix(6))
            }
        } else if shelf == .home {
            results = homeTitles
            if homeReady { revisitHome() } else { loadHome() }
        } else {
            results = shelf == .movies && cachedFilter == gridFilter ? movieList : []
            if indexed || (hasMovieRows && shelf == .movies) { project() }
            if !indexed { loadMovies() }
        }
    }

    // A later query supersedes the list, but a poster or next page must never
    // invalidate an in-flight Play or interrupt a choice of editions.
    private func fetch(_ request: [String: Any], then: @escaping (JellyfinLibrary, JellyfinReply) -> Void) {
        loading = true
        var payload = request
        payload["browse"] = true
        send(payload) { [weak self, current = browsing, epoch = account] reply in
            // Expiry belongs to the account even if the user left that shelf.
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard current == browsing else { return }
            loading = false
            if failed(reply) { return }
            guard reply.items != nil else { problem = "Could not read this collection."; return }
            then(self, reply)
        }
    }

    private func failed(_ reply: JellyfinReply) -> Bool {
        if let error = reply.error { problem = error; return true }
        return false
    }

    // Refresh progress without reconfiguring the account, closing a live
    // reader, or replacing the current selection or movie filters.
    func revisitHome() {
        payPolicy()
        guard homeReady, shelf == .home, searchTerm.isEmpty, directory == nil, user != nil,
              !applyingVisibility, !previewing, !privateSession else { return }
        followFolders()
        if viewingAvailable {
            refreshViewingHistory()
        } else if !loading {
            loadHome()
        }
    }

    private func applyHome(_ home: JellyfinHome) {
        continuing = home.continuing
        recent = home.added
        newEpisodes = home.episodes
        next = home.next ?? []
        if !failedHomePosters.isEmpty { failedHomePosters.formIntersection(recent.map(\.id)) }
        if let edit = continueRemoval, continuing.contains(where: {
            $0.dismissalKey == edit.key && ($0.dismissalDate ?? 0) > edit.date
        }) {
            continueRemoval = nil
        }
        guard shelf == .home, searchTerm.isEmpty else { return }
        results = homeTitles
        if let hero = results.first { loadBackdrop(hero) }
        prefetch(results.prefix(6))
    }

    // A menu can outlive its card. Never apply its action to a later viewing
    // or to a different account just because the item ID is the same.
    func removalTarget(_ item: JellyfinTitle) -> ContinueRemoval? {
        guard viewingAvailable, !privateSession, !applyingVisibility, editViewingHistory != nil,
              shelf == .home, searchTerm.isEmpty, continuing.contains(item) else { return nil }
        let record = viewingHistory.first { $0.id == item.id && $0.nextEpisode != true }
        if let record, let date = record.lastPlayed.flatMap({ Int64(exactly: $0) }),
           date > 0, record.lastPlayed == item.lastPlayed, let key = record.seriesID ?? record.remoteID {
            return ContinueRemoval(title: item.title, key: key, date: date, account: account)
        }
        // Resume may be newer than History or lack a dated History row.
        guard let key = item.dismissalKey, let date = item.dismissalDate, date > 0 else { return nil }
        return ContinueRemoval(title: item.title, key: key, date: date, account: account)
    }

    func removeFromContinue(_ item: JellyfinTitle, target: ContinueRemoval) {
        guard continueRemoval != target, removalTarget(item) == target else { return }
        setContinueHidden(target, hidden: true)
    }

    func undoContinueRemoval(_ edit: ContinueRemoval) {
        guard continueRemoval == edit else { return }
        setContinueHidden(edit, hidden: false)
    }

    private func setContinueHidden(_ edit: ContinueRemoval, hidden: Bool) {
        guard account == edit.account, viewingAvailable, !privateSession, !applyingVisibility,
              let editViewingHistory else { return }
        let result = editViewingHistory(.setRemoteHidden(id: edit.key, updatedAtUnix: edit.date,
                                                         fromHistory: false, hidden: hidden))
        if let failure = HistoryPageModel.failure(of: result) { problem = failure; return }
        problem = nil
        continueRemoval = hidden && result == .history(result: .done) ? edit : nil
        viewingChanged?()
        homeEdit += 1
        // Read the updated native dismissals against already authorized
        // shelves. No progress report or remote history mutation is needed.
        send(["action": "home"]) { [weak self, current = homeEdit] reply in
            guard let self, current == homeEdit, account == edit.account, !privateSession else { return }
            if let home = reply.home { applyHome(home) }
            else { viewingProblem = reply.error ?? "Couldn’t update Continue Watching." }
        }
    }

    func retryFolders() { followFolders(retry: true) }

    /// Ask the core which folders are hidden, for as long as it does not know. It answers at once and
    /// reads them on a thread of its own. This goes on whatever is shown, until another policy applies.
    private func followFolders(retry: Bool = false) {
        guard asksForFolders, !askingFolders, !previewing, user != nil, !applyingVisibility else { return }
        askingFolders = true
        folderTurn += 1
        if hiddenSet == 0 { folderStatus = "loading" }
        var request: [String: Any] = ["action": "folders"]
        if retry { request["retry"] = true }
        send(request) { [weak self, epoch = account, turn = folderTurn] reply in
            guard let self, epoch == account else { return }
            askingFolders = false
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard reply.error == nil else { folderStatus = "later"; return }
            folderStatus = reply.hiddenSet == 0 && reply.folders != "ready" ? reply.folders : nil
            if folderStatus == "later" {
                if let home = reply.home { applyHome(home) }
                if !searchTerm.isEmpty { searchAgain() }
            }
            if let set = reply.hiddenSet { applyHidden(set, reply) }
            let wait = reply.folders == "loading" ? 0.25 : reply.folders == "later" ? reply.again : nil
            guard let wait else { return }
            DispatchQueue.main.asyncAfter(deadline: .now() + wait) { [weak self] in
                guard let self, epoch == account, turn == folderTurn else { return }
                followFolders()
            }
        }
    }

    /// Show everything again without what this set of folders hides.
    private func applyHidden(_ set: Int, _ reply: JellyfinReply) {
        if set != hiddenSet {
            hiddenSet = set
            if let home = reply.home { applyHome(home) }
            refreshViewingHistory()
            cachedFilter = nil // the movies as they were
            if onMovieShelf && !indexed && !fetchingMovies {
                // The core has the films from before, and leaves out what is hidden now.
                if hasMovieRows { project(quietly: true) }
                loadMovies()
            } else if searchTerm.isEmpty { project() } else { searchAgain(without: true) }
            findAgain()
            if let selectedTitle, !similar.isEmpty {
                let before = similar
                similar = []
                offered.removeAll(where: before.contains)
                loadSimilar(selectedTitle)
            }
        }
        guard reply.refill == true, filledSet != set else { return }
        filledSet = set
        send(["action": "recent", "browse": true, "films": true]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            if let home = reply.home { applyHome(home); loadFresh() } else if filledSet == set { filledSet = 0 }
        }
    }

    // MARK: What is new on the server (#1917)

    /// The player asks its core for what is new. A test does that only when it is about it.
    @ObservationIgnored var asksForNews = false
    @ObservationIgnored var newsNumber: () -> UInt64 = { 0 }
    @ObservationIgnored private var connectNews: () -> Void = {}
    /// Whether a list of the library is on screen, in the library or on the Home of the player.
    @ObservationIgnored var listsVisible: () -> Bool = { false }
    @ObservationIgnored private var newsTimer: Timer?
    /// The number that the lists are right for.
    @ObservationIgnored private var newsSeen: UInt64 = 0
    @ObservationIgnored private var askingNews = false
    /// The folders that were not named: a page was on its way, or music plays from them.
    @ObservationIgnored private var newsOwed: [JellyfinDirectory] = []
    /// The folders that the request on its way has named.
    @ObservationIgnored private var newsPages: [JellyfinDirectory] = []
    /// What waits for that request.
    @ObservationIgnored private var afterNews: [() -> Void] = []
    @ObservationIgnored private var moviesWait = false
    /// All films are read again behind those on screen.
    @ObservationIgnored private var moviesBehind = false
    /// What was said about a page of films that did not come.
    @ObservationIgnored private var moviesProblem: String?
    /// The viewer asked Tonight for others meanwhile.
    @ObservationIgnored private var tonightOwed = false
    /// A whole list of films is on its way from the core.
    @ObservationIgnored private var arranging = false
    /// Until a folder that could not be read again is tried once more.
    static let rereadPause: TimeInterval = 10

    /// Look for news twice a second while a list is on screen. The server hears nothing of that.
    func followNews() {
        guard newsTimer == nil else { return }
        let timer = Timer(timeInterval: 0.5, repeats: true) { [weak self] timer in
            guard let self else { timer.invalidate(); return }
            if listsVisible() { lookForNews() }
        }
        timer.tolerance = 0.1
        RunLoop.main.add(timer, forMode: .common)
        newsTimer = timer
    }

    /// The folders that are open in a library, also in one that is not on screen.
    private var openFolders: [(root: JellyfinDirectory, page: JellyfinDirectory)] {
        var open: [(root: JellyfinDirectory, page: JellyfinDirectory)] = []
        for path in [folders] + Array(savedPaths.values) {
            guard let root = path.first, !isMusic(root.node) else { continue }
            for page in path where !open.contains(where: { $0.page === page }) { open.append((root, page)) }
        }
        return open
    }

    private func isBusy(_ page: JellyfinDirectory) -> Bool {
        // A start that still waits for the end of its list counts nothing yet, and takes what is new along.
        page.loading || page.renewing || (musicSession.uses(page.node) && !musicSession.awaits(page))
    }

    /// Take what the core has read since. No list is cleared for that, so the place, the filter and the
    /// selection stay, and nothing that plays is touched.
    func lookForNews() {
        guard asksForNews, !askingNews, user != nil, !privateSession, !applyingVisibility, !previewing,
              !policyOwed else { return }
        let number = newsNumber()
        let read = openFolders.filter { $0.page.since != nil }
        let free = read.filter { !isBusy($0.page) }
        guard number != newsSeen || free.contains(where: { folder in newsOwed.contains { $0 === folder.page } })
        else { return }
        newsOwed = read.map(\.page).filter(isBusy)
        newsPages = free.map(\.page)
        askingNews = true
        let named = free.map { (root: $0.root, page: $0.page, generation: $0.page.generation) }
        let asked = free.compactMap { folder -> [String: Any]? in
            guard let since = folder.page.since else { return nil }
            return ["root": folder.root.node.id, "parent": folder.page.node.id, "since": since]
        }
        send(["action": "news", "folders": asked]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            askingNews = false
            newsPages = []
            let waiting = afterNews
            afterNews = []
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            // With an error the lists stay. The number grows again when it is worth asking.
            newsSeen = reply.news ?? number
            if reply.error == nil {
                let pages = named.filter { $0.page.generation == $0.generation }
                take(reply, pages.map { ($0.root, $0.page) })
            }
            waiting.forEach { $0() }
        }
    }

    private func take(_ reply: JellyfinReply, _ named: [(root: JellyfinDirectory, page: JellyfinDirectory)]) {
        if reply.closed != nil { withdraw(reply) }
        if let home = reply.home { applyHome(home) }
        let again = Set(reply.reread ?? [])
        let patches = Dictionary((reply.folderNews ?? []).map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
        for (root, page) in named {
            let key = JellyfinFolderKey(root: root.node.id, parent: page.node.id)
            guard !again.contains(key) else { readAgain(page, in: root); continue }
            page.since = reply.news
            guard let patch = patches[key] else { continue }
            if isBusy(page) || !page.take(patch) { readAgain(page, in: root) }
        }
        if reply.movies == true {
            cachedFilter = nil
            if reply.moviesFrom != nil {
                // The films on screen stay until all pages are here again.
                projectedThrough = max(projectedThrough, page?.last ?? 0)
                page = nil
                indexed = false
                moviesBehind = hasMovieRows
            }
        }
        if let set = reply.hiddenSet, set != hiddenSet {
            applyHidden(set, reply)
        } else if reply.movies == true, onMovieShelf {
            if !indexed { loadMovies() } else if shelf == .movies { project(quietly: true) }
        }
    }

    /// Read a folder from its start, and change the rows on screen only when as many of them are here.
    private func readAgain(_ page: JellyfinDirectory, in root: JellyfinDirectory) {
        guard !isBusy(page) else {
            page.since = .max
            if !newsOwed.contains(where: { $0 === page }) { newsOwed.append(page) }
            return
        }
        page.renewing = true
        readAgain(page, in: root, from: 0, rows: [], missing: [:], reload: false, hidden: hiddenSet)
    }

    private func readAgain(_ page: JellyfinDirectory, in root: JellyfinDirectory, from offset: Int,
                           rows: [JellyfinNode], missing: [Int: String], reload: Bool, hidden: Int) {
        var request: [String: Any] = ["action": "children", "root": root.node.id, "parent": page.node.id,
                                      "offset": offset]
        if let sort = page.sort { request["sort"] = sort.rawValue }
        let asked = JellyfinClosedFolder(root: root.node.id, id: page.node.id)
        send(request) { [weak self, weak root, weak page, epoch = account, generation = page.generation] reply in
            guard let self, account == epoch else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard let root, let page, page.generation == generation else { return }
            guard reply.accessDenied != true else {
                page.renewing = false
                withdraw(reply, asked: asked)
                return
            }
            // Closed meanwhile. When it is opened anew it is read from its start.
            guard openFolders.contains(where: { $0.page === page }) || musicSession.awaits(page) else {
                page.renewing = false
                return
            }
            guard reply.error == nil, let entries = reply.entries, reply.nextOffset.map({ $0 > offset }) ?? true else {
                // The rows stay, and it is read again soon.
                page.renewing = false
                page.since = .max
                if musicSession.awaits(page) {
                    page.error = reply.error ?? "Could not read this folder."
                    finishAlbumPage(page)
                    page.error = nil
                }
                later(Self.rereadPause) { [weak self, weak page, weak root] in
                    guard let self, let page, let root, account == epoch, page.since == .max,
                          openFolders.contains(where: { $0.page === page }) else { return }
                    readAgain(page, in: root)
                }
                return
            }
            // Other folders are hidden by now, and one of these rows may be in them.
            guard hidden == hiddenSet else {
                readAgain(page, in: root, from: 0, rows: [], missing: [:], reload: false, hidden: hiddenSet)
                return
            }
            let rows = rows + entries
            var missing = missing
            missing[offset] = reply.missing
            let reload = reload || reply.reloadFolder == true
            if let next = reply.nextOffset, rows.count < page.count {
                readAgain(page, in: root, from: next, rows: rows, missing: missing, reload: reload, hidden: hidden)
                return
            }
            page.renewing = false
            page.since = reply.news
            page.renew(rows, next: reply.nextOffset, missing: missing, reload: reload)
            if page.wantsMore || musicSession.awaits(page) {
                page.wantsMore = false
                goOn(with: page, in: root)
            }
        }
    }

    /// The same search once more. What is listed stays until the answer is there, or when it fails.
    /// `without`: one of these titles can be hidden now, so none is shown before the core says so.
    private func searchAgain(without: Bool = false, last: Bool = false) {
        if without {
            guard !loading else { return } // it is on its way, and was sent after that
            results = []
            loading = true
        }
        send(["action": "search", "query": searchTerm, "browse": true]) {
            [weak self, current = browsing, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard current == browsing, loading == without else { return }
            if without { loading = false }
            if let items = reply.items {
                results = items
                if last { problem = nil }
            } else if without {
                problem = reply.error
                guard !last else { return }
                later(Self.rereadPause) { [weak self] in
                    guard let self, epoch == account, current == browsing else { return }
                    searchAgain(without: true, last: true)
                }
            }
        }
    }

    private func loadHome() {
        fetch(["action": "resume"]) { library, reply in
            library.applyHome(reply.home ?? JellyfinHome(continuing: reply.items ?? [], recent: []))
            library.fetch(["action": "recent", "films": true]) { model, reply in
                model.homeReady = true
                if let home = reply.home {
                    model.applyHome(home)
                } else {
                    let seen = Set(model.continuing.map(\.id))
                    let recent = (reply.items ?? []).filter { !seen.contains($0.id) }
                    model.applyHome(JellyfinHome(continuing: model.continuing, recent: recent))
                }
                model.loadFresh()
            }
        }
    }

    /// What came to each library. It has a list of its own, so nothing else waits for it.
    func loadFresh() {
        guard asksForFolders, !previewing, !applyingVisibility, !policyOwed, user != nil else { return }
        send(["action": "fresh"]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            if let rows = reply.fresh { fresh = rows }
        }
    }

    /// The widest picture that the server has of a listed title, show, album or folder.
    private func loadWide(_ id: String, done: @escaping (Data?) -> Void) {
        guard !previewing, !applyingVisibility, !policyOwed, user != nil else { done(nil); return }
        send(["action": "wide", "id": id]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            done(reply.images?[id])
        }
    }

    private func loadMovies() {
        // The films on screen stay while they are read again, and the viewer has asked for nothing.
        if !moviesBehind || results.isEmpty { loading = true }
        guard !fetchingMovies else { return }
        // The list may begin anew with the news that are on their way.
        if askingNews {
            if !moviesWait {
                moviesWait = true
                afterNews.append { [weak self] in
                    guard let self else { return }
                    moviesWait = false
                    if !indexed { loadMovies() }
                }
            }
            return
        }
        fetchingMovies = true
        let offset = page?.next ?? 0
        send(["action": "movies", "offset": offset, "browse": true]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            fetchingMovies = false
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            if reply.missing != nil {
                folderStatus = "later"
                if moviesBehind { loadMoviesLater() } else if onMovieShelf { loading = false }
                return
            }
            guard reply.error == nil, let rows = reply.items, let received = reply.page,
                  received.offset == offset,
                  received.next.map({ $0 > offset && received.last > offset }) ?? true else {
                if onMovieShelf, !moviesBehind || results.isEmpty {
                    problem = reply.error ?? "Unexpected movie page. Refresh the library."
                    moviesProblem = problem
                }
                if moviesBehind { loadMoviesLater() } else if onMovieShelf { loading = false }
                return
            }
            if problem != nil, problem == moviesProblem { problem = nil }
            moviesProblem = nil
            page = received
            hasMovieRows = hasMovieRows || !rows.isEmpty
            indexed = received.next == nil
            let behind = moviesBehind, tonight = tonightOwed
            if indexed { (moviesBehind, tonightOwed) = (false, false) }
            guard onMovieShelf else { return }
            // Tonight's picks stay as they are until the viewer asks for others.
            if behind, shelf == .tonight, !tonight, !results.isEmpty {
                if !indexed { loadMovies() }
                return
            }
            // Rust groups copies and applies the active filters even to a
            // partial catalogue. Double the interval between projections so
            // large libraries don't sort every preceding page on every fetch.
            if indexed || (shelf == .movies && hasMovieRows && received.last >= projectedThrough * 2) {
                let firstGrid = !indexed && projectedThrough == 0
                projectedThrough = received.last
                project(prioritizePosters: firstGrid, quietly: behind && !loading)
                if firstGrid { return }
            }
            if !indexed { loadMovies() }
        }
    }

    /// The core follows the films again only after it has given their first page. So it is asked until it does.
    private func loadMoviesLater() {
        page = nil
        later(Self.rereadPause) { [weak self, epoch = account] in
            guard let self, epoch == account, moviesBehind, onMovieShelf else { return }
            loadMovies()
        }
    }

    // Clearing a filter should not undo an explicit choice of sort order.
    func resetFilters() {
        genre = ""
        if shelf == .movies { year = nil }
        scope = .all
        project()
    }

    func selectScope(_ next: Scope) {
        let selected: Scope = scope == next ? .all : next
        guard scope != selected else { return }
        scope = selected
        project()
    }

    func selectOrder(_ next: Order) {
        guard order != next else { return }
        order = next
        project()
    }

    func selectGenre(_ next: String) {
        guard genre != next else { return }
        genre = next
        project()
    }

    func selectYear(_ next: Int?) {
        guard shelf == .movies, !applyingVisibility, year != next else { return }
        year = next
        project()
    }

    func reshuffle() {
        guard showingTonightPicks, canExpandTonight, !loading else { return }
        previous = items.map(\.id)
        seed &+= 1
        project()
    }

    /// `quietly`: the viewer has asked for nothing, so nothing says that the list is read.
    func project(preservingGrid: Bool = false, prioritizePosters: Bool = false, quietly: Bool = false) {
        guard !applyingVisibility, shelf != .home, searchTerm.isEmpty else { return }
        // A whole new list is on its way. It has the badges too.
        if preservingGrid && (shelf != .movies || !indexed || loading || arranging) { return }
        if previewing {
            results = shelf == .tonight ? continuing + recent.filter { $0.remaining <= 5400 && $0.played != true } : movieList
            scopeCounts = CatalogueSamples.previewCounts(results)
            return
        }
        guard indexed || (hasMovieRows && (shelf == .movies || moviesBehind)) else {
            results = []
            return
        }
        if !indexed, shelf == .tonight { tonightOwed = true }
        projection += 1
        if !preservingGrid { arranging = true }
        if !preservingGrid, !quietly { loading = true }
        let tonight = shelf == .tonight
        var request: [String: Any] = [
            "action": "discover", "minutes": tonight ? minutes : 0,
            "genre": genre, "filter": preservingGrid ? Scope.all.key : scope.key,
            "sort": tonight ? "shuffle" : order.key,
            "seed": seed
        ]
        if tonight {
            if let keep { request["keep"] = keep }
            request["previous"] = previous
        } else if let year {
            request["year"] = year
        }
        let resumeOffset = prioritizePosters ? page?.next : nil
        send(request) { [weak self, current = projection, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            // The transport is serial. Let the first visible covers enter
            // the queue before another page and its ancestry checks. A filter
            // change can supersede this projection but must not stall paging.
            defer {
                if let resumeOffset, self.account == epoch, self.onMovieShelf,
                   self.page?.next == resumeOffset, !self.fetchingMovies { self.loadMovies() }
            }
            guard current == projection else { return }
            arranging = false
            if preservingGrid {
                // A just-finished title may have left the In Progress scope.
                // Update its badge in place until the next explicit filter
                // change, without moving the grid or dismissing movie details.
                guard let items = reply.items else { return }
                var currentRows: [String: JellyfinTitle] = [:]
                for item in items {
                    if let key = item.movieKey, currentRows[key] == nil { currentRows[key] = item }
                    if currentRows[item.id] == nil { currentRows[item.id] = item }
                    for copy in item.copies ?? [] where currentRows[copy.id] == nil {
                        currentRows[copy.id] = item
                    }
                }
                results = results.map { item in
                    item.movieKey.flatMap { currentRows[$0] } ?? currentRows[item.id] ?? item
                }
                movieList = results
                scopeCounts = reply.scopeCounts ?? scopeCounts
                if scope == .all { genreCounts = reply.genreCounts ?? genreCounts }
                return
            }
            // While they are read again this is a part of them.
            loading = fetchingMovies || moviesBehind
            if failed(reply) { return }
            genres = reply.genres ?? []
            years = reply.years ?? []
            scopeCounts = reply.scopeCounts ?? [:]
            genreCounts = reply.genreCounts ?? [:]
            results = reply.items ?? []
            if !tonight {
                movieList = results
                cachedFilter = gridFilter
                if prioritizePosters { prefetch(results.prefix(6)) }
            }
            if tonight, let id = keep, !results.contains(where: { $0.id == id }) { keep = nil }
        }
    }

    // SwiftUI may start a previous History card's task after the profile
    // changed. Check its account-scoped route before requesting any artwork.
    private func canLoadArtwork(_ item: JellyfinTitle) -> Bool {
        guard let route = item.remoteID else { return true }
        return remoteViewing(route)?.id == item.id
    }

    func loadBackdrop(_ item: JellyfinTitle) {
        guard !previewing, !applyingVisibility, item.backdrop == true, backdrops[item.id] == nil,
              canLoadArtwork(item),
              wideRequests.insert(item.id).inserted else { return }
        send(["action": "backdrop", "id": item.id]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard let bytes = reply.images?[item.id], let image = NSImage(data: bytes) else { return }
            if backdrops.count >= 5, let oldest = backdrops.keys.first {
                backdrops.removeValue(forKey: oldest)
                wideRequests.remove(oldest)
            }
            backdrops[item.id] = image
        }
    }

    /// The cover of an album on the overview, where its library is not open.
    func arrivalAppeared(_ album: JellyfinNode) {
        guard !previewing, !applyingVisibility, user != nil, fresh.contains(where: { $0.id == album.id }) else { return }
        queueImage(album.id, artwork: album.artwork == true, tag: album.artworkTag)
        drainImages()
    }

    func posterAppeared(_ item: JellyfinTitle, own: Bool = false) {
        guard canLoadArtwork(item) else { return }
        guard own else { prefetch([item][...]); return }
        guard !previewing, !applyingVisibility else { return }
        queueImage(item.id, artwork: item.artwork, tag: item.artworkTag)
        drainImages()
    }

    func directoryArtworkAppeared(_ node: JellyfinNode) {
        // A delayed tile from a previous folder or account cannot request an image.
        guard !previewing, !applyingVisibility, user != nil,
              directory.map({ lists(node, in: $0) }) == true else { return }
        if let video = node.video {
            posterAppeared(video, own: true) // inside its series an episode is its still
        } else if node.folder || node.kind == "Photo" {
            if node.kind == "Photo", !node.folder, node.artwork == true, homeAvailable, libraryVisible(),
               let root = folders.first?.node, let type = root.collection?.lowercased(),
               (type == "photos" || type == "homevideos"), !seenPhotos.contains(where: { $0.node === node }) {
                seenPhotos.append(HomeItem(root: root, node: node))
                if seenPhotos.count > 12 { seenPhotos.removeFirst() }
            }
            queueImage(node.id, artwork: node.artwork == true, tag: node.artworkTag)
            drainImages()
        }
    }

    private func prefetch(_ titles: ArraySlice<JellyfinTitle>) {
        guard !previewing, !applyingVisibility else { return }
        for title in titles {
            let cover = title.shelfCover
            queueImage(cover.id, artwork: cover.artwork, tag: cover.tag)
        }
        drainImages()
    }

    func setPresentedPoster(_ id: String?, owner: UUID) {
        presentedPosters[owner] = id
        trimPosters()
    }

    private func touchPoster(_ id: String) {
        imageOrder.removeAll { $0 == id }
        imageOrder.append(id)
    }

    // Cache hits move to the end. Only inactive images can be evicted.
    // If the visible set itself exceeds the budget, trim again on disappearance.
    private func trimPosters() {
        guard imageOrder.count > 96 else { return }
        var inUse = Set(presentedPosters.values)
        if let playing = musicSession.playing { inUse.insert(playing.node.id) }
        while imageOrder.count > 96, let index = imageOrder.firstIndex(where: { !inUse.contains($0) }) {
            let old = imageOrder.remove(at: index)
            posters.removeValue(forKey: old)
            requested.remove(old)
            imageVersions.removeValue(forKey: old)
        }
    }

    private func queueImage(_ id: String, artwork: Bool, tag: String?) {
        if failedHomePosters.contains(id) { failedHomePosters.remove(id) }
        guard artwork else {
            imageVersions.removeValue(forKey: id)
            posters.removeValue(forKey: id)
            imageOrder.removeAll { $0 == id }
            waiting.removeAll { $0 == id }
            requested.remove(id)
            imageRetries.remove(id)
            return
        }
        if let tag, imageVersions[id] != tag {
            imageRetries.remove(id)
            imageVersions[id] = tag
            posters.removeValue(forKey: id)
            imageOrder.removeAll { $0 == id }
            if !waiting.contains(id) { requested.remove(id) }
        }
        if posters[id] != nil {
            touchPoster(id)
        } else if requested.insert(id).inserted {
            waiting.append(id)
        }
    }

    // A partial batch can miss one cover. Give only a still-presented
    // item one more attempt. Home movies already offer an explicit Retry.
    private func retryVisibleImage(_ id: String, version: String?) {
        guard presentedPosters.values.contains(id) || musicAlbum?.id == id else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self, epoch = account] in
            guard let self, epoch == account, !applyingVisibility, user != nil,
                  imageVersions[id] == version, posters[id] == nil,
                  presentedPosters.values.contains(id) || musicAlbum?.id == id,
                  requested.insert(id).inserted else { return }
            imageRetries.insert(id)
            waiting.append(id)
            drainImages()
        }
    }

    private func drainImages() {
        guard !loadingImages, !waiting.isEmpty else { return }
        loadingImages = true
        let batch = Array(waiting.prefix(6))
        waiting.removeFirst(batch.count)
        let versions = batch.map { imageVersions[$0] }
        send(["action": "artworks", "ids": batch]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            loadingImages = false
            for (id, version) in zip(batch, versions) where requested.contains(id) && version == imageVersions[id] {
                let retried = imageRetries.remove(id) != nil
                guard let bytes = reply.images?[id], let image = NSImage(data: bytes) else {
                    requested.remove(id)
                    if recent.contains(where: { $0.kind == "Movie" && $0.id == id }) {
                        failedHomePosters.insert(id)
                    } else if !retried {
                        retryVisibleImage(id, version: version)
                    }
                    continue
                }
                touchPoster(id)
                posters[id] = image
                cinema.measureCover(id, image)
                // Now Playing shows the album's cover too.
                if musicAlbum?.id == id { musicSession.onTransportChange() }
                trimPosters()
            }
            drainImages()
        }
    }

    func signOut() { signOut(byViewer: true) }

    /// `byViewer`: not a sign-in that has ended by itself or did not come about. Its account may come back, and
    /// finds its album and the files that are kept for it.
    private func signOut(byViewer: Bool) {
        // Cancelling Quick Connect also uses logout but does not remove a saved hint.
        let discard = !privateSession && (user != nil || restoring || canForgetSignIn)
        if discard {
            hintCache()?.clear()
            if byViewer { forgetAlbum() }
        }
        // "Forget sign-in" while the server is away: the account that would have come back does not.
        if discard, user == nil { accountEnds += 1 }
        let waiting = discard ? nil : unreached
        let left = !discard || !byViewer ? nil : user != nil ? knownProfile : sortStore?.savedProfile ?? knownProfile
        reset()
        if let left {
            knownProfile = nil
            leaves(left)
        }
        if discard { forgetSignIn() }
        send(["action": "logout"]) { _ in }
        goBackToWaiting(waiting)
    }

    /// `returns`: the same sign-in is still there, and is taken up again.
    private func reset(returns: Bool = false) {
        albumRecoveryProblem = nil
        sessionGeneration += 1
        if user != nil, !returns { accountEnds += 1 }
        lateRows = []
        restoring = false
        usingSavedLogin = false
        canRetryRestore = false
        needsFreshLogin = false
        sessionNotice = nil
        unreached = nil
        let stop = user != nil
        let closed = lastPlace()
        followed = nil
        clearCatalogue()
        // Still ahead of the end of the login, so its place is kept.
        if let closed { sendSample(closed, stopped: true, finished: false) }
        user = nil
        nextTitles = [:]
        adultApplied = false
        verifiedLAN = false
        appliedPrivateLibraries.removeAll()
        pairing = nil
        username = ""
        showAdult = false
        applyingVisibility = false
        showAllTonight = false
        scope = .all
        order = .year
        shelf = .home
        previewing = false
        viewingChanged?()
        mayAnswerChanged?()
        if stop { stopDirectPlay() }
        visibilityChanged?()
    }

    // A visibility change invalidates the same work as changing accounts,
    // including delayed artwork, playback, and page requests.
    private func clearDirectories() {
        clearPlaybackThumbnail()
        openedEdition = nil
        musicSession.stop()
        musicSession.clearRecentAlbums()
        seenPhotos = []
        albumPages = [:]
        trackLists = [:]
        savedPaths = [:]
        folders = []
        libraries = []
        navigator.reset()
    }

    private func clearCatalogue() {
        clearDirectories()
        // Another account or privacy mode must not inherit a library's order.
        preferenceProfile = nil
        sessionSorts = [:]
        revision += 1
        account += 1
        policyOwed = false
        policyProblem = nil
        payingPolicy = false
        askingFolders = false
        askingNews = false
        newsSeen = 0
        newsOwed = []
        moviesBehind = false
        moviesProblem = nil
        tonightOwed = false
        arranging = false
        newsPages = []
        afterNews = []
        moviesWait = false
        hiddenSet = 0
        folderStatus = nil
        filledSet = 0
        answerWaiting(JellyfinReply(error: "Open the library again."))
        invalidateViewing()
        browsing += 1
        projection += 1
        busy = false
        loading = false
        problem = nil
        selection = nil
        results = []
        homeReady = false
        continuing = []
        recent = []
        newEpisodes = []
        next = []
        fresh = []
        cinema.reset()
        page = nil
        keep = nil
        previous = []
        movieList = []
        cachedFilter = nil
        fetchingMovies = false
        hasMovieRows = false
        projectedThrough = 0
        indexed = false
        genres = []
        years = []
        year = nil
        scopeCounts = [:]
        genreCounts = [:]
        genre = ""
        posters = [:]
        failedHomePosters = []
        backdrops = [:]
        imageOrder = []
        presentedPosters = [:]
        imageVersions = [:]
        waiting = []
        imageRetries = []
        loadingImages = false
        requested = []
        wideRequests = []
        query = ""
        searchTerm = ""
    }

    func dismiss(keepingSelection: Bool = false) {
        // Leaving the browser for a waiting video must not cancel its album grant.
        if musicSession.loading || pendingAlbum()?.parked != true { musicSession.cancelStart() }
        cancelComparison()
        if user == nil {
            // Navigation during auto-restore must never revoke the saved token.
            if !restoring && (busy || pairing != nil) { signOut(byViewer: false) }
        } else if !applyingVisibility {
            // A pending Play must not replace the movie after returning to it.
            revision += 1
            busy = false
            if !keepingSelection && !keepsPage { selection = nil }
            keepsPage = false
        }
    }

    @MainActor func simulateLoginFailureForVerification() { problem = "Previous connection attempt" }

    @MainActor func loadVerificationCatalogue() {
        reset()
        previewing = true
        let sample = CatalogueSamples.data
        user = "Viewer"
        homeReady = true
        continuing = sample.resume
        recent = sample.recent
        results = continuing + recent
        movieList = sample.movies.sorted { ($0.year ?? 0) > ($1.year ?? 0) }
        genres = Array(Set(movieList.flatMap { $0.genres ?? [] })).sorted()
        indexed = true
        posters = sample.posters
        backdrops = sample.backdrops
        visibilityChanged?()
    }
}

private struct ViewingSample {
    let stream: String
    var position: Double
    var duration: Double
    var playing: Bool
    // Keep the clock target separate from every ordinary checkpoint.
    var target: (position: Double, since: TimeInterval)?

    func onLeaving(at now: TimeInterval) -> ViewingSample {
        guard let target, okp_seek_is_place_on_leaving(now - target.since) else { return self }
        return ViewingSample(stream: stream, position: target.position, duration: duration, playing: false)
    }
}

extension JellyfinLibrary {
    /// Draw only on existing, selectable rows in the current account. Never
    /// send a local folder title to the server to find alternate versions.
    func possibleEditions(of hint: String?) -> [JellyfinTitle] {
        guard let hint, !hint.isEmpty, user != nil, !applyingVisibility, !privateSession else { return [] }
        var seen = Set<String>()
        return (viewingHistory + results + lookupResults).filter {
            $0.kind == "Movie" && $0.filmHint == hint && seen.insert($0.id).inserted
        }
    }

    var historyCandidates: [HistoryCandidate] {
        guard viewingAvailable, !privateSession else { return [] }
        return viewingHistory.compactMap { item in
            guard let id = item.remoteID, let date = item.lastPlayed, let timestamp = Int64(exactly: date) else { return nil }
            let category: HistoryCategory = item.kind == "Movie" ? .movie : (item.kind == "Episode" ? .series : .other)
            let title = item.kind == "Episode" && item.series != nil ? "\(item.caption) · \(item.title)" : item.title
            return HistoryCandidate(id: id, title: title, category: category,
                                    position: item.position, duration: item.duration, finished: item.played == true,
                                    updatedAtUnix: timestamp, seriesId: item.seriesID, device: item.device,
                                    nextEpisode: item.nextEpisode == true, previewFrom: item.previewFrom,
                                    equivalentPaths: item.verifiedPath.map { approvedPaths.contains($0) ? [$0] : [] } ?? [])
        }
    }

    func remoteViewing(_ remoteID: String) -> JellyfinTitle? {
        guard !privateSession, viewingAvailable else { return nil }
        return viewingHistory.first { $0.remoteID == remoteID }
    }

    func configureHistory(directory: URL, dataDirectory: URL? = nil, cacheDirectory: URL? = nil) {
        guard directory.isFileURL, user == nil else { return }
        viewingDirectory = directory
        viewingDataDirectory = dataDirectory?.isFileURL == true ? dataDirectory : nil
        posterCacheDirectory = cacheDirectory?.isFileURL == true ? cacheDirectory : nil
    }

    private func invalidateViewing() {
        continueRemoval = nil
        homeEdit += 1
        cancelPendingObservations()
        cancelComparison()
        verifiedFile = nil
        approvedPaths = []
        episodeSource = nil
        skipNextEpisode()
        viewingRequest += 1
        lookupRequest += 1
        viewingHistory = []
        lookupResults = []
        armed = nil
        lastSample = nil
        checking = []
        viewingAvailable = false
        playlistProfile = nil
        viewingWritable = false
        syncEnabled = false
        changingConsent = false
        revokePending = false
        viewingProblem = nil
    }

    private func refreshSearchBadges(_ reply: JellyfinReply) {
        guard !privateSession, !loading, !searchTerm.isEmpty,
              let rows = reply.searchItems, rows.map(\.id) == results.map(\.id) else { return }
        results = rows
    }

    func refreshViewingHistory() {
        guard user != nil, !applyingVisibility, !privateSession, viewingAvailable else { return }
        viewingRequest += 1
        send(["action": "history"]) { [weak self, epoch = account, current = viewingRequest] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard current == viewingRequest, !privateSession else { return }
            viewingProblem = reply.error
            refreshSearchBadges(reply)
            if let home = reply.home { applyHome(home) }
            guard let items = reply.items, items != viewingHistory else { return }
            viewingHistory = items
            project(preservingGrid: true)
            viewingChanged?()
        }
    }

    func selectViewing(_ item: JellyfinTitle) {
        guard user != nil, !applyingVisibility else { return }
        selection = item
    }

    func resumeViewing(_ item: JellyfinTitle, fromStart: Bool = false, preview: Bool = false,
                       ready: @escaping (MediaSource, Double) -> Void) {
        guard !privateSession, viewingHistory.contains(item), !busy else { return }
        selectViewing(item)
        play(item, fromStart: fromStart, preview: preview, ready: ready)
    }

    /// `asked` is `clearings` when the request went out: a place that was cleared since then is gone.
    private func startPosition(_ reply: JellyfinReply, item: JellyfinTitle, asked: Int, fromStart: Bool = false,
                               preview: Bool = false, explicitVersion: Bool = false) -> Double {
        guard !privateSession, !fromStart, asked == clearings else { return 0 }
        // The core revalidated the exact edition before returning either local point.
        if preview { return reply.previewFrom ?? 0 }
        if let validated = reply.resumeAt { return validated }
        return !explicitVersion && reply.canResume == true ? item.localStart : 0
    }

    func setViewingRetention(_ days: Int) {
        guard days >= 0, days <= 365, retentionDays != days else { return }
        retentionDays = days
        guard !privateSession, viewingAvailable else { return }
        send(["action": "retainviewing", "days": days]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if let error = reply.error { problem = error }
            if let home = reply.home { applyHome(home) }
            refreshViewingHistory()
        }
    }

    func clearViewingHistory() {
        followed = nil
        musicSession.clearRecentAlbums()
        seenPhotos = []
        // The places of every account go at once, before anything a server is still asked for. What is open
        // goes on where it is, and is not kept until it is opened anew.
        cancelPendingObservations()
        clearings += 1
        openFilmSettles = false
        let places: Any = viewingDirectory.map { $0.path as Any } ?? NSNull()
        // A saved sign-in is only detached in a private session, or not back yet.
        let signedIn = user != nil || restoring || canRetryRestore || (privateSession && sessionStore != nil)
        if !filmEvent(["event": "cleared", "directory": places, "streams": openFilm.map { [$0] } ?? [String](),
                       "signed_in": signedIn]) {
            problem = "Not every place in a film could be removed."
        }
        // Also while a new content policy is on its way: the copy does not go on after it.
        verifiedFile = nil
        guard !privateSession, viewingAvailable else { return }
        continueRemoval = nil
        homeEdit += 1
        cancelPendingObservations()
        cancelComparison()
        approvedPaths = []
        episodeSource = nil
        skipNextEpisode()
        viewingRequest += 1
        clearedStream = lastSample?.stream ?? armed ?? clearedStream
        lastSample = nil
        armed = nil
        viewingHistory = []
        viewingChanged?()
        send(["action": "clearviewing"]) { [weak self, epoch = account] reply in
            guard let self, epoch == account else { return }
            if let error = reply.error { problem = error }
            refreshSearchBadges(reply)
            if let home = reply.home { applyHome(home) }
            project(preservingGrid: true)
        }
    }

    var reportingSummary: String {
        if privateSession { return "Private Session · No history or progress is saved." }
        if policyOwed { return "Progress sharing waits for your Jellyfin server." }
        if !viewingAvailable { return "Direct Play · Progress sharing unavailable for this profile." }
        if revokePending { return "Sharing is paused. Retry saving before quitting or sharing may resume on your next launch." }
        if !viewingWritable { return "Could not save viewing history for this profile." }
        if syncEnabled { return "Sync on · Only verified single editions can update Jellyfin." }
        return "Saved to OK Player history. Jellyfin progress sharing is off."
    }

    var canChangeSync: Bool { user != nil && viewingWritable && !privateSession && !applyingVisibility && !changingConsent }
    var consentEpoch: Int { account }

    func setSyncEnabled(_ enabled: Bool, for epoch: Int) {
        guard epoch == account, canChangeSync,
              revokePending ? !enabled : syncEnabled != enabled else { return }
        if !enabled { cancelPendingObservations() }
        changingConsent = true
        visibilityChanged?()
        send(["action": "consent", "enabled": enabled]) { [weak self] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            changingConsent = false
            revokePending = reply.revokePending == true || (!enabled && (reply.error != nil || reply.sync != false))
            syncEnabled = !revokePending && reply.sync == true
            problem = reply.error
            visibilityChanged?()
        }
    }

    // The session owns the playback clock. Project only an actual Direct Play
    // reader from this login, never the selected card or an arbitrary URL.
    func observePlayback(_ snapshot: SessionSnapshot, privateSession guest: Bool, batch: EventBatch? = nil) {
        noteOpenFilm(snapshot, privateSession: guest)
        let refused = clearedStream
        // Closed, or opened anew: what was refused of it is over. Also while nothing is followed.
        if clearedStream != snapshot.source?.location || snapshot.status == .opening { clearedStream = nil }
        if guest != privateSession {
            musicSession.stop()
            privateSession = guest
            // The snapshot still has what plays. It is not followed on the other side.
            clearedStream = snapshot.source?.location
            if let user, !previewing, sessionStore == nil {
                genre = ""
                scope = .all
                shelf = .home
                applyVisibility(false, user: user)
            } else if sessionStore != nil {
                // Detach even a fully restored account before entering Private.
                // Only the regular profile can read and reverify its grant.
                reset(returns: true)
                send(["action": "disconnect"]) { _ in }
                server = ""
                useConfiguredServerIfEmpty()
                if !guest { restoreSignIn() }
            } else if previewing {
                reset(returns: true)
            }
        }
        var rounds = batch?.events.filter { $0 == .filmRepeated }.count ?? 0
        if var film = followed {
            if followedStream(of: snapshot) == film.sample.stream { film.rounds += rounds }
            followed = guest ? nil : moved(film, to: snapshot)
        }
        guard !guest, viewingWritable, user != nil, !applyingVisibility else { return }
        if let source = snapshot.source, let episodeSource, episodeSource.stream != source.location,
           snapshot.status == .opening || snapshot.status == .playing {
            skipNextEpisode()
            self.episodeSource = nil
        }
        let stream = followedStream(of: snapshot)
        // A decoder error can arrive with mpv's EOF. Preserve the last
        // measured time instead of reporting the duration as watched.
        let failedEnd = batch?.events.contains {
            if case .error(.loadFailed, _, _) = $0 { return true }
            return false
        } == true
        let finished = snapshot.endReason == .eof && !failedEnd
        // Before the next film, which can be in the same batch. Not where the player was last seen: that can be the target of a seek that never arrived.
        // An end is told for the film it names, in the order in which they ended (#1815).
        for event in batch?.events ?? [] {
            switch event {
            case .filmCutShort(let place):
                guard let last = lastSample, place.isFinite, place >= 0 else { continue }
                lastSample = ViewingSample(stream: last.stream, position: min(place, last.duration),
                                           duration: last.duration, playing: last.playing)
            case .filmEnded(let source, let duration):
                guard let film = followedStream(at: source), film != refused else { continue }
                if let last = lastSample, last.stream == film {
                    sendRounds(rounds, of: last)
                    rounds = 0
                }
                // It is open again already when it is the only one that repeats.
                let opensAgain = film == stream && snapshot.status != .ended && snapshot.status != .idle
                sendEnd(of: film, duration: duration, opensAgain: opensAgain)
            default: continue
            }
        }
        if let previous = lastSample, previous.stream != stream {
            if verifiedFile?.token == previous.stream { verifiedFile = nil }
            if armed == previous.stream { armed = nil }
            lastSample = nil
            // They were its rounds: the next film has only opened.
            sendRounds(rounds, of: previous)
            rounds = 0
            // Its end would have come as an event above: the reason in the snapshot is of the next one.
            sendSample(previous.onLeaving(at: seekClock()), stopped: true, finished: false)
        }
        // A film of a saved playlist or of the last launch's queue has no library play to arm it. The core
        // follows it from its first sample, also when Retry opened it. Songs are called "Music" there.
        // A verified copy is followed again after a new content policy.
        if armed == nil, snapshot.status == .playing, let stream, stream != clearedStream, keepsPlace(stream) {
            armed = stream
        }
        guard let stream, armed == stream || lastSample?.stream == stream else { return }
        // Before a failure in the same batch: those rounds were over by then.
        if let last = lastSample, rounds > 0 {
            lastSent = ProcessInfo.processInfo.systemUptime
            sendRounds(rounds, of: last)
        }
        let ended = snapshot.status == .ended || snapshot.status == .idle
        if ended && failedEnd {
            if verifiedFile?.token == stream { verifiedFile = nil }
            if armed == stream { armed = nil }
            if let previous = lastSample {
                lastSample = nil
                sendSample(previous, stopped: true, finished: false)
            }
            return
        }
        // Nothing is said while a seek is under way: the server can hang, and then refuse it.
        if snapshot.seeking && !ended {
            if let last = lastSample, let position = snapshot.timePos, position.isFinite, position >= 0 {
                let target = min(position, last.duration)
                // Buffering updates for the same target must not extend the wait.
                if last.target?.position != target { lastSample?.target = (target, seekClock()) }
            }
            return
        }
        let leaving = ended && !finished && snapshot.endReason != .error && lastSample?.target != nil
        let clock = leaving ? lastSample?.onLeaving(at: seekClock()).position : (snapshot.seeking ? nil : snapshot.timePos)
        let playing = snapshot.status == .playing && !snapshot.buffering
        guard let position = clock ?? lastSample?.position,
              let duration = snapshot.duration ?? lastSample?.duration, duration > 0,
              position.isFinite, duration.isFinite, position >= 0 else { return }
        let sample = ViewingSample(stream: stream, position: position, duration: duration, playing: playing)
        let now = ProcessInfo.processInfo.systemUptime
        let turned = lastSample == nil || told?.playing != playing
        let needsUpdate = ended || (turned && checking.count < 2) || (checking.isEmpty && now - lastSent >= 1)
        if ended {
            if verifiedFile?.token == stream { verifiedFile = nil }
            if armed == stream { armed = nil }
            lastSample = nil
        } else {
            lastSample = sample
        }
        if needsUpdate {
            lastSent = now
            sendSample(sample, stopped: ended, finished: ended && finished)
        }
    }

    private func followedStream(of snapshot: SessionSnapshot) -> String? { followedStream(at: snapshot.source) }

    private func followedStream(at source: MediaSource?) -> String? {
        if let verifiedFile, source?.kind == .local, source?.location == verifiedFile.path {
            return verifiedFile.token
        }
        return source?.isJellyfinStream == true ? source?.location : nil
    }

    private func keepsPlace(_ stream: String) -> Bool {
        stream == verifiedFile?.token || (stream.hasPrefix("okpjellyfin://") && !stream.contains("/Music."))
    }

    /// `film` was watched to its end. One that opened and ended between two looks was never seen to play.
    private func sendEnd(of film: String, duration: Double?, opensAgain: Bool) {
        let seen = lastSample?.stream == film
        guard keepsPlace(film), let length = (seen ? lastSample?.duration : nil) ?? duration,
              length.isFinite, length > 0 else { return }
        let end = ViewingSample(stream: film, position: length, duration: length, playing: true)
        if !seen { sendSample(end, stopped: false, finished: false) }
        if seen { lastSample = nil }
        if !opensAgain {
            if verifiedFile?.token == film { verifiedFile = nil }
            if armed == film { armed = nil }
        }
        sendSample(end, stopped: !opensAgain, finished: true)
    }

    /// Where a film is that goes on while its policy is on its way or owed. `nil` once it is over.
    private func moved(_ film: (sample: ViewingSample, moved: Bool, rounds: Int),
                       to snapshot: SessionSnapshot) -> (sample: ViewingSample, moved: Bool, rounds: Int)? {
        guard followedStream(of: snapshot) == film.sample.stream,
              snapshot.status == .playing || snapshot.status == .paused else { return nil }
        guard !snapshot.seeking, let position = snapshot.timePos, let duration = snapshot.duration, duration > 0,
              position.isFinite, duration.isFinite, position >= 0 else { return film }
        let playing = snapshot.status == .playing && !snapshot.buffering
        return (ViewingSample(stream: film.sample.stream, position: position, duration: duration, playing: playing), true,
                film.rounds)
    }

    /// A new source was opened by the viewer or came up in the queue, also when the player stays paused over it.
    /// The session brings a film back only after a launch, when nothing is kept out yet. A Retry keeps the source.
    private func noteOpenFilm(_ snapshot: SessionSnapshot, privateSession guest: Bool) {
        let open = snapshot.source?.isJellyfinStream == true ? snapshot.source?.location : nil
        // Something else has opened. A film that only closes leaves the offer.
        if let source = snapshot.source, source.location != openFilm { followingEpisode = nil }
        if open != openFilm {
            openFilm = open
            openFilmSettles = open != nil
        }
        guard let open else { return }
        if openFilmSettles, snapshot.status == .playing || snapshot.status == .paused {
            openFilmSettles = false
            _ = filmEvent(["event": "begins", "stream": open])
        }
        if guest, !snapshot.seeking, let position = snapshot.timePos, position.isFinite, position >= 0 {
            _ = filmEvent(["event": "private", "stream": open, "position": position,
                           "playing": snapshot.status == .playing])
        } else if !guest, privateSession {
            _ = filmEvent(["event": "public", "stream": open])
        }
    }

    /// The application delegate may ask twice for the same window close.
    /// Wait for the last checkpoint and an immediately preceding sign-in
    /// or sign-out. The same application-level timeout bounds both writes.
    func flushViewingBeforeQuit(_ completion: @escaping () -> Void) -> Bool {
        let tracking = !privateSession && viewingWritable && user != nil && !applyingVisibility
        // A change of the content policy or a sign-out may have closed the film a moment ago.
        guard pendingSignInWrites > 0 || (!privateSession && pendingStops > 0) || (tracking && lastSample != nil)
        else { return false }
        quitCallbacks.append(completion)
        if tracking, let sample = lastSample {
            lastSample = nil
            armed = nil
            verifiedFile = nil
            sendSample(sample.onLeaving(at: seekClock()), stopped: true, finished: false)
        }
        return true
    }

    /// Where the film that is about to be closed was last seen. A private session has none.
    private func lastPlace(besides copy: String? = nil) -> ViewingSample? {
        guard !privateSession, let lastSample, lastSample.stream != copy else { return nil }
        return lastSample
    }

    private func stopCompleted() {
        pendingStops -= 1
        finishQuitIfReady()
    }

    private func finishQuitIfReady() {
        guard pendingStops == 0, pendingSignInWrites == 0, !quitCallbacks.isEmpty else { return }
        let callbacks = quitCallbacks
        quitCallbacks = []
        DispatchQueue.main.async { callbacks.forEach { $0() } }
    }

    /// The film was watched to its end `count` times, and is followed on from its start.
    private func sendRounds(_ count: Int, of sample: ViewingSample) {
        for _ in 0..<count {
            sendSample(ViewingSample(stream: sample.stream, position: sample.duration, duration: sample.duration,
                                     playing: true), stopped: false, finished: true)
        }
    }

    private func sendSample(_ sample: ViewingSample, stopped: Bool, finished: Bool) {
        let request: [String: Any] = [
            "action": "observe", "stream": sample.stream, "position": sample.position, "duration": sample.duration,
            "playing": !stopped && sample.playing, "stopped": stopped, "finished": finished,
        ]
        checkpoints += 1
        let checkpoint = checkpoints
        if stopped { pendingStops += 1 } else { checking.insert(checkpoint); told = sample }
        send(request) { [weak self, epoch = account] reply in
            guard let self else { return }
            checking.remove(checkpoint)
            defer { if stopped { self.stopCompleted() } }
            guard epoch == account, !privateSession, user != nil else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            if let error = reply.error, reply.unknown != true { viewingProblem = error }
            if reply.error != nil, reply.watching != true, !stopped {
                // The core does not follow this one. Asking again would only fail again.
                clearedStream = sample.stream
                if verifiedFile?.token == sample.stream { verifiedFile = nil }
                if armed == sample.stream { armed = nil }
                if lastSample?.stream == sample.stream { lastSample = nil }
            }
            if reply.reported == false { problem = "The Jellyfin edition or progress changed. Your local position is saved." }
            // Also when nothing was written: the rounds before it have been told meanwhile.
            if stopped && quitCallbacks.isEmpty {
                refreshViewingHistory()
            } else if !stopped, reply.saved == true, lastSample?.stream == sample.stream,
                      !isOpen, libraryVisible() {
                // The movie can still be playing in the corner. Refresh only
                // on a saved checkpoint, never on every playback clock tick.
                revisitHome()
            }
            // Paused or resumed while two were on their way: no later sample may say so.
            if !stopped, checking.count < 2, let last = lastSample,
               last.stream != told?.stream || last.playing != told?.playing {
                lastSent = ProcessInfo.processInfo.systemUptime
                sendSample(last, stopped: false, finished: false)
            }
        }
    }

    func searchCatalogue(_ query: String, completion: @escaping ([JellyfinTitle]) -> Void) {
        lookupRequest += 1
        lookupResults = []
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard user != nil, !applyingVisibility, !previewing, !term.isEmpty else { completion([]); return }
        send(["action": "lookup", "query": term]) { [weak self, epoch = account, current = lookupRequest] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; completion([]); return }
            guard current == lookupRequest else { return }
            lookupResults = reply.items ?? []
            completion(lookupResults)
        }
    }

    func queueNext(_ item: JellyfinTitle) {
        // The page of a title queues it, whatever the shelves list by now: a folder can hide it, or
        // a later page group a second file under it. The original file keeps its ID and edition pin.
        guard user != nil, !applyingVisibility, !previewing,
              selection == item || containsResult(item) || offered.contains(item) || viewingHistory.contains(item) ||
              containsLookup(item) || containsVideo(item) else { return }
        var request: [String: Any] = ["action": "queuerow", "id": item.id]
        if selection == item, let chosen, let pin = chosen.revision {
            request["version"] = chosen.id
            var selection: [String: Any] = ["revision": pin]
            if let audioIndex { selection["audio"] = audioIndex }
            if let subtitleIndex { selection["subtitle"] = subtitleIndex }
            request["selection"] = selection
        } else if item.multiple == true {
            selectViewing(item)
            problem = "Choose a version before adding this title to the queue."
            return
        }
        pendingRows += 1
        // Another policy of the same account looks at the row by itself.
        send(request) { [weak self, generation = sessionGeneration, guest = privateSession] reply in
            guard let self else { return }
            pendingRows -= 1
            guard generation == sessionGeneration, guest == privateSession else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard let stream = reply.queueStream else {
                problem = reply.error ?? "Could not add this title to Up Next."
                return
            }
            let add = { [weak self] in
                guard let self else { return }
                nextTitles[stream] = item
                playNext(MediaSource(kind: .url, location: stream))
            }
            if applyingVisibility || payingPolicy { lateRows.append(add) } else { add() }
        }
    }

    /// The core has looked at them by now, or holds them until it has.
    private func addLateRows() {
        let rows = lateRows
        lateRows = []
        rows.forEach { $0() }
    }

    /// The session tells its queue. `row`: the one after what plays, or the one that waits for Play.
    /// `playing`: what is open. A title of Play Next begins there without this library, which still has
    /// to know it, to offer the next episode when it ends.
    func queueChanged(playing: MediaSource?, next row: MediaSource?) {
        let row = row?.location
        if nextRow != row { nextRow = row }
        nextIsChosen = row.map { playing == nil || nextTitles[$0] != nil } ?? false
        guard let playing, openedEdition?.source != playing, let item = nextTitles[playing.location] else { return }
        openedEdition = privateSession ? nil : (playing, PlaybackEdition(account: account, item: item.id, version: nil), item)
        skipNextEpisode()
        episodeSource = item.kind == "Episode" && viewingWritable && !privateSession ? (playing.location, item) : nil
    }

    /// Whether Play Next has put `item` where it plays next.
    func isUpNext(_ item: JellyfinTitle) -> Bool {
        nextRow.flatMap { nextTitles[$0]?.id } == item.id
    }

    /// A failed or superseded save must resume its caller too. Requests run
    /// on the library worker, serialized with sign-in and visibility changes.
    @MainActor
    func playlistRequest(_ request: [String: Any]) async throws -> JellyfinReply {
        guard !privateSession, !applyingVisibility, user != nil, playlistProfile != nil || policyOwed else { throw SavedPlaylistQueue.Failure.jellyfin }
        let epoch = account
        let reply: JellyfinReply = await withCheckedContinuation { continuation in
            send(request) { continuation.resume(returning: $0) }
        }
        guard epoch == account, !privateSession, !applyingVisibility else { throw CancellationError() }
        if reply.expired == true { expireSignIn() }
        try Task.checkCancellation()
        if reply.otherProfile == true { throw SavedPlaylistQueue.Failure.otherProfile }
        if let message = reply.error, reply.policyRefusal == true || policyOwed {
            throw PlaylistPolicyFailure(message: message)
        }
        guard reply.error == nil, reply.expired != true else { throw SavedPlaylistQueue.Failure.jellyfin }
        return reply
    }

    func activateSavedPlaylist(_ batch: UUID) {
        send(["action": "activateplaylist", "batch": batch.uuidString]) { [weak self, epoch = account] reply in
            guard let self, account == epoch else { return }
            if reply.expired == true { expireSignIn() }
        }
    }
}

extension JellyfinLibrary {
    func cancelComparison() {
        comparisonProblem = nil
        guard comparisonProgress != nil else { return }
        comparisonRequest += 1
        comparisonProgress = nil
        send(["action": "cancelcompare"]) { _ in }
    }

    func verifyLocal(_ url: URL, for item: JellyfinTitle, report: Bool,
                     ready: @escaping (MediaSource, Double) -> Void) {
        guard url.isFileURL, !privateSession, viewingWritable, !busy, item == selection,
              let chosen, let revision = chosen.revision else { return }
        cancelComparison()
        comparisonProgress = 0
        comparisonRequest += 1
        let request: [String: Any] = [
            "action": "verify", "id": item.id, "version": chosen.id, "revision": revision,
            "path": url.path, "confirmed": true, "report": report && syncEnabled && !multipleSources,
        ]
        advanceComparison(request, url: url, ready: ready)
    }

    private func advanceComparison(_ request: [String: Any], url: URL,
                                   ready: @escaping (MediaSource, Double) -> Void) {
        send(request) { [weak self, epoch = account, job = comparisonRequest] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard job == comparisonRequest, !privateSession, comparisonProgress != nil else { return }
            if let ticket = reply.ticket, let total = reply.total, let checked = reply.checked,
               total > 0, checked >= 0, checked < total {
                comparisonProgress = checked / total
                advanceComparison(["action": "compare", "ticket": ticket], url: url, ready: ready)
                return
            }
            comparisonProgress = nil
            guard reply.identical == true, let token = reply.stream, token.hasPrefix("okpverified://") else {
                comparisonProblem = reply.error ?? "The files differ. Each version keeps its own position."
                return
            }
            // The selected URL came from the native file chooser. The server
            // and verification reply can never choose a path to open.
            verifiedFile = (url.path, token)
            approvedPaths.insert(url.path)
            armed = token
            _ = filmEvent(["event": "begins", "stream": token]) // the player opens it as a local file
            ready(MediaSource(kind: .local, location: url.path), reply.resumeAt ?? 0)
        }
    }
}

extension JellyfinLibrary {
    private func arm(_ source: MediaSource, item: JellyfinTitle, version: String? = nil) {
        openedEdition = privateSession ? nil : (source, PlaybackEdition(account: account, item: item.id, version: version), item)
        skipNextEpisode()
        episodeSource = nil
        guard viewingWritable, !privateSession else { return }
        armed = source.location
        if item.kind == "Episode" { episodeSource = (source.location, item) }
    }

    func offerNextEpisode(for ended: SessionSnapshot) {
        guard !privateSession, viewingWritable, !nextIsChosen,
              ended.status == .ended, ended.endReason == .eof,
              let episodeSource, ended.source?.location == episodeSource.stream else { return }
        episodeRequest += 1
        send(["action": "following", "id": episodeSource.item.id]) {
            [weak self, epoch = account, current = episodeRequest] reply in
            guard let self, epoch == account else { return }
            if reply.expired == true { expireSignIn(); problem = reply.error; return }
            guard current == episodeRequest, !privateSession, !nextIsChosen,
                  let episode = reply.items?.first, episode.nextEpisode == true else { return }
            nextEpisode = episode
            if !viewingHistory.contains(where: { $0.id == episode.id }) {
                viewingHistory.append(episode)
                viewingChanged?()
            }
        }
    }

    func skipNextEpisode() {
        episodeRequest += 1
        nextEpisode = nil
    }

    func playNextEpisode(ready: @escaping (MediaSource, Double) -> Void) {
        guard let nextEpisode, !privateSession, !busy else { return }
        selectViewing(nextEpisode)
        followingEpisode = nextEpisode.id
        play(nextEpisode, ready: ready)
    }
}
