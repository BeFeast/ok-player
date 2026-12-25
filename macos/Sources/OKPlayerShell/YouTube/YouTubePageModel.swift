import COKPCore
import Foundation
import Observation

/// One card, ready to draw. Ranking, filters and marks belong to the core
/// (rust/crates/okp-core/src/youtube_page.rs).
struct YouTubeCard: Decodable, Identifiable, Equatable {
    let id, url, title: String
    var channelId, channel, thumbnail, published, views, reason: String?
    var duration, percent: Int?
    var live, premiere, short, viewed, later, starred: Bool
    var taste: Int
    var pinned, muted: Bool?
    var groups: [String]?

    var length: String? {
        guard let duration else { return nil }
        let tail = String(format: "%02d", duration % 60)
        return duration >= 3600
            ? "\(duration / 3600):" + String(format: "%02d", duration / 60 % 60) + ":" + tail
            : "\(duration / 60):" + tail
    }
}

/// A row of the side list. A pinned channel is also in the list of all channels.
struct YouTubeFeedLink: Decodable, Identifiable, Equatable {
    let section, feed, title: String
    let count: Int
    var id: String { section + "/" + feed }

    enum CodingKeys: String, CodingKey {
        case section, title, count
        case feed = "id"
    }
}

struct YouTubePrefs: Codable, Equatable {
    var viewMode = "list"
    var railVisible = true
    var hideShorts = true
    var liveMode = "separate"
    var durationFilter = "any"
    var statusFilter = "unwatched"
    var sortMode = "for_me"
    var updatedAtUnix = 0
}

struct YouTubeFeed: Decodable, Equatable {
    var title: String
    var items, live: [YouTubeCard]
    var total: Int
    var navigation: [YouTubeFeedLink]
    var prefs: YouTubePrefs
    var `private`, damaged, writable, canUndo, hasMore, loaded: Bool
    var subscriptionsFresh, channelsFresh, savedTopic: Bool
    /// What the viewer should know about whose subscriptions these are.
    var accountNote: String?
}

struct YouTubeReply: Decodable {
    var error, toast: String?
    var signed, signedOut, changed: Bool?
    var rotated: [WebCookie]?
    /// Which channel of the account its lists are of, when the request did not
    /// say it. Account data: it belongs to the cookies and into no log.
    var channel: String?
}

/// The core's page. Replies come back on the main queue.
protocol YouTubePageServing: AnyObject {
    func send(_ request: [String: Any], reply: @escaping (Data?) -> Void)
}

/// Requests start in order on one queue. A `fetch` then waits for YouTube on
/// another, so the page keeps answering meanwhile.
final class YouTubePageService: YouTubePageServing {
    private let queue = DispatchQueue(label: "OKPlayer.YouTube", qos: .userInitiated)
    private let directory: String
    private var privateSession: Bool
    private var handle: OpaquePointer?

    init(directory: String, privateSession: Bool) {
        self.directory = directory
        self.privateSession = privateSession
    }

    // A call in flight keeps the service alive.
    deinit { okp_youtube_free(handle) }

    func send(_ request: [String: Any], reply: @escaping (Data?) -> Void) {
        guard let bytes = try? JSONSerialization.data(withJSONObject: request) else { return reply(nil) }
        let text = String(decoding: bytes, as: UTF8.self)
        queue.async { [self] in
            if handle == nil { handle = directory.withCString { okp_youtube_new($0, privateSession) } }
            guard let handle else { return DispatchQueue.main.async { reply(nil) } }
            let run = { [self] in
                _ = self
                var answer: Data?
                if let raw = text.withCString({ okp_youtube_request(handle, $0) }) {
                    answer = Data(String(cString: raw).utf8)
                    okp_string_free(raw)
                }
                DispatchQueue.main.async { reply(answer) }
            }
            if request["op"] as? String == "fetch" { DispatchQueue.global(qos: .userInitiated).async(execute: run) }
            else { run() }
        }
    }
}

/// The player's own YouTube sign-in, as the page uses it.
struct YouTubePageAccount {
    /// The cookies, empty without a connected account, and where rotated ones go.
    var cookies: (@escaping ([WebCookie], @escaping ([WebCookie]) -> Void) -> Void) -> Void
    var connect: (@escaping (Bool) -> Void) -> Void
    /// The channel kept with them, and where the one YouTube names goes.
    var channel: (@escaping (String?, @escaping (String) -> Void) -> Void) -> Void

    init(cookies: @escaping (@escaping ([WebCookie], @escaping ([WebCookie]) -> Void) -> Void) -> Void,
         connect: @escaping (@escaping (Bool) -> Void) -> Void,
         channel: @escaping (@escaping (String?, @escaping (String) -> Void) -> Void) -> Void = { $0(nil) { _ in } }) {
        self.cookies = cookies
        self.connect = connect
        self.channel = channel
    }

    init(_ access: YouTubeAccessController) {
        self.init(cookies: access.browseCookies, connect: access.connectForBrowsing, channel: access.browseChannel)
    }
}

@Observable
final class YouTubePageModel {
    static let batch = 60

    private(set) var feed = "for_me"
    private(set) var page: YouTubeFeed?
    private(set) var busy = false
    private(set) var signedIn = false
    private(set) var isPrivate: Bool
    var text = "" {
        didSet { if text != oldValue { limit = Self.batch; refresh() } }
    }
    var channelFilter = ""

    @ObservationIgnored var play: (String) -> Void = { _ in }
    @ObservationIgnored var enqueue: (YouTubeCard) -> Void = { _ in }
    @ObservationIgnored var notify: (String) -> Void = { _ in }
    @ObservationIgnored private let service: YouTubePageServing
    /// `nil` in checks that must not reach the network.
    @ObservationIgnored private let account: YouTubePageAccount?
    @ObservationIgnored private var limit = YouTubePageModel.batch
    @ObservationIgnored private var viewing: UInt64 = 0
    @ObservationIgnored private var loading: UInt64 = 0
    /// Changes with the private session and the account. The core drops the rest.
    @ObservationIgnored private var session: UInt64 = 0
    @ObservationIgnored private var visible = false
    @ObservationIgnored private var ownerChecked = false
    /// What played when the history was cleared: not written down until something else plays.
    @ObservationIgnored private var unwatched: String?
    @ObservationIgnored private var playing: String?
    @ObservationIgnored private var watched: (url: String, position: Double, duration: Double, finished: Bool)?

    init(service: YouTubePageServing, account: YouTubePageAccount?, isPrivate: Bool) {
        self.service = service
        self.account = account
        self.isPrivate = isPrivate
    }

    var isSearch: Bool { feed.hasPrefix("search:") }
    var searchQuery: String { isSearch ? String(feed.dropFirst(7)) : "" }
    /// The feeds that need an account to have anything new.
    private var needsAccount: Bool { !isSearch && !feed.hasPrefix("channel:") && !["watch_later", "favorites"].contains(feed) }
    var showsConnect: Bool { !isPrivate && !signedIn && needsAccount && page != nil }
    var canShowMore: Bool { page.map { $0.total > $0.items.count + $0.live.count } ?? false }
    var canLoadMore: Bool { page?.hasMore == true && !canShowMore && (isSearch || feed.hasPrefix("channel:") || signedIn) }

    // MARK: Page

    /// Each visit shows the saved feed at once and then looks for a newer one.
    func shown() {
        visible = true
        refresh()
        identify()
    }

    /// Before the first look at the saved lists the core hears which channel is
    /// kept with the sign-in. Lists of another one go.
    private func checkOwner(then: @escaping () -> Void) {
        guard let account else { return then() }
        let asked = session
        account.channel { [weak self] channel, _ in
            guard let self, asked == session else { return }
            if !ownerChecked {
                ownerChecked = true
                var request: [String: Any] = ["op": "account", "session": asked]
                if let channel { request["channel"] = channel }
                service.send(request) { _ in }
            }
            then()
        }
    }

    func hidden() { visible = false }

    func refresh(then: ((YouTubeFeed) -> Void)? = nil) {
        if account != nil, !isPrivate, !ownerChecked {
            checkOwner { [weak self] in self?.refresh(then: then) }
            return
        }
        viewing &+= 1
        let (id, asked) = (viewing, session)
        let hour = Calendar.current.component(.hour, from: Date())
        service.send(["op": "view", "feed": feed, "text": text, "hour": hour, "limit": limit]) { [weak self] data in
            guard let self, asked == session, let next: YouTubeFeed = Self.decode(data) else { return }
            if id == viewing, page != next { page = next }
            // A newer view, for example of typed text, must not lose this step.
            then?(next)
        }
    }

    func setPrivate(_ value: Bool) {
        guard value != isPrivate else { return }
        isPrivate = value
        endSession()
        watched = nil
        feed = "for_me"
        page = nil
        text = ""
        channelFilter = ""
        service.send(["op": "session", "private": value, "session": session]) { _ in }
        if visible { shown() }
    }

    func accountReplaced() {
        endSession()
        page = nil
        service.send(["op": "forget", "session": session]) { [weak self] data in
            let reply: YouTubeReply? = Self.decode(data)
            if let problem = reply?.error { self?.notify(problem) }
        }
        refresh { [weak self] page in
            // What was read without the account went with its lists.
            guard let self, !busy, !page.loaded, isSearch || feed.hasPrefix("channel:") else { return }
            load(feed)
        }
    }

    /// The watch history was cleared: forget how far each video got.
    func historyCleared() {
        unwatched = playing
        watched = nil
        service.send(["op": "clear_watched"]) { [weak self] data in
            guard let self else { return }
            let reply: YouTubeReply? = Self.decode(data)
            if reply == nil || reply?.error != nil {
                notify(reply?.error ?? "Could not clear what was watched on YouTube")
            }
            if visible { refresh() }
        }
    }

    private func endSession() {
        session &+= 1
        viewing &+= 1
        loading &+= 1
        busy = false
        signedIn = false
        ownerChecked = false
    }

    func open(_ feed: String) {
        self.feed = feed
        limit = Self.batch
        text = ""
        let remote = isSearch || feed.hasPrefix("channel:")
        refresh { [weak self] page in
            guard let self, self.feed == feed, !remote, needsAccount, signedIn, !busy, !page.loaded else { return }
            load("subscriptions")
        }
        if remote { load(feed) }
    }

    func search() {
        let query = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if !query.isEmpty { open("search:" + query) }
    }

    func showMore() {
        limit += Self.batch
        if canShowMore { refresh() } else if canLoadMore { load(feed, more: true) }
    }

    func reload() {
        if isSearch || feed.hasPrefix("channel:") { load(feed) }
        else { identify(force: true) }
    }

    func connect() {
        account?.connect { [weak self] connected in
            if connected { self?.identify(force: true) }
        }
    }

    private func identify(force: Bool = false) {
        guard let account, !isPrivate else { return }
        let asked = session
        account.cookies { [weak self] cookies, _ in
            guard let self, asked == session else { return }
            signedIn = !cookies.isEmpty
            guard signedIn, !busy || force else { return }
            refresh { [weak self] page in
                guard let self, !busy || force else { return }
                if force || !page.subscriptionsFresh { load("subscriptions") }
                else if !page.channelsFresh { load("channels") }
            }
        }
    }

    private func load(_ feed: String, more: Bool = false) {
        guard let account else { return }
        loading &+= 1
        let (id, asked) = (loading, session)
        busy = true
        let fetch = { [weak self] (cookies: [WebCookie], channel: String?, keep: @escaping ([WebCookie]) -> Void,
                                   keepChannel: @escaping (String) -> Void) in
            guard let self, id == loading else { return }
            var request: [String: Any] = ["op": "fetch", "feed": feed, "more": more,
                                          "cookies": Self.json(cookies) ?? [], "session": asked]
            if let channel { request["channel"] = channel }
            service.send(request) { [weak self] data in
                guard let self, asked == session else { return }
                let reply: YouTubeReply? = Self.decode(data)
                if let rotated = reply?.rotated, !rotated.isEmpty { keep(rotated) }
                if let found = reply?.channel { keepChannel(found) }
                guard id == loading else { return }
                busy = false
                if reply?.signedOut == true { signedIn = false }
                if let problem = reply == nil ? "Could not load YouTube" : reply?.error { notify(problem) }
                let loaded = reply != nil && reply?.error == nil
                refresh { [weak self] page in
                    guard let self, loaded, !busy, !more else { return }
                    if feed == "subscriptions", !page.channelsFresh { load("channels") }
                    // They turned out to be of another channel, and the videos went.
                    else if feed == "channels", !page.subscriptionsFresh { load("subscriptions") }
                }
            }
        }
        // Only the account's own lists are read as the account: YouTube can
        // record the rest in its history.
        guard ["subscriptions", "channels"].contains(Self.source(of: feed)), !isPrivate else {
            fetch([], nil, { _ in }, { _ in })
            return
        }
        account.cookies { cookies, keep in
            account.channel { channel, keepChannel in fetch(cookies, channel, keep, keepChannel) }
        }
    }

    /// The feeds that are drawn from the subscriptions are read as them.
    private static func source(of feed: String) -> String {
        feed == "for_me" || feed.hasPrefix("group:") ? "subscriptions" : feed
    }

    // MARK: Marks

    func mark(_ card: YouTubeCard, _ action: String) {
        change(["op": "triage", "action": action, "video_id": card.id])
    }

    func channel(_ id: String, _ action: String, group: String? = nil) {
        var request: [String: Any] = ["op": "channel", "action": action, "channel_id": id]
        if let group { request["group_id"] = group }
        change(request)
    }

    func hideKeyword(_ word: String) { change(["op": "hide_keyword", "keyword": word]) }
    func toggleTopic() { change(["op": "topic", "query": searchQuery]) }
    func undo() { change(["op": "undo"]) }

    func set<Value>(_ key: WritableKeyPath<YouTubePrefs, Value>, _ value: Value) {
        guard var prefs = page?.prefs else { return }
        prefs[keyPath: key] = value
        page?.prefs = prefs
        limit = Self.batch
        change(["op": "prefs", "prefs": Self.json(prefs) ?? [:]])
    }

    private func change(_ request: [String: Any]) {
        service.send(request) { [weak self] data in
            let reply: YouTubeReply? = Self.decode(data)
            if let message = reply?.error ?? reply?.toast { self?.notify(message) }
            self?.refresh()
        }
    }

    // MARK: Playback

    /// What was watched, every five seconds of the video and at its end. Nothing of a queue that a private session
    /// left: its video still plays when the session ends, and the rows of a list can play on after it.
    func observe(_ snapshot: SessionSnapshot, guestQueue: Bool) {
        playing = snapshot.source?.location
        if playing != unwatched { unwatched = nil }
        if guestQueue { watched = nil; return }
        guard !isPrivate, let source = snapshot.source, source.kind == .url, unwatched == nil else { return }
        let same = watched?.url == source.location
        let duration = snapshot.duration ?? (same ? watched?.duration : nil) ?? 0
        guard duration.isFinite, duration > 0 else { return }
        let finished = snapshot.status == .ended && snapshot.endReason == .eof
        let position = finished ? duration : snapshot.timePos ?? 0
        guard position.isFinite, position > 0 else { return }
        if same, let watched, watched.finished == finished, abs(watched.position - position) < 5 { return }
        watched = (source.location, position, duration, finished)
        service.send(["op": "progress", "url": source.location, "position": position,
                      "duration": duration, "finished": finished]) { [weak self] data in
            let reply: YouTubeReply? = Self.decode(data)
            if let self, reply?.changed == true, visible { refresh() }
        }
    }

    // MARK: Documents

    private static func decode<Value: Decodable>(_ data: Data?) -> Value? {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return data.flatMap { try? decoder.decode(Value.self, from: $0) }
    }

    private static func json<Value: Encodable>(_ value: Value) -> Any? {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        return (try? encoder.encode(value)).flatMap { try? JSONSerialization.jsonObject(with: $0) }
    }
}
