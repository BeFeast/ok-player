import AppKit
import COKPCore
import Observation

struct LocalCatalogItem: Decodable, Identifiable, Equatable {
    enum Kind: String, Decodable { case movie, episode, file }
    let path, filename, title: String
    let kind: Kind
    let year: Int?
    let lookupTitle: String?
    var filmHint: String? = nil
    /// False while the drive or server that holds the file is away.
    var available: Bool? = nil
    var isOffline: Bool { available == false }
    var id: String { path }
    var source: MediaSource { MediaSource(kind: .local, location: path) }
}

struct LocalCatalogFolder: Decodable, Identifiable, Equatable {
    let path: String
    let online, available: Bool
    /// The disk or server has not answered yet.
    var pending: Bool? = nil
    var partial: Bool? = nil
    /// Subfolders that belong to another user of this Mac.
    var skipped: Int? = nil
    var id: String { path }
    var name: String { path.split(separator: "/").last.map(String.init) ?? path }
}

struct LocalCatalogDetails: Decodable {
    let overview: String
    let cast: [String]
    let poster: Data?
}

struct LocalCatalogReply: Decodable {
    var error: String?
    var folders: [LocalCatalogFolder]?
    var items: [LocalCatalogItem]?
    var partial, available, pending: Bool?
    var details: LocalCatalogDetails?
    var links: [LocalLink]?
    // One level of a linked folder.
    var target: String?
    /// Why it did not open: missing, denied, offline or unsupported.
    var reason: String?
    var directory: Bool?
    var subfolders: [LocalSubfolder]?
}

/// All enumeration, NFO parsing and optional metadata requests are off the UI
/// thread. The private switch also interrupts a multi-request lookup in Rust.
private final class LocalCatalogAccess {
    private let queue = DispatchQueue(label: "OKPlayer.LocalCatalog", qos: .utility)
    /// A lost server can hold a listing for minutes. Those calls touch no
    /// settings and must never queue ahead of the catalog's own.
    private let browsing = DispatchQueue(label: "OKPlayer.LocalCatalog.browse", qos: .userInitiated, attributes: .concurrent)
    private let handle: OpaquePointer?
    private let lock = NSLock()
    private var revision = 0

    init(directory: URL) {
        handle = directory.isFileURL ? directory.path.withCString { okp_local_catalog_new($0) } : nil
    }

    deinit {
        if let handle { okp_local_catalog_free(handle) }
    }

    func setPrivate(_ enabled: Bool) {
        lock.withLock {
            revision &+= 1
            if let handle { okp_local_catalog_set_private(handle, enabled) }
        }
    }

    func send(_ request: [String: Any], reply: @escaping (LocalCatalogReply) -> Void) {
        let start = lock.withLock { revision }
        queue.async { [self] in
            guard lock.withLock({ revision == start }) else { return }
            let response = execute(request)
            DispatchQueue.main.async { reply(response) }
        }
    }

    func browse(_ path: String, reply: @escaping (LocalCatalogReply) -> Void) {
        browsing.async { [self] in
            let response = execute(["action": "browse", "path": path])
            DispatchQueue.main.async { reply(response) }
        }
    }

    /// Reply when a folder that was too slow has answered.
    func settle(_ path: String, reply: @escaping () -> Void) {
        browsing.async { [self] in
            _ = execute(["action": "settle", "path": path])
            DispatchQueue.main.async(execute: reply)
        }
    }

    private func execute(_ request: [String: Any]) -> LocalCatalogReply {
        let failure = LocalCatalogReply(error: "Could not read the folder list.")
        guard let handle, let bytes = try? JSONSerialization.data(withJSONObject: request),
              let raw = String(decoding: bytes, as: UTF8.self).withCString({ okp_local_catalog_request(handle, $0) })
        else { return failure }
        defer { okp_string_free(raw) }
        return (try? JSONDecoder().decode(LocalCatalogReply.self, from: Data(String(cString: raw).utf8))) ?? failure
    }
}

/// A visible grid tile and its detail card share this exact image and request.
/// Only mounted covers retain a frame outside the bounded decoder cache.
@Observable
final class LocalPreview {
    fileprivate(set) var image: CGImage?
    fileprivate(set) var failed = false
    @ObservationIgnored fileprivate var fingerprint: String?
    @ObservationIgnored fileprivate var users = 0
    @ObservationIgnored fileprivate var task: Task<Void, Never>?
    /// Waits to ask a server again whose disks did not answer in time.
    @ObservationIgnored fileprivate var again: Task<Void, Never>?

    fileprivate var mounted: (key: String, image: CGImage)? {
        guard let fingerprint, let image else { return nil }
        return (fingerprint, image)
    }

    fileprivate func reset() {
        task?.cancel()
        again?.cancel()
        task = nil
        fingerprint = nil
        image = nil
        failed = false
    }

    deinit {
        task?.cancel()
        again?.cancel()
    }
}

@Observable
final class LocalCatalog {
    typealias Send = ([String: Any], @escaping (LocalCatalogReply) -> Void) -> Void
    enum Shelf: String, CaseIterable { case all = "All", movies = "Movies", series = "Series", files = "Files" }
    private(set) var folders: [LocalCatalogFolder] = []
    private(set) var items: [LocalCatalogItem] = []
    private(set) var privateSession = true
    private(set) var busy = false {
        didSet { if !busy, rescanNeeded { DispatchQueue.main.async { [weak self] in self?.rescan() } } }
    }
    @ObservationIgnored private var rescanNeeded = false
    @ObservationIgnored private var settling: [String: [() -> Void]] = [:]
    /// Counts what the user opened or selected, so a late disk never starts a
    /// video after they moved on.
    @ObservationIgnored private var attempt = 0
    private(set) var partial = false
    private(set) var problem: String?
    private(set) var selection: LocalCatalogItem?
    private(set) var details: LocalCatalogDetails?
    private(set) var loaded = false
    /// The server or disk of each folder outside this Mac, named once per scan.
    private var places: [String: String] = [:]
    var managingFolders = false {
        didSet {
            if !managingFolders {
                candidateFolder = nil
                candidateName = nil
                addingLinked = false
            }
        }
    }
    /// The sheet was opened for one linked folder, so it closes with the answer.
    @ObservationIgnored private var addingLinked = false
    var candidateFolder: URL?
    /// The name the user clicked. A link need not be called like its target.
    private(set) var candidateName: String?
    @ObservationIgnored var searchControls: (([String: HistoryControl]) -> Void)?
    @ObservationIgnored var gridControls: (([String: HistoryControl]) -> Void)?
    @ObservationIgnored var folderControls: (([String: HistoryControl]) -> Void)?
    @ObservationIgnored var readHistory: ([String]) -> QueryResult? = { _ in nil }
    private var marks: [String: LibraryMark] = [:]
    var query = ""
    var shelf = Shelf.all {
        didSet {
            guard shelf != oldValue else { return }
            attempt += 1
            links.close()
        }
    }
    var year: Int?
    // Library owns its poster references independently of History.
    private let posters: HistoryPosters
    private(set) var previews: [String: LocalPreview] = [:]
    /// A film from a network volume opens or plays, and pictures from there wait for it.
    var picturesWait = false
    @ObservationIgnored var loadPreview: @MainActor (String, Double, Bool) async -> CGImage?
    var affectedFolders: [LocalCatalogFolder] { folders.filter { !$0.available || $0.partial == true } }

    let links: LinkedFolders
    typealias Settle = (String, @escaping () -> Void) -> Void
    @ObservationIgnored private let send: Send
    @ObservationIgnored private let settle: Settle
    @ObservationIgnored private let privacyChanged: (Bool) -> Void
    @ObservationIgnored private var revision = 0

    convenience init(configDirectory: URL, cacheDirectory: URL? = nil, sharing history: HistoryPosters? = nil) {
        let access = LocalCatalogAccess(directory: configDirectory)
        let directory = cacheDirectory?.appendingPathComponent("local-posters-v1", isDirectory: true)
        self.init(send: access.send, browse: access.browse, settle: access.settle, privacyChanged: access.setPrivate,
                  posters: HistoryPosters(directory: directory, sharing: history))
    }

    init(send: @escaping Send,
         browse: @escaping LinkedFolders.Browse = { _, reply in reply(LocalCatalogReply(error: "Unavailable")) },
         settle: @escaping Settle = { _, _ in },
         privacyChanged: @escaping (Bool) -> Void = { _ in },
         posters: HistoryPosters = HistoryPosters()) {
        self.posters = posters
        links = LinkedFolders(browse: browse)
        loadPreview = { path, duration, retry in
            await posters.image(path: path, duration: duration, privateSession: false, retry: retry)
        }
        self.send = send
        self.settle = settle
        self.privacyChanged = privacyChanged
        posters.setPrivate(true)
        links.itemsChanged = { [weak self] in self?.refreshHistory() }
    }

    func setPrivate(_ enabled: Bool) {
        guard privateSession != enabled else { return }
        privacyChanged(enabled)
        revision &+= 1
        privateSession = enabled
        rescanNeeded = false
        attempt += 1
        marks = [:]
        busy = false
        selection = nil
        details = nil
        managingFolders = false
        problem = nil
        query = ""
        year = nil
        shelf = .all
        links.close()
        posters.setPrivate(enabled)
        posters.clear(removeFiles: false)
        reloadVisiblePreviews()
        // Catalog access is explicit. Do not initiate a scan on a privacy switch.
    }

    func showPreview(_ item: LocalCatalogItem) {
        if let active = previews[item.path] {
            active.users += 1
            return
        }
        let preview = LocalPreview()
        preview.users = 1
        previews[item.path] = preview
        if !privateSession { load(item.path, preview, retry: false) }
    }

    /// A picture that can be hours away is not shown as one that loads.
    func waitsForFilm(_ item: LocalCatalogItem) -> Bool { picturesWait && posters.isOnNetwork(item.path) }

    func hidePreview(_ item: LocalCatalogItem) {
        guard let preview = previews[item.path] else { return }
        preview.users -= 1
        if preview.users == 0 {
            preview.reset()
            previews.removeValue(forKey: item.path)
        }
    }

    func retryPreview(_ item: LocalCatalogItem) {
        guard !privateSession, let preview = previews[item.path], preview.failed,
              items.contains(item) else { return }
        load(item.path, preview, retry: true)
    }

    private func reloadVisiblePreviews(cacheCleared: Bool = false) {
        guard !previews.isEmpty else { return }
        let allowed = privateSession ? Set<String>() : Set((items + links.items).map(\.path))
        for (path, preview) in previews {
            guard allowed.contains(path) else {
                preview.reset()
                continue
            }
            // An ordinary scan must not cancel and requeue every pending decode.
            // Removing a grant invalidates pending requests, but a still from
            // a retained folder can be revalidated without blanking the tile.
            if !cacheCleared && preview.image == nil && preview.task != nil { continue }
            preview.task?.cancel()
            load(path, preview, retry: false)
        }
    }

    private func load(_ path: String, _ preview: LocalPreview, retry: Bool) {
        preview.again?.cancel()
        // Asking a lost server for a frame would hold up every other preview.
        if items.contains(where: { $0.path == path && $0.isOffline }) {
            preview.failed = preview.image == nil
            preview.task = nil
            return
        }
        let duration = marks[path]?.duration ?? 0
        preview.failed = false
        preview.task = Task { @MainActor [weak self, weak preview, posters, loadPreview] in
            guard !Task.isCancelled else { return }
            let cached = await posters.cachedPreview(path: path, mounted: preview?.mounted)
            guard !Task.isCancelled else { return }
            // Keep a mounted still while validating its fingerprint. A cache miss
            // must remove a replaced file's old frame before waiting for libmpv.
            preview?.fingerprint = cached?.key
            preview?.image = cached?.image
            if cached?.image != nil {
                preview?.task = nil
                return
            }
            let image = await loadPreview(path, duration, retry)
            guard !Task.isCancelled, let preview else { return }
            preview.image = image
            preview.failed = image == nil
            preview.task = nil
            guard image == nil, let next = posters.nextTry(path) else { return }
            preview.again = Task { @MainActor [weak self, weak preview] in
                guard (try? await Task.sleep(for: .seconds(max(0.1, next.timeIntervalSinceNow)))) != nil,
                      let self, let preview else { return }
                load(path, preview, retry: false)
            }
        }
    }

    /// Project the current session's exact local paths. A similarly named
    /// edition, remote entry or previous profile cannot supply a position.
    func refreshHistory() {
        let items = self.items + links.items.filter { !self.items.contains($0) }
        guard !privateSession, !items.isEmpty else {
            marks = [:]
            return
        }
        var current: [String: LibraryMark] = [:]
        for start in stride(from: 0, to: items.count, by: 512) {
            let paths = items[start...].prefix(512).map(\.path)
            guard case .history(.libraryMarks(false, let entries))? = readHistory(paths) else {
                marks = [:]
                return
            }
            for entry in entries { current[entry.path] = entry }
        }
        if marks != current { marks = current }
    }

    func place(of item: LocalCatalogItem) -> String {
        guard item.path.hasPrefix("/Volumes/") else { return "On this Mac" }
        return places.first { item.path.hasPrefix($0.key + "/") }?.value ?? "On this Mac"
    }

    func mark(for item: LocalCatalogItem) -> LibraryMark? {
        privateSession ? nil : marks[item.path]
    }

    func possibleEditions(of item: LocalCatalogItem) -> [LocalCatalogItem] {
        guard item.kind == .movie else { return [] }
        return editions(matching: item.filmHint).filter { $0.path != item.path }
    }

    func possibleEditions(of title: JellyfinTitle) -> [LocalCatalogItem] {
        guard !privateSession, title.kind == "Movie" else { return [] }
        return editions(matching: title.filmHint)
    }

    private func editions(matching hint: String?) -> [LocalCatalogItem] {
        guard let hint, !hint.isEmpty else { return [] }
        return items.filter { $0.kind == .movie && $0.filmHint == hint }
    }

    /// Native localized matching uses only library titles, filenames and years.
    /// Directory names and History are deliberately absent from the search text.
    func matches(_ query: String) -> [LocalCatalogItem] {
        let words = query.split(whereSeparator: { $0.isWhitespace }).map(String.init)
        guard !words.isEmpty else { return items }
        return items.filter { row in
            let text = [row.title, row.filename, row.year.map { String($0) } ?? ""].joined(separator: " ")
            return words.allSatisfy { text.localizedStandardContains($0) }
        }
    }

    var visibleItems: [LocalCatalogItem] {
        matches(query).filter { row in
            guard year == nil || row.year == year else { return false }
            switch shelf {
            // A .file is an unclassified video from a folder in the catalog.
            case .all, .files: return true
            case .movies: return row.kind == .movie
            case .series: return row.kind == .episode
            }
        }
    }

    func manageFolders() {
        guard !privateSession else { return }
        managingFolders = true
        if !loaded { refresh() }
    }

    func selectedFolders(_ urls: [URL]) {
        guard !privateSession, managingFolders, !busy, urls.count == 1, let selected = urls.first,
              selected.isFileURL else { return }
        candidateFolder = selected
        candidateName = nil
    }

    /// The only way a linked folder joins All and Search. The folder it leads to
    /// now is added; a link that is changed later adds nothing by itself.
    func addLinked(_ target: String?, name: String?) {
        guard !privateSession, !busy, let target else { return }
        manageFolders()
        addingLinked = true
        candidateName = name
        candidateFolder = URL(fileURLWithPath: target, isDirectory: true)
    }

    func cancelCandidate() {
        candidateFolder = nil
        candidateName = nil
        if addingLinked { managingFolders = false }
    }

    /// The row leads to linked folders from every tab. Their videos stay out of
    /// the tabs, the filters and search until the folder is added.
    var showsLinks: Bool { year == nil && query.isEmpty && !links.cards.isEmpty }
    /// A search or a year is about the library, so its results come first. The
    /// open folder is there again when they are cleared.
    var browsingLink: Bool { year == nil && query.isEmpty && !links.levels.isEmpty }

    func refresh() {
        links.reload()
        guard !busy else { return }
        update(["action": "scan"])
    }

    /// Run once the folder answers. One wait per folder, however many ask.
    private func whenSettled(_ path: String, _ then: @escaping () -> Void) {
        guard settling[path] == nil else { settling[path]?.append(then); return }
        settling[path] = [then]
        settle(path) { [weak self] in
            self?.settling.removeValue(forKey: path)?.forEach { $0() }
        }
    }

    private func rescan() {
        guard rescanNeeded, !busy else { return }
        rescanNeeded = false
        update(["action": "scan"])
    }

    func add(_ directory: URL, online: Bool) {
        guard !privateSession, !busy, directory.isFileURL else { return }
        update(["action": "add", "path": directory.path, "online": online])
    }

    func remove(_ folder: LocalCatalogFolder) {
        guard !privateSession, !busy, folders.contains(folder) else { return }
        update(["action": "remove", "path": folder.path])
    }

    func setOnline(_ allowed: Bool, for folder: LocalCatalogFolder) {
        guard !privateSession, !busy, folders.contains(folder) else { return }
        update(["action": "permission", "path": folder.path, "online": allowed])
    }

    private func update(_ request: [String: Any]) {
        busy = true
        problem = nil
        send(request) { [weak self, current = revision] reply in
            guard let self, current == revision else { return }
            busy = false
            guard let rows = reply.items, let roots = reply.folders else {
                problem = folderProblem(reply.error ?? "Could not read the folder list.",
                                        path: request["path"] as? String)
                // A failed refresh cannot vouch for previously available files.
                if request["action"] as? String == "scan" {
                    items = []
                    folders = []
                    marks = [:]
                    reloadVisiblePreviews()
                    select(nil)
                }
                return
            }
            if addingLinked, request["action"] as? String == "add" { managingFolders = false }
            let removed = request["action"] as? String == "remove"
            if removed {
                if roots.isEmpty {
                    posters.clear()
                } else {
                    let retained = Set(rows.map(\.path))
                    posters.evict(paths: items.map(\.path).filter { !retained.contains($0) })
                }
            }
            items = rows
            folders = roots
            let mounts = LinkPlace.mounts()
            places = Dictionary(roots.filter { $0.path.hasPrefix("/Volumes/") }
                .map { ($0.path, LinkPlace.describe($0.path, mounts: mounts).label) }, uniquingKeysWith: { first, _ in first })
            links.update(reply.links ?? [], grants: roots.map(\.path))
            refreshHistory()
            reloadVisiblePreviews(cacheCleared: removed)
            partial = reply.partial == true
            loaded = true
            // A disk that went away or came back keeps the open card. Any other
            // change closes it, so a revoked description never stays on screen.
            if var kept = selection, !rows.contains(kept) {
                let row = rows.first { $0.path == kept.path }
                kept.available = row?.available
                if kept == row { selection = row } else { select(nil) }
            }
            for root in roots where root.pending == true {
                whenSettled(root.path) { [weak self] in
                    guard let self, current == revision else { return }
                    rescanNeeded = true
                    DispatchQueue.main.async { [weak self] in self?.rescan() }
                }
            }
            if let year, !rows.contains(where: { $0.year == year }) { self.year = nil }
        }
    }

    private static let accessHelp = "Reconnect the drive if needed. In System Settings → Privacy & Security → Files & Folders, allow OK Player access, then click Refresh."

    static let pendingHelp = "This disk or server has not answered yet. Its videos are listed as soon as it does."

    /// A readable folder whose scan skipped something (#1218). This is not an
    /// access refusal for the folder itself, so it never points at Files & Folders.
    static let partialHelp = "Some items could not be read: a subfolder OK Player cannot open, or more files than one scan lists. Videos that were found are shown. Click Refresh to scan once more."

    var folderWarning: String? {
        let affected = affectedFolders
        guard partial || !affected.isEmpty else { return nil }
        guard !privateSession else { return "Some folders could not be fully listed. End Private Session to review folders." }
        let paths = affected.map {
            ($0.pending == true ? "Waiting for: " : $0.available ? "Incomplete scan: " : "Unavailable: ") + $0.path
        }
        let summary = paths.isEmpty ? "Some folders could not be fully listed." : paths.joined(separator: "\n")
        var help: [String] = []
        if affected.contains(where: { $0.pending == true }) { help.append(Self.pendingHelp) }
        if affected.contains(where: { !$0.available && $0.pending != true }) { help.append(Self.accessHelp) }
        if affected.contains(where: { $0.available }) || affected.isEmpty { help.append(Self.partialHelp) }
        return ([summary] + help).joined(separator: "\n")
    }

    // The catalog currently returns a message rather than a typed error code.
    private static let unavailableFolder = "This folder is unavailable. Check access and add it again."

    private func folderProblem(_ message: String, path: String?) -> String {
        guard !privateSession, let path else { return message }
        guard message == Self.unavailableFolder else { return message + "\n" + path }
        return "Folder unavailable: " + path + "\n" + Self.accessHelp + " If the folder moved, add it again."
    }

    func select(_ item: LocalCatalogItem?) {
        if let item, !items.contains(item) { return }
        attempt += 1
        selection = item
        details = nil
    }

    func loadDetails(for item: LocalCatalogItem) {
        guard !privateSession, !busy, selection == item, item.lookupTitle != nil else { return }
        busy = true
        problem = nil
        send(["action": "details", "path": item.path]) { [weak self, current = revision] reply in
            guard let self, current == revision else { return }
            busy = false
            guard selection == item, !privateSession else { return }
            if reply.error == Self.unavailableFolder {
                let grant = folders.first { item.path.hasPrefix($0.path + "/") }
                problem = folderProblem(Self.unavailableFolder, path: grant?.path)
            } else {
                problem = reply.error
            }
            details = reply.details
        }
    }

    /// Revalidate the folder grant and file after a scan, including for
    /// context menus and search results that could outlive the selection.
    func open(_ item: LocalCatalogItem, perform: @escaping (MediaSource) -> Void) {
        guard !busy, items.contains(item) else { return }
        busy = true
        problem = nil
        attempt += 1
        send(["action": "check", "path": item.path]) { [weak self, current = revision, asked = attempt] reply in
            guard let self, current == revision else { return }
            busy = false
            guard reply.available == true, items.contains(item) else {
                let grant = folders.first { item.path.hasPrefix($0.path + "/") }
                if reply.pending == true, let grant {
                    problem = "Waiting for \(grant.name). The video opens when it answers."
                    whenSettled(grant.path) { [weak self] in
                        guard let self, asked == attempt, current == revision else { return }
                        problem = nil
                        open(item, perform: perform)
                    }
                    return
                }
                problem = folderProblem(reply.error ?? "This file is unavailable.", path: grant?.path)
                return
            }
            perform(item.source)
        }
    }
}
