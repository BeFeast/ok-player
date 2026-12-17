import Foundation

// The `youtube_access` documents (#1117), mirroring
// rust/crates/okp-session/src/youtube_access.rs. The golden documents in
// rust/crates/okp-session/fixtures/youtube_access pin the shape on both sides.

/// One cookie of the player's own sign-in web view store.
struct WebCookie: Codable, Equatable {
    var name: String
    var value: String
    /// As the store reports it: a leading `.` covers subdomains.
    var domain: String
    var path: String
    var secure: Bool
    var httpOnly: Bool
    /// Unix seconds; `nil` for a session cookie.
    var expires: Int64?
}

/// What the shell tells the session.
enum YoutubeAccessAction: Codable, Equatable {
    /// This shell owns a web view (PO tokens, sign-in), and the session keeps
    /// its own `yt-dlp` copy.
    case configure(webView: Bool, managedYtDlp: Bool)
    /// The app owns a sign-in authorized for ordinary playback.
    case account(connected: Bool)
    case accountCookies(generation: UInt64, cookies: [WebCookie])
    /// The token minted after `YoutubeAccessEvent.mintPoToken`.
    case poToken(videoId: String, visitorData: String?, contentToken: String, sessionToken: String?,
                 lifetimeSeconds: UInt64)
    /// No token could be minted for `videoId`.
    case poTokenUnavailable(videoId: String)
    /// The sign-in store's account cookies; empty when not signed in.
    case cookies(cookies: [WebCookie])
}

/// What the session asks of the shell.
enum YoutubeAccessEvent: Codable, Equatable {
    case mintPoToken(videoId: String)
    case accountCookies(generation: UInt64)
    case exportCookies
    /// YouTube rotated these sign-in cookies during a resolve: keep them.
    case cookiesRotated(cookies: [WebCookie])
}
