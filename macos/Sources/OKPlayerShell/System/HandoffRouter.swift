import Foundation

/// Four-character AppleEvent codes for Launch Services `GetURL` delivery,
/// avoiding header-import ambiguity across macOS SDK versions.
enum AppleEventCodes {
    static let internetEventClass: AEEventClass = 0x4755_524C // 'GURL' (kInternetEventClass)
    static let getURL: AEEventID = 0x4755_524C // 'GURL' (kAEGetURL)
    static let directObject: AEKeyword = 0x2D2D_2D2D // '----' (keyDirectObject)
    static let autoGenerateReturnID: AEReturnID = -1 // kAutoGenerateReturnID
    static let anyTransactionID: AETransactionID = 0 // kAnyTransactionID
}

/// Minimal session interface `HandoffRouter` talks to, so tests can exercise
/// pre-session queuing, focus-leak-free presentation, and routing without libmpv.
protocol HandoffSession: AnyObject {
    func query(_ query: Query) -> QueryResult?
    @discardableResult
    func dispatch(_ command: Command) -> DispatchResult
}

extension SessionClient: HandoffSession {}

/// Arrival-ordered queue for `ok-player://` Launch Services URL events and
/// companion/browser CLI handoff arguments.
///
/// Cold-start `kAEGetURL` events can arrive in `applicationWillFinishLaunching`
/// before `SessionClient` exists; the router buffers them in exact arrival order
/// and flushes them once `connect(_:)` is called.
final class HandoffRouter {
    enum Item: Equatable {
        case link(uri: String, origin: LinkOrigin)
        case launchArgs(args: [String], origin: LinkOrigin)
    }

    private weak var session: HandoffSession?
    private var pending: [Item] = []
    /// Called only when the core's pre-validation `presents_window` rule allows
    /// bringing the window forward (never for `add`/`next` while media plays).
    var onPresentWindow: () -> Void = {}
    /// Negative-control hook for `ok-player-links` verification only.
    var bypassValidationForVerification = false

    /// Case-insensitive scheme recognition matching `okp_core::ok_player_uri::is_link`.
    static func isOkPlayerURI(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.lowercased().hasPrefix("ok-player:")
    }

    /// An `http(s)` page or stream URL the system handed over (Open With, `open -a`,
    /// a get-URL event). The session classifies and opens it (`handle_launch_args`).
    static func isWebURL(_ raw: String) -> Bool {
        let lowered = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return lowered.hasPrefix("http://") || lowered.hasPrefix("https://")
    }

    /// Filter macOS/Xcode/internal flags while keeping companion switches
    /// (`--resume`, `--sub`, `--audio`), `--`, media paths, URLs, and `ok-player://` links.
    static func extractLaunchArgs(from arguments: [String]) -> [String] {
        var result: [String] = []
        let skipPrefixes = [
            "-psn_",
            "--smoke-test",
            "--check-document-types",
            "--snapshot-dir=",
            "--verify-",
            PlayerLauncher.playOnArgument,
        ]
        var index = 0
        while index < arguments.count {
            let token = arguments[index]
            if token == PlayerLauncher.startMutedArgument || skipPrefixes.contains(where: { token.hasPrefix($0) }) {
                index += 1
                continue
            }
            // macOS/Xcode defaults pairs such as `-AppleLanguages (en)` or `-NSDocumentRevisionsDebugMode YES`.
            if token == "-AppleLanguages" || token == "-NSDocumentRevisionsDebugMode" || token == "-ApplePersistenceIgnoreState" {
                index += 2
                continue
            }
            result.append(token)
            index += 1
        }
        return result
    }

    /// Connect the session and flush any handoffs buffered during cold launch.
    @discardableResult
    func connect(_ session: HandoffSession) -> Bool {
        self.session = session
        guard !pending.isEmpty else { return false }
        let items = pending
        pending.removeAll()
        for item in items {
            apply(item, on: session)
        }
        return true
    }

    /// Deliver an `ok-player://` link from Launch Services, Open URL, or browser bridge.
    @discardableResult
    func handleLink(_ uri: String, origin: LinkOrigin) -> DispatchResult? {
        let item = Item.link(uri: uri, origin: origin)
        guard let session else {
            pending.append(item)
            return nil
        }
        return apply(item, on: session)
    }

    /// Deliver filtered command-line arguments (companion CLI or single `ok-player://` link).
    @discardableResult
    func handleLaunchArgs(_ args: [String], origin: LinkOrigin = .commandLine) -> DispatchResult? {
        guard !args.isEmpty else { return nil }
        let item = Item.launchArgs(args: args, origin: origin)
        guard let session else {
            pending.append(item)
            return nil
        }
        return apply(item, on: session)
    }

    var pendingCount: Int { pending.count }

    @discardableResult
    private func apply(_ item: Item, on session: HandoffSession) -> DispatchResult {
        switch item {
        case .link(let uri, let origin):
            if bypassValidationForVerification,
               let components = URLComponents(string: uri),
               components.host?.lowercased() == "open",
               let rawPath = components.queryItems?.first(where: { $0.name == "path" })?.value,
               rawPath.hasSuffix(".txt") {
                // Deliberate negative control: skip core link validation for a non-media file.
                onPresentWindow()
                return session.dispatch(.open(source: MediaSource(kind: .local, location: rawPath)))
            }
            if case .linkInspection(let inspection)? = session.query(.inspectLink(uri: uri)) {
                if inspection.presentsWindow { onPresentWindow() }
            } else {
                onPresentWindow()
            }
            return session.dispatch(.handleLink(uri: uri, origin: origin))

        case .launchArgs(let args, let origin):
            if let linkURI = singleLinkToken(in: args) {
                if case .linkInspection(let inspection)? = session.query(.inspectLink(uri: linkURI)) {
                    if inspection.presentsWindow { onPresentWindow() }
                } else {
                    onPresentWindow()
                }
            } else {
                onPresentWindow()
            }
            return session.dispatch(.handleLaunchArgs(args: args, origin: origin))
        }
    }

    private func singleLinkToken(in args: [String]) -> String? {
        if args.count == 1, Self.isOkPlayerURI(args[0]) { return args[0] }
        if args.count == 2, args[0] == "--", Self.isOkPlayerURI(args[1]) { return args[1] }
        return nil
    }
}
