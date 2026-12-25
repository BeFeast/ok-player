import Foundation

/// The shell's part of YouTube's bot-wall recovery (#1117). The session decides
/// when a step runs (okp-session `url_resolve`); this only answers its requests
/// with the player-owned web views and writes rotated cookies back. A private
/// session is the session's to enforce: it never asks for cookies then.
final class YouTubeAccessController {
    /// How long a minted token is offered for; the session caps it at six hours.
    static let poTokenLifetimeSeconds: UInt64 = 6 * 60 * 60

    var dispatch: ((Command) -> DispatchResult)?
    /// The sign-in state changed (Settings shows it).
    var onSignedInChanged: ((Bool) -> Void)?
    /// The account was signed out, or another sign-in was made.
    var onAccountReplaced: (() -> Void)?
    /// The YouTube page reads no account while this is true.
    var isPrivate: () -> Bool = { false }
    let web: YouTubeWebAccessing
    private var identity: UInt64 = 0
    /// Changes with every sign-in made here.
    private var signIns: UInt64 = 0
    private var signedOut = false
    private var lastExport: UInt64?

    init(web: YouTubeWebAccessing) {
        self.web = web
    }

    /// Tell the session this shell owns a web view and wants the managed `yt-dlp`.
    func start(managedYtDlp: Bool = true) {
        _ = dispatch?(.youtubeAccess(action: .configure(webView: true, managedYtDlp: managedYtDlp)))
        // Restore the permission synchronously, including for launch-time opens.
        // Only the resolver can ask for the current credentials, outside Private.
        if web.playbackAuthorized {
            web.prewarmStore()
            _ = dispatch?(.youtubeAccess(action: .account(connected: true)))
        }
    }

    func connectForPlayback() {
        identity &+= 1
        signedOut = false
        web.playbackAuthorized = true
        _ = dispatch?(.youtubeAccess(action: .account(connected: true)))
    }

    func handle(_ event: YoutubeAccessEvent) {
        switch event {
        case .mintPoToken(let videoId):
            web.mintPoToken(videoId: videoId) { [weak self] token in
                guard let self else { return }
                if let token {
                    _ = self.dispatch?(.youtubeAccess(action: .poToken(
                        videoId: videoId,
                        visitorData: token.visitorData,
                        contentToken: token.contentToken,
                        sessionToken: token.sessionToken,
                        lifetimeSeconds: Self.poTokenLifetimeSeconds
                    )))
                } else {
                    _ = self.dispatch?(.youtubeAccess(action: .poTokenUnavailable(videoId: videoId)))
                }
            }
        case .accountCookies(let generation):
            guard web.playbackAuthorized, !signedOut else {
                _ = dispatch?(.youtubeAccess(action: .account(connected: false)))
                return
            }
            lastExport = generation
            readAccount(generation: generation, request: identity, retryEmpty: true)
        case .exportCookies:
            guard !signedOut else {
                _ = dispatch?(.youtubeAccess(action: .cookies(cookies: [])))
                return
            }
            let request = identity
            web.exportCookies { [weak self] cookies in
                guard let self, request == self.identity else { return }
                _ = self.dispatch?(.youtubeAccess(action: .cookies(
                    cookies: YouTubeCookies.isSignedIn(cookies) ? cookies : []
                )))
            }
        case .cookiesRotated(let cookies):
            guard !signedOut else { return }
            web.store(cookies: cookies) {}
        }
    }

    private func readAccount(generation: UInt64, request: UInt64, retryEmpty: Bool) {
        web.exportCookies { [weak self] cookies in
            guard let self, request == self.identity, generation == self.lastExport,
                  self.web.playbackAuthorized else { return }
            let connected = YouTubeCookies.isSignedIn(cookies)
            // A cold WebKit store may return an empty snapshot. Never revoke
            // consent as a side effect of trying to open a video.
            if !connected && retryEmpty {
                self.readAccount(generation: generation, request: request, retryEmpty: false)
                return
            }
            self.lastExport = nil
            _ = self.dispatch?(.youtubeAccess(action: .accountCookies(
                generation: generation, cookies: connected ? cookies : []
            )))
        }
    }

    /// A failure-card login grants recovery only. The explicit Settings
    /// action connects a new sign-in. A pre-existing one keeps its grant.
    func signIn(forPlayback: Bool = false, completion: @escaping (Bool) -> Void) {
        let request = identity
        checkSignedIn { [weak self] alreadySignedIn in
            guard let self, request == self.identity else { return completion(false) }
            if alreadySignedIn {
                self.onSignedInChanged?(true)
                completion(true)
                return
            }
            // An expired sign-in may have left its channel and its lists. They go
            // before the window opens: the new cookies are in the store long before
            // it closes, and the player may not live to see that.
            self.forgetChannel { [weak self] in
                guard let self, request == self.identity else { return completion(false) }
                self.onAccountReplaced?()
                self.web.presentSignIn { [weak self] signedIn in
                    guard let self, request == self.identity else { return completion(false) }
                    guard signedIn else {
                        self.onSignedInChanged?(false)
                        return completion(false)
                    }
                    self.forgetChannel { [weak self] in
                        guard let self, request == self.identity else { return completion(false) }
                        self.signedOut = false
                        self.onAccountReplaced?()
                        if forPlayback { self.connectForPlayback() }
                        self.onSignedInChanged?(true)
                        completion(true)
                    }
                }
            }
        }
    }

    /// What an earlier request still learns is not kept from here on.
    private func forgetChannel(completion: @escaping () -> Void) {
        signIns &+= 1
        web.store(accountChannel: nil, completion: completion)
    }

    func signOut(completion: @escaping () -> Void) {
        identity &+= 1
        signedOut = true
        web.playbackAuthorized = false
        onAccountReplaced?()
        _ = dispatch?(.youtubeAccess(action: .account(connected: false)))
        web.signOut { [weak self] in
            self?.onSignedInChanged?(false)
            completion()
        }
    }

    /// The account for the YouTube page: only one connected for playback, and
    /// empty otherwise. The second value keeps cookies YouTube rotated, unless
    /// the account was changed or signed out meanwhile.
    func browseCookies(_ completion: @escaping ([WebCookie], @escaping ([WebCookie]) -> Void) -> Void) {
        browseCookies(retryEmpty: true, completion)
    }

    private func browseCookies(retryEmpty: Bool,
                               _ completion: @escaping ([WebCookie], @escaping ([WebCookie]) -> Void) -> Void) {
        guard web.playbackAuthorized, !signedOut, !isPrivate() else { return completion([]) { _ in } }
        let request = identity
        web.exportCookies { [weak self] cookies in
            guard let self, request == self.identity, !self.isPrivate() else { return completion([]) { _ in } }
            guard YouTubeCookies.isSignedIn(cookies) else {
                // A cold WebKit store may return an empty snapshot.
                if retryEmpty { self.browseCookies(retryEmpty: false, completion) } else { completion([]) { _ in } }
                return
            }
            completion(cookies) { [weak self] rotated in
                guard let self, request == self.identity, !self.signedOut, !self.isPrivate() else { return }
                self.web.store(cookies: rotated) {}
            }
        }
    }

    /// The channel kept with that account, for the lists of the page. The second
    /// value keeps the one YouTube named, unless the account was changed or
    /// signed out meanwhile.
    func browseChannel(_ completion: @escaping (String?, @escaping (String) -> Void) -> Void) {
        guard web.playbackAuthorized, !signedOut, !isPrivate() else { return completion(nil) { _ in } }
        let (request, signIn) = (identity, signIns)
        web.accountChannel { [weak self] channel in
            guard let self, request == self.identity, signIn == self.signIns, !self.isPrivate() else {
                return completion(nil) { _ in }
            }
            completion(channel) { [weak self] found in
                guard let self, request == self.identity, signIn == self.signIns,
                      !self.signedOut, !self.isPrivate() else { return }
                self.web.store(accountChannel: found) {}
            }
        }
    }

    /// The page's own Connect button, also for a sign-in made for recovery only.
    func connectForBrowsing(completion: @escaping (Bool) -> Void) {
        signIn(forPlayback: true) { [weak self] signedIn in
            if let self, signedIn, !self.web.playbackAuthorized { self.connectForPlayback() }
            completion(signedIn)
        }
    }

    func checkSignedIn(completion: @escaping (Bool) -> Void) {
        web.exportCookies { cookies in completion(YouTubeCookies.isSignedIn(cookies)) }
    }
}

/// Settings → Integration → YouTube: whether the player's own sign-in exists,
/// and the Sign in / Sign out actions.
final class YouTubeAccountModel {
    enum State: Equatable {
        case checking, signedOut, signingIn, signedIn
    }

    private(set) var state: State = .checking
    var onChange: ((State) -> Void)?
    private let access: YouTubeAccessController

    init(access: YouTubeAccessController) {
        self.access = access
    }

    var statusText: String {
        switch state {
        case .checking: return "Checking…"
        case .signedOut: return "Not signed in"
        case .signingIn: return "Signing in…"
        case .signedIn: return canConnect ? "Recovery only" : "Signed in"
        }
    }

    var canSignIn: Bool { state == .signedOut }
    var canSignOut: Bool { state == .signedIn }
    var canConnect: Bool { state == .signedIn && !access.web.playbackAuthorized }

    func connect() {
        guard canConnect else { return }
        access.connectForPlayback()
        onChange?(state)
    }

    func refresh() {
        set(.checking)
        access.checkSignedIn { [weak self] signedIn in self?.set(signedIn ? .signedIn : .signedOut) }
    }

    func signIn() {
        guard canSignIn else { return }
        set(.signingIn)
        access.signIn(forPlayback: true) { [weak self] signedIn in
            self?.set(signedIn ? .signedIn : .signedOut)
        }
    }

    func signOut() {
        guard canSignOut else { return }
        access.signOut { [weak self] in self?.set(.signedOut) }
    }

    private func set(_ next: State) {
        state = next
        onChange?(next)
    }
}
