import AppKit
import SwiftUI

/// A preconfigured HTTPS origin, private IPv4 address and public server ID.
/// Only the core decides whether to use the route and verifies it before login.
enum JellyfinLANRoute {
    static func load(from directory: URL) -> [String: String]? {
        let file = directory.appendingPathComponent("jellyfin-lan.json")
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: file.path),
              attributes[.type] as? FileAttributeType == .typeRegular,
              let size = attributes[.size] as? NSNumber, size.intValue <= 2048,
              let data = try? Data(contentsOf: file),
              let route = try? JSONDecoder().decode([String: String].self, from: data),
              Set(route.keys) == ["server", "ip", "id"] else { return nil }
        return route
    }
}

enum JellyfinPrivateLibraries {
    /// A local, read-only list of view IDs. The core checks the IDs and owns
    /// all filtering. A missing list still enables the core's default rules.
    static func load(from directory: URL) throws -> [String] {
        let file = directory.appendingPathComponent("jellyfin-private-libraries.json")
        let attributes: [FileAttributeKey: Any]
        do {
            attributes = try FileManager.default.attributesOfItem(atPath: file.path)
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile || error.code == .fileNoSuchFile {
            return []
        }
        guard attributes[.type] as? FileAttributeType == .typeRegular else {
            throw CocoaError(.fileReadCorruptFile)
        }
        return try JSONDecoder().decode([String].self, from: Data(contentsOf: file))
    }
}

extension PlayerApp {
    // Restore when the normal profile opens, so Continue and History work
    // without forcing a visit to the Library tab first.
    func configureJellyfinSignIn(directory: URL) {
        // A phone can start a film before Library has ever been shown.
        jellyfinLibrary.libraryVisible = { [weak self] in
            guard let self else { return false }
            return navigation.section == .library && browser.chrome.librarySource == .jellyfin
        }
        jellyfinLibrary.queueChanged = { [weak self] message in
            MainActor.assumeIsolated { self?.statusLayer.show(toast: message, dwell: 6) }
        }
        jellyfinLibrary.playNext = { [weak self] row in self?.queueNext(fromLibrary: row) }
        jellyfinLibrary.stopDirectPlay = { [weak self] in
            // A profile change can follow a new Open before its batch drains.
            if case .snapshot(let current)? = self?.client?.query(.snapshot),
               current.source?.isJellyfinStream == true {
                self?.navigation.clear()
                self?.closeMedia()
            }
        }
        jellyfinLibrary.musicSession.suspendPlayer = { [weak self] in
            guard let client = self?.client else { return .unavailable }
            let snapshot = client.store.snapshot
            guard let source = snapshot.source else {
                // The album is what the viewer wants now, not the film that waits for its server.
                if client.store.playlist.playAsked == true { client.dispatch(.setPaused(paused: true)) }
                return .idle
            }
            switch snapshot.status {
            case .idle, .ended: return .idle
            case .opening: return .unavailable
            case .paused: return .paused
            case .playing:
                switch client.dispatch(.setPaused(paused: true)) {
                case .accepted, .noOp: return .waiting(source)
                default: return .unavailable
                }
            }
        }
        jellyfinLibrary.musicSession.restorePlayer = { [weak self] in
            guard let self, let client else { return }
            closeJellyfinLibrary(keepingSelection: true)
            let snapshot = client.store.snapshot
            if case .accepted = client.dispatch(.setPaused(paused: false)),
               snapshot.status == .paused, let source = snapshot.source {
                jellyfinLibrary.musicSession.primaryWillResume(source)
            }
        }
        jellyfinLibrary.musicSession.bindVolume(to: browser.chrome, snapshot: { [weak self] in
            self?.client?.store.snapshot
        }, dispatch: { [weak self] command in
            guard let client = self?.client, case .accepted = client.dispatch(command) else { return false }
            return true
        })
        jellyfinLibrary.editViewingHistory = { [weak self] action in
            guard let client = self?.client, !client.store.privateSession else {
                return .rejected(reason: .unavailable, message: "History is unavailable.")
            }
            return client.dispatch(.history(action: action))
        }
        guard verification == nil, !smoke, PlayerUpdates.restartedFixture == nil else { return }
        // The sign-in arrives after the launch asked to restore the queue.
        jellyfinLibrary.signInSettled = { [weak self] in
            guard let self, let session = client?.handle else { return }
            jellyfinLibrary.authorizeQueue(session)
        }
        jellyfinLibrary.lanRoute = { JellyfinLANRoute.load(from: directory) }
        jellyfinLibrary.useConfiguredServerIfEmpty()
        jellyfinLibrary.listsVisible = { [weak self] in
            guard let self else { return false }
            return navigation.section == .home || jellyfinLibrary.libraryVisible()
        }
        jellyfinLibrary.followNews()
        jellyfinLibrary.privateLibraries = { try JellyfinPrivateLibraries.load(from: directory) }
        jellyfinLibrary.hintCache = { [weak self] in
            guard let self, verification == nil, !smoke, PlayerUpdates.restartedFixture == nil,
                  client?.store.privateSession == false else { return nil }
            let root = URL(fileURLWithPath: SessionConfig.forApp().cacheDir, isDirectory: true)
            return JellyfinHintCache(directory: root.appendingPathComponent("jellyfin", isDirectory: true))
        }
        guard let client, let id = Bundle.main.bundleIdentifier,
              id == "uk.oklabs.ok-player" || id == SessionConfig.previewID,
              Bundle.main.object(forInfoDictionaryKey: "OKPUpdateSigningMode") as? String == "self-signed",
              FileManager.default.isExecutableFile(atPath: Bundle.main.bundleURL
                .appendingPathComponent("Contents/Helpers/okp-jellyfin-keychain").path) else { return }
        jellyfinLibrary.observePlayback(client.store.snapshot, privateSession: client.store.privateSession)
        jellyfinLibrary.configureSignInStore(JellyfinKeychainStore(directory: directory, bundleID: id))
        jellyfinLibrary.followNetwork()
    }

    @MainActor func attachLibrary(to root: NSView) {
        // EOF can publish its mark while video still fills the window. A
        // retained hosting view does not reliably run SwiftUI onAppear again.
        if browser.chrome.librarySource == .playlists { browser.playlists.present() }
        else if browser.chrome.librarySource == .youtube { browser.chrome.youTube?.shown() }
        else if browser.chrome.local { localCatalog?.refreshHistory() }
        else { jellyfinLibrary.revisitHome() }
        let host = jellyfinHost ?? makeJellyfinHost()
        jellyfinHost = host
        guard host.superview == nil else { return }
        root.addSubview(host, positioned: .below, relativeTo: video)
        NSLayoutConstraint.activate([
            host.topAnchor.constraint(equalTo: root.topAnchor, constant: BrowserToolbar.height),
            host.bottomAnchor.constraint(equalTo: history.welcomeView.superview === root
                ? history.welcomeView.bottomAnchor : root.bottomAnchor),
            host.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: root.trailingAnchor),
        ])
    }

    func detachLibrary(keepingSelection: Bool) {
        guard jellyfinHost?.superview != nil else { return }
        jellyfinHost?.removeFromSuperview()
        jellyfinLibrary.dismiss(keepingSelection: keepingSelection)
        if jellyfinLibrary.user == nil && localCatalog?.loaded != true
            && browser.chrome.youTube?.page == nil { jellyfinHost = nil }
    }

    @MainActor private func makeJellyfinHost() -> NSView {
        guard let localCatalog else { return NSView() }
        let content = LibraryBrowser(library: jellyfinLibrary, catalog: localCatalog, chrome: browser.chrome, close: { [weak self] in
            self?.closeJellyfinLibrary()
        }, play: { [weak self] source, start in
            guard let self, isBrowsingLibrary else { return }
            play(source, resumeFrom: start)
        }, enqueue: { [weak self] in self?.queueNext($0) })
        let host = FirstClickHostingView(rootView: content)
        host.sizingOptions = []
        host.translatesAutoresizingMaskIntoConstraints = false
        return host
    }
}
