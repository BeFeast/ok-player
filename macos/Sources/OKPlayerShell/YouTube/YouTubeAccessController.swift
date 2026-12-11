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
    let web: YouTubeWebAccessing

    init(web: YouTubeWebAccessing) {
        self.web = web
    }

    /// Tell the session this shell owns a web view and wants the managed `yt-dlp`.
    func start(managedYtDlp: Bool = true) {
        _ = dispatch?(.youtubeAccess(action: .configure(webView: true, managedYtDlp: managedYtDlp)))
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
        case .exportCookies:
            web.exportCookies { [weak self] cookies in
                _ = self?.dispatch?(.youtubeAccess(action: .cookies(cookies: cookies)))
            }
        case .cookiesRotated(let cookies):
            web.store(cookies: cookies) {}
        }
    }

    /// Show the sign-in window; `completion(true)` once signed in.
    func signIn(completion: @escaping (Bool) -> Void) {
        web.presentSignIn { [weak self] signedIn in
            self?.onSignedInChanged?(signedIn)
            completion(signedIn)
        }
    }

    func signOut(completion: @escaping () -> Void) {
        web.signOut { [weak self] in
            self?.onSignedInChanged?(false)
            completion()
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
        case .signedIn: return "Signed in"
        }
    }

    var canSignIn: Bool { state == .signedOut }
    var canSignOut: Bool { state == .signedIn }

    func refresh() {
        set(.checking)
        access.checkSignedIn { [weak self] signedIn in self?.set(signedIn ? .signedIn : .signedOut) }
    }

    func signIn() {
        guard canSignIn else { return }
        set(.signingIn)
        access.signIn { [weak self] signedIn in self?.set(signedIn ? .signedIn : .signedOut) }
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
