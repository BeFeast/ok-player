import Foundation

/// Moves cookies between the player-owned sign-in store (`HTTPCookie`) and the
/// session's `WebCookie` documents (#1117). Only YouTube and Google account
/// cookies ever leave the store; the core filters again before it writes the
/// temporary cookies file for `yt-dlp`.
enum YouTubeCookies {
    static let accountDomains = ["youtube.com", "google.com"]

    /// Cookies whose presence on youtube.com means a signed-in Google account.
    static let signedInNames: Set<String> = ["SAPISID", "__Secure-3PAPISID", "LOGIN_INFO"]

    static func isAccountDomain(_ domain: String) -> Bool {
        var host = domain.lowercased()
        while host.hasPrefix(".") { host.removeFirst() }
        while host.hasSuffix(".") { host.removeLast() }
        return accountDomains.contains { host == $0 || host.hasSuffix("." + $0) }
    }

    static func webCookie(_ cookie: HTTPCookie) -> WebCookie {
        WebCookie(
            name: cookie.name,
            value: cookie.value,
            domain: cookie.domain,
            path: cookie.path.isEmpty ? "/" : cookie.path,
            secure: cookie.isSecure,
            httpOnly: cookie.isHTTPOnly,
            expires: cookie.expiresDate.map { Int64($0.timeIntervalSince1970) }
        )
    }

    /// The account cookies of `cookies`, as the session reads them.
    static func export(_ cookies: [HTTPCookie]) -> [WebCookie] {
        cookies.filter { isAccountDomain($0.domain) }.map(webCookie)
    }

    /// A store cookie for a rotated `cookie`, or `nil` for one outside the
    /// account domains or one `HTTPCookie` refuses.
    static func httpCookie(_ cookie: WebCookie) -> HTTPCookie? {
        guard isAccountDomain(cookie.domain) else { return nil }
        var properties: [HTTPCookiePropertyKey: Any] = [
            .name: cookie.name,
            .value: cookie.value,
            .domain: cookie.domain,
            .path: cookie.path.isEmpty ? "/" : cookie.path,
        ]
        if cookie.secure { properties[.secure] = "TRUE" }
        if let expires = cookie.expires {
            properties[.expires] = Date(timeIntervalSince1970: TimeInterval(expires))
        } else {
            properties[.discard] = "TRUE"
        }
        if cookie.httpOnly { properties[HTTPCookiePropertyKey("HttpOnly")] = "TRUE" }
        return HTTPCookie(properties: properties)
    }

    /// True when `cookies` carry a signed-in YouTube session.
    static func isSignedIn(_ cookies: [WebCookie]) -> Bool {
        let now = Int64(Date().timeIntervalSince1970)
        return cookies.contains { cookie in
            let host = cookie.domain.lowercased()
            return signedInNames.contains(cookie.name) && !cookie.value.isEmpty && cookie.secure
                && (cookie.expires.map { $0 > now } ?? true)
                && (host == "youtube.com" || host.hasSuffix(".youtube.com"))
        }
    }
}
