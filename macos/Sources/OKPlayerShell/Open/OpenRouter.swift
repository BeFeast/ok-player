import AppKit
import COKPCore

/// The session as the open router uses it: plan queries and playback commands. The app
/// passes its `SessionClient`; tests pass a fake.
protocol OpenSession: AnyObject {
    func query(_ query: Query) -> QueryResult?
    func dispatch(_ command: Command) -> DispatchResult
}

extension SessionClient: OpenSession {}

/// What became of one open.
enum OpenOutcome: Equatable {
    /// The session was sent the playlist open the plan names; `title` names what
    /// opens (the first file or folder), for the window title.
    case opened(command: Command, result: DispatchResult, title: String)
    /// Each subtitle file went to the session, with these replies.
    case subtitlesAdded(results: [DispatchResult])
    /// Kept until the session exists: an open event that arrived while the app
    /// was still launching.
    case held
    /// Nothing to open: no local files, or the session's plan says so.
    case nothing
}

/// Where opened files go. An open panel's selection, a drop onto the window and
/// the system's open events (Finder's Open With, a drop on the Dock icon, files
/// the app is launched with) all go through `open(_:)`: one `open_paths` query,
/// whose plan the session computes with okp-core's rules, then the command the
/// plan names. Swift decides nothing about extensions.
///
/// Open events can arrive before the session exists, while the app launches.
/// They are held and opened together, as one playlist, once `connect(_:)` hands
/// the router its session.
final class OpenRouter {
    private(set) weak var session: OpenSession?
    /// Open events held until the session exists, oldest first.
    private(set) var held: [URL] = []
    /// What the latest `open(_:)` came to.
    private(set) var lastOutcome: OpenOutcome?

    /// The local file paths among `urls`, in order. Web URLs are not opened from
    /// here yet.
    static func paths(_ urls: [URL]) -> [String] {
        urls.filter(\.isFileURL).map { $0.standardizedFileURL.path }
    }

    /// The paths among `paths(urls)` that are folders, which the session opens
    /// whatever their names; a path it can tell nothing else about opens nothing.
    static func folders(_ urls: [URL]) -> [String] {
        urls.filter { $0.isFileURL && isFolder($0) }.map { $0.standardizedFileURL.path }
    }

    /// Whether a file URL names a folder. The file system says so when it can (a
    /// symbolic link counts as what it points to); a package such as an app bundle
    /// is a file to the user, not a folder. Without an answer from it, the URL's own
    /// form decides: open panels, Finder drags and Launch Services hand folders over
    /// as URLs ending in a slash.
    static func isFolder(_ url: URL) -> Bool {
        let target = url.resolvingSymlinksInPath()
        guard let values = try? target.resourceValues(forKeys: [.isDirectoryKey, .isPackageKey]),
              let directory = values.isDirectory else { return url.hasDirectoryPath }
        return directory && values.isPackage != true
    }

    /// The session's plan for `urls`; `.nothing` without a session or local files.
    func plan(for urls: [URL]) -> OpenPlan {
        let paths = OpenRouter.paths(urls)
        let query = Query.openPaths(paths: paths, folders: OpenRouter.folders(urls))
        guard !paths.isEmpty, case .openPaths(let plan)? = session?.query(query) else {
            return .nothing
        }
        return plan
    }

    /// Whether a drop of `urls` would do anything; the window shows its drop
    /// highlight only then.
    func accepts(_ urls: [URL]) -> Bool {
        switch plan(for: urls) {
        case .open: return true
        case .addSubtitles: return true
        case .nothing: return false
        }
    }

    /// Open `urls`, or hold them until the session exists.
    @discardableResult
    func open(_ urls: [URL]) -> OpenOutcome {
        let outcome = route(urls)
        lastOutcome = outcome
        return outcome
    }

    private func route(_ urls: [URL], singleTitle: Bool = false) -> OpenOutcome {
        guard session != nil else {
            let files = urls.filter(\.isFileURL)
            if files.isEmpty { return .nothing }
            held.append(contentsOf: files)
            return .held
        }
        let answer = self.plan(for: urls)
        switch answer {
        case .open(let sources, let subtitles):
            guard let session, let first = sources.first else { return .nothing }
            // A single movie must not enqueue other editions. Episodes use the
            // ordinary open so the session can discover and advance to siblings.
            let isolated = singleTitle && sources.count == 1 && subtitles?.isEmpty != false
                && !first.location.withCString { okp_is_episode_path($0) }
            let command = Command.playlist(action: isolated
                ? .openTitle(source: first)
                : .open(sources: sources, subtitles: subtitles))
            let title = (first.location as NSString).lastPathComponent
            return .opened(command: command, result: session.dispatch(command), title: title)
        case .addSubtitles(let paths):
            guard let session, !paths.isEmpty else { return .nothing }
            return .subtitlesAdded(results: paths.map { session.dispatch(.addSubtitle(path: $0)) })
        case .nothing:
            return .nothing
        }
    }

    /// Hand the router its session and open what was held, as one open. Returns
    /// that open's outcome, or `nil` when nothing was held.
    @discardableResult
    func connect(_ session: OpenSession, singleTitle: Bool = false) -> OpenOutcome? {
        self.session = session
        let waiting = takeHeld()
        guard !waiting.isEmpty else { return nil }
        let outcome = route(waiting, singleTitle: singleTitle && waiting.count == 1 && !Self.isFolder(waiting[0]))
        lastOutcome = outcome
        return outcome
    }

    /// Take the held open events without opening them (the smoke opens its
    /// fixture itself, on its own schedule).
    func takeHeld() -> [URL] {
        defer { held.removeAll() }
        return held
    }
}

/// The local files or dragged web URL text on a drag's pasteboard.
enum DropPayload {
    static func urls(from pasteboard: NSPasteboard) -> [URL] {
        let objects = pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true])
        return (objects as? [URL]) ?? []
    }

    /// A non-file URL or plain-text link dragged onto the window (empty when local
    /// file URLs are present so file drops keep priority).
    static func webURLText(from pasteboard: NSPasteboard) -> String? {
        guard urls(from: pasteboard).isEmpty else { return nil }
        if let objects = pasteboard.readObjects(forClasses: [NSURL.self], options: nil) as? [URL],
           let web = objects.first(where: { !$0.isFileURL && !$0.absoluteString.isEmpty }) {
            return web.absoluteString
        }
        for type in [NSPasteboard.PasteboardType.URL, .string] {
            if let text = pasteboard.string(forType: type)?.trimmingCharacters(in: .whitespacesAndNewlines),
               !text.isEmpty {
                return text
            }
        }
        return nil
    }
}
