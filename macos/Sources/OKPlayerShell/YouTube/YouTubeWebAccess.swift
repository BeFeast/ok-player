import AppKit
import WebKit

/// A PO token minted by YouTube's own web client.
struct MintedPoToken: Equatable {
    var visitorData: String?
    var contentToken: String
    var sessionToken: String?
}

/// What the YouTube access controller needs from a web view (#1117). The real
/// one is `YouTubeWebAccess`; tests pass a fake.
protocol YouTubeWebAccessing: AnyObject {
    /// Consent belongs to this app-owned store and ends with sign-out.
    var playbackAuthorized: Bool { get set }
    /// Mint a PO token for `videoId` in a guest web view (no account, nothing kept).
    func mintPoToken(videoId: String, completion: @escaping (MintedPoToken?) -> Void)
    /// The sign-in store's account cookies.
    func exportCookies(completion: @escaping ([WebCookie]) -> Void)
    /// Write rotated cookies back to the sign-in store.
    func store(cookies: [WebCookie], completion: @escaping () -> Void)
    /// The channel kept with the sign-in, if YouTube has said which one it is.
    func accountChannel(completion: @escaping (String?) -> Void)
    /// Keep it in one step, or forget the one of an earlier sign-in.
    func store(accountChannel: String?, completion: @escaping () -> Void)
    /// Show the sign-in window; `true` once a YouTube session exists.
    func presentSignIn(completion: @escaping (Bool) -> Void)
    /// Clear the sign-in store.
    func signOut(completion: @escaping () -> Void)
    /// Pre-instantiate the isolated WebKit data store without reading cookies.
    func prewarmStore()
}

extension YouTubeWebAccessing {
    func prewarmStore() {}
    func accountChannel(completion: @escaping (String?) -> Void) { completion(nil) }
    func store(accountChannel: String?, completion: @escaping () -> Void) { completion() }
}

/// The player's own web views for YouTube (#1117).
///
/// The sign-in lives in a persistent `WKWebsiteDataStore` of its own, never the
/// default store, so it never touches Safari's or any other browser's data. PO
/// tokens are minted in a non-persistent store: a guest session that disappears
/// with the web view.
final class YouTubeWebAccess: NSObject, YouTubeWebAccessing {
    static let storeIdentifierKey = "YouTubeSignInStoreIdentifier"
    /// Google refuses sign-in in web views it does not recognise as a browser;
    /// the views present themselves as Safari on macOS.
    static let safariUserAgent =
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15"
    static let signInURL = URL(string:
        "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2F")!

    private static let playbackStoreKey = "YouTubePlaybackAuthorizedStore"

    var playbackAuthorized: Bool {
        get {
            guard let approved = defaults.string(forKey: Self.playbackStoreKey) else { return false }
            return approved == defaults.string(forKey: Self.storeIdentifierKey)
        }
        set {
            if newValue {
                defaults.set(storeIdentifier.uuidString, forKey: Self.playbackStoreKey)
            } else {
                defaults.removeObject(forKey: Self.playbackStoreKey)
            }
        }
    }

    private let defaults: UserDefaults
    private var minters: [PoTokenMinter] = []
    private var signInWindow: YouTubeSignInWindow?
    /// The newest write of the channel. A removal that began before it ends.
    private var channelWrite: UInt64 = 0

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        super.init()
    }

    /// The sign-in store's identifier, created once and remembered.
    var storeIdentifier: UUID {
        if let text = defaults.string(forKey: Self.storeIdentifierKey), let id = UUID(uuidString: text) {
            return id
        }
        let id = UUID()
        defaults.set(id.uuidString, forKey: Self.storeIdentifierKey)
        return id
    }

    private(set) lazy var signInStore = WKWebsiteDataStore(forIdentifier: storeIdentifier)

    func prewarmStore() {
        _ = signInStore
    }

    func mintPoToken(videoId: String, completion: @escaping (MintedPoToken?) -> Void) {
        let minter = PoTokenMinter(videoId: videoId)
        minters.append(minter)
        minter.start { [weak self, weak minter] token in
            self?.minters.removeAll { $0 === minter }
            completion(token)
        }
    }

    func exportCookies(completion: @escaping ([WebCookie]) -> Void) {
        signInStore.httpCookieStore.getAllCookies { cookies in
            completion(YouTubeCookies.export(cookies))
        }
    }

    func store(cookies: [WebCookie], completion: @escaping () -> Void) {
        let store = signInStore.httpCookieStore
        let group = DispatchGroup()
        for cookie in cookies.compactMap(YouTubeCookies.httpCookie) {
            group.enter()
            store.setCookie(cookie) { group.leave() }
        }
        group.notify(queue: .main, execute: completion)
    }

    func accountChannel(completion: @escaping (String?) -> Void) {
        let store = signInStore.httpCookieStore
        store.getAllCookies { cookies in
            guard cookies.isEmpty else {
                completion(cookies.first(where: YouTubeCookies.isChannel)?.value)
                return
            }
            // A cold WebKit store may return an empty snapshot.
            store.getAllCookies { completion($0.first(where: YouTubeCookies.isChannel)?.value) }
        }
    }

    func store(accountChannel: String?, completion: @escaping () -> Void) {
        channelWrite &+= 1
        let write = channelWrite
        let store = signInStore.httpCookieStore
        // It has one name and one host, so the new one takes the place of the old
        // one in a single step. The caller has just checked the session: a private
        // one cannot begin between that and this, or find half of it done.
        if let cookie = accountChannel.flatMap(YouTubeCookies.channelCookie) {
            store.setCookie(cookie) { completion() }
            return
        }
        store.getAllCookies { [weak self] cookies in
            // A newer one has taken its place meanwhile.
            guard let self, write == self.channelWrite else { return completion() }
            let group = DispatchGroup()
            for old in cookies.filter(YouTubeCookies.isChannel) {
                group.enter()
                store.delete(old) { group.leave() }
            }
            group.notify(queue: .main) { completion() }
        }
    }

    func presentSignIn(completion: @escaping (Bool) -> Void) {
        if let open = signInWindow {
            open.window.makeKeyAndOrderFront(nil)
            return
        }
        let window = YouTubeSignInWindow(store: signInStore) { [weak self] signedIn in
            self?.signInWindow = nil
            completion(signedIn)
        }
        signInWindow = window
        window.show()
    }

    func signOut(completion: @escaping () -> Void) {
        channelWrite &+= 1
        signInStore.removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast,
                               completionHandler: completion)
    }
}

/// One guest web view that loads youtube.com and asks YouTube's own web client
/// (its BotGuard-backed `WebPoClient`, the same one yt-dlp's browser-based PO
/// token providers use) for a token bound to the video, and one bound to the
/// guest session's visitor data.
final class PoTokenMinter: NSObject, WKNavigationDelegate {
    static let timeout: TimeInterval = 40
    static let pageURL = URL(string: "https://www.youtube.com/?themeRefresh=1")!
    /// Runs in the page's own world. `videoId` is the only argument.
    static let mintScript = """
        const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
        const find = () => { try { return window.top['havuokmhhs-0']?.bevasrs?.wpc; } catch (e) { return undefined; } };
        let wpc = find();
        for (let i = 0; i < 20 && !wpc; i++) { await sleep(1000); wpc = find(); }
        if (!wpc) { return null; }
        const client = await wpc();
        const mint = async (binding) => {
            for (let i = 0; i < 10; i++) {
                try { return await client.mws({ c: binding, mc: false, me: false }); }
                catch (e) { if (String(e).includes('SDF:notready')) { await sleep(1000); continue; } throw e; }
            }
            return null;
        };
        const cfg = window.ytcfg;
        const visitor = (cfg && typeof cfg.get === 'function' && cfg.get('VISITOR_DATA')) || null;
        const content = await mint(videoId);
        if (!content) { return null; }
        const session = visitor ? await mint(visitor) : null;
        return { visitor: visitor, content: content, session: session };
        """

    private let videoId: String
    private let webView: WKWebView
    private var completion: ((MintedPoToken?) -> Void)?

    init(videoId: String) {
        self.videoId = videoId
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 1024, height: 768), configuration: configuration)
        webView.customUserAgent = YouTubeWebAccess.safariUserAgent
        super.init()
        webView.navigationDelegate = self
    }

    func start(completion: @escaping (MintedPoToken?) -> Void) {
        self.completion = completion
        webView.load(URLRequest(url: Self.pageURL))
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.timeout) { [weak self] in self?.finish(nil) }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        webView.callAsyncJavaScript(Self.mintScript, arguments: ["videoId": videoId], in: nil, in: .page) {
            [weak self] result in
            guard case .success(let value) = result, let fields = value as? [String: Any],
                  let content = fields["content"] as? String, !content.isEmpty else {
                self?.finish(nil)
                return
            }
            self?.finish(MintedPoToken(visitorData: fields["visitor"] as? String, contentToken: content,
                                       sessionToken: fields["session"] as? String))
        }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        finish(nil)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        finish(nil)
    }

    private func finish(_ token: MintedPoToken?) {
        guard let completion else { return }
        self.completion = nil
        webView.stopLoading()
        webView.navigationDelegate = nil
        completion(token)
    }
}

/// The visible "Sign in to YouTube" window. Once YouTube shows a signed-in
/// session, it leaves YouTube's pages for robots.txt, as yt-dlp's cookie guide
/// advises, so no open YouTube page goes on rotating the session's cookies,
/// and closes.
final class YouTubeSignInWindow: NSObject, WKNavigationDelegate, NSWindowDelegate {
    static let parkingURL = URL(string: "https://www.youtube.com/robots.txt")!

    let window: NSWindow
    let webView: WKWebView
    private let store: WKWebsiteDataStore
    private var completion: ((Bool) -> Void)?
    private var parking = false

    init(store: WKWebsiteDataStore, completion: @escaping (Bool) -> Void) {
        self.store = store
        self.completion = completion
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = store
        webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 480, height: 680), configuration: configuration)
        webView.customUserAgent = YouTubeWebAccess.safariUserAgent
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 480, height: 680),
                          styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        window.title = "Sign in to YouTube"
        window.isReleasedWhenClosed = false
        let root = NSView()
        window.contentView = root
        let separator = NSBox()
        separator.boxType = .separator
        let notice = NSTextField(wrappingLabelWithString:
            "Sign In for Playback in Settings connects your account for videos. Signing in from a playback error allows recovery only. Private sessions stay signed out. YouTube may restrict accounts used with third-party tools. YouTube Watch History will not sync.")
        notice.font = .systemFont(ofSize: 12)
        notice.textColor = .secondaryLabelColor
        notice.alignment = .center
        for view in [webView, separator, notice] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(view)
        }
        NSLayoutConstraint.activate([
            webView.topAnchor.constraint(equalTo: root.topAnchor),
            webView.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            webView.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            webView.bottomAnchor.constraint(equalTo: separator.topAnchor),
            separator.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            notice.topAnchor.constraint(equalTo: separator.bottomAnchor, constant: 10),
            notice.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 16),
            notice.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -16),
            notice.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -10),
        ])
        super.init()
        window.contentMinSize = NSSize(width: 390, height: 480)
        webView.navigationDelegate = self
        window.delegate = self
    }

    func show() {
        webView.load(URLRequest(url: YouTubeWebAccess.signInURL))
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let url = webView.url, url.scheme == "https", let host = url.host?.lowercased(),
              host == "youtube.com" || host.hasSuffix(".youtube.com") else { return }
        if parking {
            if url.path == Self.parkingURL.path { finish(true) }
            return
        }
        signedIn { [weak self] signedIn in
            guard let self, signedIn, !self.parking else { return }
            self.parking = true
            self.webView.load(URLRequest(url: Self.parkingURL))
        }
    }

    func windowWillClose(_ notification: Notification) {
        signedIn { [weak self] signedIn in self?.finish(signedIn) }
    }

    private func signedIn(_ completion: @escaping (Bool) -> Void) {
        store.httpCookieStore.getAllCookies { cookies in
            completion(YouTubeCookies.isSignedIn(YouTubeCookies.export(cookies)))
        }
    }

    private func finish(_ signedIn: Bool) {
        guard let completion else { return }
        self.completion = nil
        webView.navigationDelegate = nil
        window.delegate = nil
        window.close()
        completion(signedIn)
    }
}
