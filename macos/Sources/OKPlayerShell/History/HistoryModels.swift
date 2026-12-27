import Foundation
import Observation

// The view models of the Welcome view's Continue watching shelf and of the History
// window. Everything they list comes from the session's history queries
// (docs/session-abi.md, "Watch history"): the shelf selection, the day buckets, the
// search, the labels and the resume positions are the core's. The models only ask,
// hold the answer for the SwiftUI views and turn clicks into session commands.

/// The session calls the history views make, as `SessionClient` answers them.
struct HistorySessionLink {
    var query: (Query) -> QueryResult?
    var dispatch: (Command) -> DispatchResult
    /// The shell's current offset from UTC; the session's days and `when` labels
    /// are local to it.
    var candidates: () -> [HistoryCandidate] = { [] }
    var playRemote: (String, HistoryOpening, Bool) -> Void = { _, _, _ in }
    var enqueue: (HistoryEntry) -> Void = { _ in }
    var utcOffsetSeconds: () -> Int32 = { Int32(TimeZone.current.secondsFromGMT()) }

    /// One history query: the session's answer, or why there is none.
    func history(_ query: HistoryQuery) -> Result<HistoryQueryResult, HistoryProblem> {
        switch self.query(.history(query: query)) {
        case .history(let result)?:
            return .success(result)
        case .rejected(_, let message)?:
            return .failure(HistoryProblem(message: message))
        case nil:
            return .failure(HistoryProblem(message: "There is no playback session."))
        case let other?:
            return .failure(HistoryProblem(message: "The session answered the history query with \(other)."))
        }
    }
}

struct HistoryProblem: Error, Equatable {
    var message: String
}

/// How a remembered entry is opened.
enum HistoryOpening: Equatable {
    /// As the session's resume rule says: from the remembered position when the rule
    /// allows it (never in a private session), else from the start.
    case resume
    /// From the start, whatever is remembered.
    case fromStart

    /// The open's `resume_from`: `nil` leaves the position to the session, and a
    /// `resume_from` in the open wins over the remembered one.
    var resumeFrom: Double? {
        switch self {
        case .resume: return nil
        case .fromStart: return 0
        }
    }
}

extension HistoryEntry: Identifiable {
    /// The source is the entry's identity in the history file.
    var id: String { "\(source.kind.rawValue):\(source.location)" }
    var isAvailable: Bool { available != false }
    /// The file is gone, rather than on a drive that is not connected.
    var isMissing: Bool { !isAvailable && offline != true && remoteId == nil && source.kind == .local }
    var unavailableLabel: String { offline == true ? "Offline" : "Missing" }
    /// A ready karaoke result is cached for the file as it is now.
    var hasKaraoke: Bool { karaoke == true && isAvailable }
}

/// The Welcome view's Continue watching shelf: the session's `welcome_shelf` answer.
/// With nothing listed the view shows the first-run card instead.
@Observable
final class ContinueWatchingModel {
    var showAll = false
    var canExpand: Bool { entries.count > 3 }
    var recent: Bool { entries.first?.recent == true }
    var visible: ArraySlice<HistoryEntry> { entries.prefix(3) }

    private(set) var entries: [HistoryEntry] = []
    private(set) var privateSession = false
    /// The YouTube video of the last launch, while it waits for Play.
    var waiting: WaitingVideo?
    @ObservationIgnored var onPlayWaiting: () -> Void = {}
    /// Why the shelf could not be read; the first-run card shows meanwhile.
    private(set) var problem: String?
    var dragActive = false
    /// Mirrors `HistoryIntegration.shelfView` visibility so mounted Home rails
    /// neither thrash while hidden nor stall after returning from another tab.
    var shelfVisible = true

    private let session: HistorySessionLink
    private let opener: (MediaSource, Double?) -> Void
    /// The Open button.
    @ObservationIgnored var onOpenFile: () -> Void = {}
    /// The Open URL button.
    @ObservationIgnored var onOpenURL: () -> Void = {}
    @ObservationIgnored var onOpenLibrary: (() -> Void)?
    /// The History button beside the cards.
    @ObservationIgnored var onShowHistory: () -> Void = {}
    @ObservationIgnored var onShowSettings: () -> Void = {}
    @ObservationIgnored var onPrivacyChanged: (Bool) -> Void = { _ in }
    /// Opens a source with that `resume_from` and starts karaoke for it.
    @ObservationIgnored var onOpenInKaraoke: (MediaSource, Double?) -> Void = { _, _ in }
    /// Off only for the `karaoke-history` negative control.
    @ObservationIgnored var showsKaraokeBadge = true

    /// `open` opens a source with that `resume_from`.
    init(session: HistorySessionLink, open: @escaping (MediaSource, Double?) -> Void) {
        self.session = session
        opener = open
    }

    /// Nothing to continue: the first-run card.
    var isFirstRun: Bool { entries.isEmpty }

    /// Ask the session for the shelf again.
    func refresh() {
        let query = HistoryQuery.continueWatching(limit: UInt32.max, utcOffsetSeconds: session.utcOffsetSeconds(),
                                                  remote: session.candidates())
        switch session.history(query) {
        case .success(.welcomeShelf(let privateSession, let entries)):
            let allowed = privateSession ? [] : entries
            if allowed.count <= 3 { showAll = false }
            self.entries = showsKaraokeBadge ? allowed : allowed.map { var entry = $0; entry.karaoke = nil; return entry }
            self.privateSession = privateSession
            onPrivacyChanged(privateSession)
            problem = nil
        case .success(let other):
            entries = []
            problem = "The session answered the shelf with \(other)."
        case .failure(let failure):
            entries = []
            problem = failure.message
        }
    }

    func onBrowseLibrary() {
        guard !privateSession else { return }
        onOpenLibrary?()
    }

    /// History routes can disappear while a menu is open. Resolve again at click time.
    func showDetails(_ entry: HistoryEntry, in library: JellyfinLibrary) {
        guard !privateSession, !library.privateSession, !library.applyingVisibility,
              let id = entry.remoteId, let item = library.remoteViewing(id),
              entries.contains(where: { $0.remoteId == id }), let onOpenLibrary else { return }
        onOpenLibrary()
        guard library.remoteViewing(id) == item else { return }
        library.selectViewing(item)
    }

    /// A click on a card.
    func resume(_ entry: HistoryEntry, preview: Bool = false) {
        guard !privateSession, entry.isAvailable else { return }
        if let remote = entry.remoteId { session.playRemote(remote, .resume, preview) }
        else { opener(entry.source, preview ? entry.previewFrom : nil) }
    }

    func enqueue(_ entry: HistoryEntry) {
        guard !privateSession else { return }
        session.enqueue(entry)
    }

    func hide(_ entry: HistoryEntry) {
        guard !privateSession else { return }
        let action: HistoryAction
        if let id = entry.remoteId {
            action = .setRemoteHidden(id: entry.seriesId ?? id, updatedAtUnix: entry.updatedAtUnix,
                                      fromHistory: false, hidden: true)
        } else { action = .setContinueHidden(source: entry.source, hidden: true) }
        let reply = session.dispatch(.history(action: action))
        refresh()
        if let failure = HistoryPageModel.failure(of: reply) { problem = failure }
    }

    /// The card's Open in Karaoke: the file opens and plays its cached karaoke result.
    func openInKaraoke(_ entry: HistoryEntry) {
        guard entry.hasKaraoke else { return }
        onOpenInKaraoke(entry.source, HistoryOpening.resume.resumeFrom)
    }

    func openFile() { onOpenFile() }
    func openURL() { onOpenURL() }

    func showHistory() { onShowHistory() }
    func showSettings() { onShowSettings() }
}

/// The History window: the session's `page` answer for the search field's text.
@Observable
final class HistoryPageModel {
    enum Content: Equatable {
        /// Nothing has been answered yet.
        case loading
        /// The query could not be answered; Retry asks again.
        case failed(String)
        /// Nothing is remembered.
        case empty
        /// Nothing matches the search (trimmed).
        case noMatch(String)
        /// The session's day groups, newest first.
        case sections([HistorySection])
    }

    /// The search field's text. Each change asks the session again.
    private(set) var search = ""
    private(set) var category: HistoryCategory?
    enum Facet: String, CaseIterable {
        case device = "Device", source = "Source", date = "Date"
        var options: [String] {
            switch self {
            case .device: return ["TV", "Mac"]
            case .source: return ["Jellyfin", "Local", "YouTube"]
            case .date: return ["Today", "Yesterday"]
            }
        }
    }
    private(set) var filters: [Facet: String] = [:]
    var showMoreFilters = false
    var prefersCovers = false
    var anchor: String?
    var scrollTarget: String?
    func restoreSelection() { scrollTarget = anchor; anchor = nil }
    var expanded: Set<String> = []
    @ObservationIgnored var onRetentionChanged: (Int) -> Void = { _ in }

    /// Only the files that are gone are listed.
    private(set) var showsMissing = false
    /// How many files are gone; the Missing filter is offered while there are any.
    private(set) var missingCount: UInt64 = 0

    /// The viewer chooses another list. What was kept was said about the one before.
    func setCategory(_ selected: HistoryCategory?) {
        guard category != selected || showsMissing else { return }
        kept = nil
        list(selected)
    }

    private func list(_ selected: HistoryCategory?) {
        category = selected
        showsMissing = false
        anchor = nil
        limit = pageSize
        refresh()
    }

    func showMissing() {
        guard !privateSession, !showsMissing else { return }
        kept = nil
        category = nil
        filters.removeAll()
        showMoreFilters = false
        showsMissing = true
        anchor = nil
        limit = pageSize
        refresh()
    }

    /// Whether the page lists every missing file, not only those a search or filter leaves.
    var listsAllMissing: Bool { showsMissing && search.isEmpty && filters.isEmpty }

    /// Ask how many files are gone. The session answers at once from its last check and
    /// checks every local file again in the background, so this follows a visit or a
    /// change of the history, not each keystroke of a search.
    func refreshMissing() {
        guard case .success(.missing(let count)) = session.history(.missing) else { return }
        missingCount = count
        // Not the viewer's choice: right after Remove Missing its word about the rest has to stay.
        if count == 0 && showsMissing { list(nil) }
    }

    func setFilter(_ facet: Facet, to value: String?) {
        guard filters[facet] != value else { return }
        filters[facet] = value
        anchor = nil
        limit = pageSize
        refresh()
    }

    func clearFilters() {
        category = nil
        showsMissing = false
        filters.removeAll()
        search = ""
        anchor = nil
        limit = pageSize
        refresh()
    }

    func resetBrowsing() {
        search = ""
        filters.removeAll()
        showMoreFilters = false
        showsMissing = false
        missingCount = 0
        anchor = nil
        category = nil
        scrollTarget = nil
        expanded = []
        notice = nil
        summary = ""
        content = .empty
        limit = pageSize
    }
    private(set) var content = Content.loading
    private(set) var privateSession = false
    /// Set once the user clears history until a new item is recorded.
    private(set) var cleared = false
    private(set) var retention: HistoryRetention = .forever
    private(set) var retentionOptions: [HistoryRetentionOption] = HistoryRetention.defaultOptions
    private(set) var entryCount: UInt64 = 0
    /// Resulting URL inside macOS Trash after the latest successful Move to Trash.
    private(set) var lastTrashedURL: URL?
    /// The line under the title, from the session.
    private(set) var summary = ""
    /// The line after the last entry, from the session.
    private(set) var endCap = ""
    /// Set while the session could not read the history file it started with.
    private(set) var readFailure: String?
    /// What the last action could not do.
    private(set) var notice: String? {
        didSet { kept = nil }
    }
    /// What Remove Missing has left in the history. No failure, so not a notice. It leaves with the
    /// next action, with another list and when History is opened again.
    private(set) var kept: String?

    /// History is opened again.
    func reopened() { kept = nil }
    var hasMore: Bool {
        if case .sections = content { return endCap.isEmpty }
        return false
    }

    private let session: HistorySessionLink
    private let opener: (MediaSource, Double?) -> Void
    private let revealer: (URL) -> Void
    private let trashItem: (URL) throws -> URL?
    private let pageSize: UInt32
    private var limit: UInt32
    @ObservationIgnored var allowsPagination = true
    @ObservationIgnored var trashFailureRemovesRowForVerification = false
    @ObservationIgnored var onBack: () -> Void = {}
    @ObservationIgnored var onShowSettings: () -> Void = {}
    @ObservationIgnored var onPrivacyChanged: (Bool) -> Void = { _ in }
    @ObservationIgnored var onPosterEvict: ([String]) -> Void = { _ in }
    @ObservationIgnored var onHistoryCleared: () -> Void = {}
    @ObservationIgnored var onToast: (String) -> Void = { _ in }
    @ObservationIgnored var onSaveVideo: (HistoryEntry) -> Void = { _ in }
    /// Opens a source with that `resume_from` and starts karaoke for it.
    @ObservationIgnored var onOpenInKaraoke: (MediaSource, Double?) -> Void = { _, _ in }
    @ObservationIgnored var confirmTrash: ((HistoryEntry, @escaping () -> Void) -> Void)?
    /// Asks where a missing file is now and hands the chosen file back.
    @ObservationIgnored var chooseFile: ((HistoryEntry, @escaping (URL) -> Void) -> Void)?
    @ObservationIgnored var confirmRemoveMissing: ((Int, @escaping () -> Void) -> Void)?
    @ObservationIgnored var confirmClear: ((@escaping () -> Void) -> Void)?

    /// `open` opens a source with that `resume_from`; `reveal` shows a local file in
    /// Finder; `trashItem` moves a local file to the recoverable macOS Trash.
    init(session: HistorySessionLink, open: @escaping (MediaSource, Double?) -> Void,
         reveal: @escaping (URL) -> Void, pageSize: UInt32 = 24,
         trashItem: @escaping (URL) throws -> URL? = HistoryPageModel.moveFileToTrash) {
        self.session = session
        opener = open
        revealer = reveal
        self.trashItem = trashItem
        let size = max(1, pageSize)
        self.pageSize = size
        limit = size
    }

    /// Move a local file to macOS Trash (recoverable; never deletes permanently).
    static func moveFileToTrash(_ url: URL) throws -> URL? {
        var resulting: NSURL?
        try FileManager.default.trashItem(at: url, resultingItemURL: &resulting)
        return resulting as URL?
    }

    func setSearch(_ text: String) {
        guard text != search else { return }
        search = text
        anchor = nil
        limit = pageSize
        refresh()
    }

    func loadMore() {
        guard hasMore, allowsPagination, limit <= UInt32.max - pageSize else { return }
        limit += pageSize
        refresh()
    }

    /// Ask the session for the page again, for the current search.
    func refresh() {
        show(session.history(timelineQuery(limit: limit)))
    }

    /// The search field's text and the chosen filters, as the session's search reads them.
    private var searchText: String {
        let terms = Facet.allCases.compactMap { facet -> String? in
            guard let value = filters[facet] else { return nil }
            return facet == .source && value == "YouTube" ? "source:youtube" : value
        }
        return ([search] + terms).filter { !$0.isEmpty }.joined(separator: " ")
    }

    private func timelineQuery(limit: UInt32) -> HistoryQuery {
        .timeline(search: searchText, utcOffsetSeconds: session.utcOffsetSeconds(), limit: limit,
                                          category: category, remote: session.candidates(), missing: showsMissing)
    }

    private func show(_ answer: Result<HistoryQueryResult, HistoryProblem>) {
        switch answer {
        case .success(.page(let privateSession, let readFailed, let unreadableCopy, let summary, let endCap, let sections)):
            self.privateSession = privateSession
            onPrivacyChanged(privateSession)
            if privateSession {
                resetBrowsing()
                self.endCap = ""
                readFailure = nil
                return
            }
            self.summary = summary
            self.endCap = endCap
            readFailure = readFailed ? Self.readFailureText(unreadableCopy: unreadableCopy) : nil
            let trimmed = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
            if !sections.isEmpty {
                cleared = false
                content = .sections(sections)
            } else if trimmed.isEmpty {
                content = .empty
            } else {
                content = .noMatch(trimmed)
            }
        case .success(let other):
            content = .failed("The session answered the history page with \(other).")
        case .failure(let failure):
            content = .failed(failure.message)
        }
    }

    /// Ask the session for the current privacy state, retention policy and cleared flag.
    func refreshPrivacy() {
        guard case .success(.privacy(let privateSession, let retention, let options, let cleared, let entryCount)) =
            session.history(.privacy) else { return }
        self.privateSession = privateSession
        onPrivacyChanged(privateSession)
        self.retention = retention
        retentionOptions = options.isEmpty ? HistoryRetention.defaultOptions : options
        onRetentionChanged(Int(retentionOptions.first { $0.retention == retention }?.days ?? 0))
        self.cleared = cleared
        self.entryCount = entryCount
    }

    /// The error state's Retry.
    func retry() {
        refresh()
    }

    func open(_ entry: HistoryEntry, _ opening: HistoryOpening, preview: Bool = false) {
        guard !privateSession, entry.isAvailable else { return }
        notice = nil
        anchor = entry.id
        if let remote = entry.remoteId { session.playRemote(remote, opening, preview) }
        else { opener(entry.source, preview ? entry.previewFrom : opening.resumeFrom) }
    }

    func enqueue(_ entry: HistoryEntry) {
        if !privateSession { session.enqueue(entry) }
    }

    func changeCategory(_ entry: HistoryEntry, to category: HistoryCategory?) {
        guard !privateSession, entry.remoteId == nil else { return }
        apply(.setCategory(source: entry.source, category: category))
    }

    func hide(_ entry: HistoryEntry, fromHistory: Bool) {
        guard !privateSession else { return }
        if let id = entry.remoteId {
            apply(.setRemoteHidden(id: fromHistory ? id : (entry.seriesId ?? id), updatedAtUnix: entry.updatedAtUnix,
                                   fromHistory: fromHistory, hidden: fromHistory || entry.hiddenFromContinue != true))
        } else if fromHistory {
            apply(.setHistoryHidden(source: entry.source, hidden: true))
        } else {
            apply(.setContinueHidden(source: entry.source, hidden: entry.hiddenFromContinue != true))
        }
    }

    private func apply(_ action: HistoryAction) {
        notice = Self.failure(of: session.dispatch(.history(action: action)))
        refresh()
    }

    /// Open in Karaoke, offered only on rows with a cached karaoke result. The session opens
    /// the file and starts karaoke from the cache once it has loaded; if the result has gone
    /// meanwhile it plays the original and reports the cache miss.
    func openInKaraoke(_ entry: HistoryEntry) {
        guard entry.hasKaraoke else { return }
        notice = nil
        onOpenInKaraoke(entry.source, HistoryOpening.resume.resumeFrom)
    }

    /// Forget the entry; the media itself is untouched.
    func remove(_ entry: HistoryEntry) {
        let reply = session.dispatch(.history(action: .remove(source: entry.source)))
        if let message = Self.failure(of: reply) {
            notice = "“\(entry.title)” was not removed from history: \(message)"
        } else {
            notice = nil
            if entry.source.kind == .local { onPosterEvict([entry.source.location]) }
            onToast("Removed from history")
        }
        refresh()
    }

    /// Ask where a missing file is now.
    func requestFind(_ entry: HistoryEntry) {
        guard entry.isMissing, !privateSession else { return }
        chooseFile?(entry) { [weak self] url in self?.relocate(entry, to: url) }
    }

    /// Point the entry at the file's new place; its saved position goes with it.
    func relocate(_ entry: HistoryEntry, to url: URL) {
        let target = MediaSource(kind: .local, location: url.path)
        let reply = session.dispatch(.history(action: .relocate(source: entry.source, to: target)))
        if let message = Self.failure(of: reply) {
            notice = "“\(entry.title)” still points to the old place: \(message)"
        } else {
            notice = nil
            onPosterEvict([entry.source.location])
            onToast("Found “\(url.lastPathComponent)”")
        }
        refresh()
        refreshMissing()
    }

    /// Ask before forgetting the missing files on this page, all of them, also those
    /// further down than the page has loaded. What was asked about is what goes.
    func requestRemoveMissing() {
        guard showsMissing, case .success(.page(_, _, _, _, _, let sections)) =
            session.history(timelineQuery(limit: UInt32.max)) else { return }
        let sources = sections.flatMap(\.entries).filter(\.isMissing).map(\.source)
        guard !sources.isEmpty else { return }
        if let confirmRemoveMissing {
            confirmRemoveMissing(sources.count) { [weak self] in self?.removeMissing(sources) }
        } else {
            removeMissing(sources)
        }
    }

    /// Forget the confirmed files. The session checks each one again first.
    private func removeMissing(_ sources: [MediaSource]) {
        let reply = session.dispatch(.history(action: .removeMissing(sources: sources)))
        if let failure = Self.failure(of: reply) {
            notice = "Missing files were not removed: \(failure)"
        } else {
            notice = nil
            let changed = if case .history(.unchanged) = reply { false } else { true }
            let files = sources.filter { $0.kind == .local }.map(\.location)
            // The reply says only whether anything went. The history knows what is left of it.
            let stayed = remembered(files)
            if changed {
                let staying = Set((stayed ?? []).map { Array($0.utf8) })
                onPosterEvict(files.filter { !staying.contains(Array($0.utf8)) })
                kept = Self.keptText(stayed?.count ?? 0)
            }
            onToast(Self.removalText(of: files.count, stayed: stayed?.count, changed: changed))
        }
        refresh()
        refreshMissing()
    }

    /// Those of `files` that are still in the history. Nil when the session does not say.
    /// Not a set: for Swift two spellings of one accented path are the same text.
    private func remembered(_ files: [String]) -> [String]? {
        guard case .success(.libraryMarks(false, let marks)) = session.history(.libraryMarks(paths: files)) else { return nil }
        return marks.map(\.path)
    }

    /// What went. It is on screen for a moment only, so what stayed is said on the page.
    static func removalText(of count: Int, stayed: Int?, changed: Bool) -> String {
        let one = count == 1
        switch (changed, stayed) {
        case (true, 0): return one ? "Missing file removed from history" : "Missing files removed from history"
        case (true, let stayed?):
            let removed = max(count - stayed, 1)
            return removed == 1 ? "Removed 1 file from history" : "Removed \(removed) files from history"
        case (true, nil): return "Files that are gone were removed from history"
        case (false, 0): return "Nothing to remove: the \(one ? "file is" : "files are") no longer in history"
        case (false, count): return "Nothing removed: the \(one ? "file is" : "files are") back"
        case (false, _): return "Nothing removed from history"
        }
    }

    /// A file stays when the last look has found it, and also when its drive has gone away
    /// meanwhile. The reply does not tell the two apart, so the text does not either.
    static func keptText(_ count: Int) -> String? {
        switch count {
        case 0: nil
        case 1: "1 file was kept: it may still exist"
        default: "\(count) files were kept: they may still exist"
        }
    }

    /// Only local files can be moved to macOS Trash; URLs never offer Trash.
    func canMoveToTrash(_ entry: HistoryEntry) -> Bool {
        entry.source.kind == .local
    }

    /// Only online URLs offer Save Video….
    func canSaveVideo(_ entry: HistoryEntry) -> Bool {
        entry.remoteId == nil && entry.source.kind == .url
    }

    /// Trigger explicit Save Video for an online History entry.
    func saveVideo(_ entry: HistoryEntry) {
        guard canSaveVideo(entry) else { return }
        onSaveVideo(entry)
    }

    /// Ask for native confirmation before moving a local file to Trash.
    func requestMoveToTrash(_ entry: HistoryEntry) {
        guard canMoveToTrash(entry) else { return }
        if let confirmTrash {
            confirmTrash(entry) { [weak self] in self?.moveToTrash(entry) }
        } else {
            moveToTrash(entry)
        }
    }

    /// Move a local file to recoverable macOS Trash, then commit the removal in the
    /// shared session. Failure leaves history and playback untouched.
    func moveToTrash(_ entry: HistoryEntry) {
        guard canMoveToTrash(entry) else { return }
        let fileURL = URL(fileURLWithPath: entry.source.location)
        do {
            lastTrashedURL = try trashItem(fileURL)
        } catch {
            notice = "Could not move “\(entry.title)” to Trash: \(error.localizedDescription)"
            if trashFailureRemovesRowForVerification {
                _ = session.dispatch(.history(action: .remove(source: entry.source)))
                refresh()
            }
            return
        }
        let reply = session.dispatch(.history(action: .commitTrashed(source: entry.source)))
        if let message = Self.failure(of: reply) {
            notice = "“\(entry.title)” was moved to Trash, but history could not be updated: \(message)"
        } else {
            notice = nil
            onPosterEvict([entry.source.location])
            onToast("Moved to Trash")
        }
        refresh()
    }

    /// Ask for native confirmation before clearing watch history.
    func requestClearHistory() {
        if let confirmClear {
            confirmClear { [weak self] in self?.clearHistory() }
        } else {
            clearHistory()
        }
    }

    /// Clear watch history in the shared session without touching media files.
    func clearHistory() {
        let reply = session.dispatch(.history(action: .clear))
        if let message = Self.failure(of: reply) {
            notice = "Watch history was not cleared: \(message)"
        } else {
            notice = nil
            cleared = true
            entryCount = 0
            onHistoryCleared()
            onToast("History cleared")
        }
        refresh()
    }

    /// Update the persisted history retention window in the shared session.
    func setRetention(_ retention: HistoryRetention) {
        let reply = session.dispatch(.history(action: .setRetention(retention: retention)))
        if let message = Self.failure(of: reply) {
            notice = "History retention was not changed: \(message)"
        } else {
            notice = nil
            self.retention = retention
        }
        refresh()
        refreshPrivacy()
    }

    /// Turn the private session on or off; the banner follows the session's answer.
    func setPrivate(_ enabled: Bool) {
        let reply = session.dispatch(.history(action: .setPrivate(enabled: enabled)))
        notice = Self.failure(of: reply).map { "The private session was not turned \(enabled ? "on" : "off"): \($0)" }
        refresh()
    }

    /// Only a local file has a place in Finder.
    func canReveal(_ entry: HistoryEntry) -> Bool {
        entry.source.kind == .local && entry.isAvailable
    }

    func reveal(_ entry: HistoryEntry) {
        guard canReveal(entry) else { return }
        revealer(URL(fileURLWithPath: entry.source.location, isDirectory: false)) // asks no disk
    }

    /// What went wrong with a history command, or `nil` when it was carried out or
    /// there was nothing to change.
    static func failure(of reply: DispatchResult) -> String? {
        switch reply {
        case .history(.done), .history(.unchanged): return nil
        case .history(.failed(let message)), .rejected(_, let message), .failed(_, let message): return message
        case .accepted, .noOp, .perform, .applied, .chapters, .seekDetails, .screenshot, .clipExport, .subtitles, .saveVideo:
            return "the session answered \(reply)"
        }
    }

    private static func readFailureText(unreadableCopy: String?) -> String {
        let listed = "Your history file could not be read, so only what you opened since OK Player started is listed."
        guard let unreadableCopy else { return listed }
        return "\(listed) The old file was kept as \(unreadableCopy)."
    }
}
