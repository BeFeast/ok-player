import AppKit

/// A single window owns the library. Loading a page and replacing playback
/// are separate actions, including when the original playlist changes online.
@MainActor
final class SavedPlaylistController {
    nonisolated init() {}

    private weak var app: PlayerApp?
    private var store: SavedPlaylistStore?
    private var model: SavedPlaylistsModel? { app?.browser.chrome.saved }
    private var presented = false
    private var profile: String?
    /// A film goes on under a new content policy. It still ends with the account and in a private session.
    private var keepsFilm = false
    /// The profile is gone only until the server answers the new content policy.
    private var awaitsPolicy = false
    /// The last policy that the session was told of. It holds the titles of Play Next until the library
    /// has looked at them, so it must not be told once more after that.
    private var toldPolicy = 0
    private var toldEnds = 0
    private var preview: Task<Void, Never>?
    private var action: Task<Void, Never>?
    weak var saveSheet: NSWindow?

    func connect(_ app: PlayerApp, directory: URL) {
        self.app = app
        store = SavedPlaylistStore(configDirectory: directory)
        // A routine refresh must not revoke a saved edition while a local
        // song is playing earlier in the same queue.
        app.jellyfinLibrary.hasPlaylistStreams = { [weak app] in
            app?.upNext.currentPlaylist?.items.contains { $0.source.isJellyfinStream } == true
        }
        let chrome = app.browser.chrome
        chrome.saveQueue = { [weak self] in MainActor.assumeIsolated { self?.beginSave() } }
        let model = chrome.saved
        model.openFile = { [weak chrome] in chrome?.openPlaylist() }
        model.reload = { [weak self] in
            self?.askAgain()
            self?.load()
        }
        model.details = { [weak self] in self?.showDetails($0) }
        model.play = { [weak self] playlist, index in
            self?.run { [weak self] _ in try await self?.app?.playSavedPlaylist(playlist, at: index) }
        }
        model.replace = { [weak self] playlist in
            self?.run { [weak self] store in
                guard let self, let app = self.app else { return }
                let queue = try await app.captureSavedPlaylistQueue()
                try Task.checkCancellation()
                guard self.model?.selection == playlist else { return }
                try await store.replaceSnapshot(id: playlist.id, entries: queue.entries)
                try await self.refresh(store)
            }
        }
        model.remove = { [weak self] playlist in
            self?.run { [weak self] store in
                try await store.remove(id: playlist.id)
                try await self?.refresh(store)
            }
        }
        model.add = { [weak self] page, playlist in self?.add(page, to: playlist) }
        app.upNext.panel.onSaveToLibrary = chrome.saveQueue
        syncScope()
    }

    func syncScope() {
        guard let app, let model else { return }
        let guest = app.client?.store.privateSession ?? true
        let library = app.jellyfinLibrary
        let active = guest || library.applyingVisibility || library.user == nil ? nil : library.playlistProfile
        let stays = !guest && library.user != nil
        // Once another title plays, the row of that film goes with the next policy of the viewer.
        let anew = (library.applyingVisibility || library.payingPolicy) && toldPolicy != library.policyTurn
        if anew { toldPolicy = library.policyTurn }
        // Also in a private session, which has no profile.
        let left = library.accountEnds != toldEnds
        toldEnds = library.accountEnds
        let entersPrivate = guest && !model.isPrivate
        let revokes = left || (profile != nil && profile != active) || (keepsFilm && !stays)
            || (anew && library.user != nil && guest == model.isPrivate)
        if revokes { keepsFilm = stays }
        // The films from before a private session wait for an account of their own there.
        let ofPrivate = entersPrivate || (left && guest && library.detachesInPrivate)
        let change: LibraryChange = ofPrivate ? .privateSession : left ? .signedOut : .policy
        if revokes, let queue = app.upNext.libraryChanged(change,
                                                          onStop: app.navigation.clear) {
            app.client?.store.replace(playlist: queue)
            app.playlist.state = queue
            app.browser.chrome.playlist = queue
        }
        let guestQueue = library.musicTrack == nil && app.client?.store.playlist.guest == true
        let canSave = !guest && !guestQueue && (app.client?.store.playlist.items.isEmpty == false
            || library.musicTrack != nil)
        if canSave != (model.save != nil) {
            if canSave { model.save = { [weak self] in self?.beginSave() } }
            else { model.save = nil }
        }
        app.upNext.panel.librarySavingAllowed = !guest && !guestQueue
        let isBack = awaitsPolicy && stays && active != nil
        awaitsPolicy = stays && active == nil && (awaitsPolicy || profile != nil)
        guard guest != model.isPrivate || active != profile else { return }
        profile = active
        if isBack {
            // The same account, and nobody touched the player: only what is listed changes.
            if presented { load() }
            return
        }
        action?.cancel()
        preview?.cancel()
        if let saveSheet { saveSheet.sheetParent?.endSheet(saveSheet, returnCode: .cancel) }
        model.clear()
        model.isPrivate = guest
        if presented && !guest { load() }
    }

    func present() {
        syncScope()
        presented = true
        askAgain()
        load()
    }

    /// Playlists with Jellyfin titles come back with the policy that the server still has to answer.
    private func askAgain() {
        if app?.jellyfinLibrary.policyOwed == true { app?.jellyfinLibrary.revisitHome() }
    }

    func leave() {
        guard presented else { return }
        presented = false
        preview?.cancel()
        model?.loadingPreview = false
    }

    /// Never expose a partial copy with different track indices, or even its
    /// title, to a different signed-in profile.
    static func visible(_ playlists: [SavedPlaylist], profile: String?) -> [SavedPlaylist] {
        playlists.filter { playlist in
            guard case .snapshot(let entries) = playlist.content else { return true }
            return entries.allSatisfy { entry in
                guard case .jellyfin(let owner, _, _) = entry.source else { return true }
                return owner == profile
            }
        }
    }

    private func refresh(_ store: SavedPlaylistStore) async throws {
        let playlists = try await store.load()
        try Task.checkCancellation()
        guard let model, !model.isPrivate else { return }
        model.playlists = Self.visible(playlists, profile: profile)
        if presented { showDetails(model.selection) }
        if model.playlists.count < playlists.count, let problem = app?.jellyfinLibrary.policyProblem { model.problem = problem }
    }

    private func load() {
        run { [weak self] store in try await self?.refresh(store) }
    }

    private func run(_ operation: @escaping @MainActor (SavedPlaylistStore) async throws -> Void) {
        guard let store, let model, !model.busy, !model.isPrivate,
              app?.client?.store.privateSession == false else { return }
        model.problem = nil
        model.busy = true
        action = Task { [weak self, weak model] in
            defer { if !Task.isCancelled { model?.busy = false } }
            do {
                try Task.checkCancellation()
                try await operation(store)
            } catch {
                guard !Task.isCancelled, let self, let model, !model.isPrivate else { return }
                if presented { model.problem = error.localizedDescription }
                else { app?.statusLayer.show(toast: error.localizedDescription) }
            }
        }
    }

    private func showDetails(_ playlist: SavedPlaylist?) {
        preview?.cancel()
        guard let model else { return }
        model.problem = nil
        model.loadingPreview = false
        guard presented, !model.isPrivate, let playlist, case .original(let url) = playlist.content else { return }
        model.loadingPreview = true
        preview = Task { [weak model] in
            do {
                let entries = try await SavedPlaylistStore.previewOriginal(url: url)
                try Task.checkCancellation()
                model?.setPreview(entries, for: playlist)
            } catch {
                guard !Task.isCancelled, let model, model.selection == playlist else { return }
                model.loadingPreview = false
                model.problem = error.localizedDescription
            }
        }
    }

    private func add(_ page: JellyfinDirectory, to playlist: SavedPlaylist?) {
        guard !page.picked.isEmpty, model?.busy == false else { return }
        if let playlist { return add(page, name: playlist.label) { try await $0.append(id: playlist.id, entries: $1) } }
        guard let window = app?.window, window.attachedSheet == nil,
              app?.client?.store.privateSession == false else { return }
        let alert = NSAlert()
        alert.messageText = "New Playlist"
        alert.informativeText = page.picked.count == 1 ? "Add 1 video. The file stays where it is."
            : "Add \(page.picked.count) videos. The files stay where they are."
        let field = Self.nameField(page.node.title)
        alert.accessoryView = field
        alert.addButton(withTitle: "Create")
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\u{1b}"
        alert.window.initialFirstResponder = field
        saveSheet = alert.window
        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self else { return }
            saveSheet = nil
            guard response == .alertFirstButtonReturn else { return }
            let label = field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            add(page, name: label) { _ = try await $0.saveSnapshot(label: label, entries: $1) }
        }
    }

    private func add(_ page: JellyfinDirectory, name: String,
                     save: @escaping @MainActor (SavedPlaylistStore, [SavedPlaylistEntry]) async throws -> Void) {
        let videos = page.pickedVideos
        let picked = Set(page.picked.keys)
        run { [weak self] store in
            guard let self, let app else { return }
            guard !videos.isEmpty else { throw SavedPlaylistQueue.Failure.severalVersions }
            let reply = try await app.jellyfinLibrary.playlistRequest([
                "action": "captureplaylist", "streams": [String](), "videos": videos.map(\.id),
            ])
            try Task.checkCancellation()
            guard let entries = reply.playlistEntries else { throw SavedPlaylistQueue.Failure.jellyfin }
            guard !entries.isEmpty else { throw SavedPlaylistQueue.Failure.severalVersions }
            try await save(store, entries)
            // The account or Private Session may have changed during the write.
            try Task.checkCancellation()
            // A choice made meanwhile is the viewer's next one.
            if Set(page.picked.keys) == picked { page.stopPicking() }
            let left = picked.count - entries.count
            app.statusLayer.show(toast: "Added \(entries.count == 1 ? "1 video" : "\(entries.count) videos") to “\(name)”"
                + (left > 0 ? ". \(left) skipped: no single playable file" : ""))
            try await refresh(store)
        }
    }

    private static func nameField(_ name: String) -> NSTextField {
        let field = NSTextField(string: name)
        field.frame = NSRect(x: 0, y: 0, width: 340, height: 25)
        field.placeholderString = "Playlist name"
        field.setAccessibilityLabel("Playlist name")
        return field
    }

    private func beginSave() {
        guard let app, app.window?.attachedSheet == nil else { return }
        run { [weak self, weak app] _ in
            guard let app else { return }
            let queue = try await app.captureSavedPlaylistQueue()
            try Task.checkCancellation()
            self?.chooseSave(queue)
        }
    }

    private func chooseSave(_ queue: SavedPlaylistQueue) {
        guard let app, let window = app.window, window.attachedSheet == nil,
              app.client?.store.privateSession == false else { return }
        let alert = NSAlert()
        alert.messageText = "Save to Playlists"
        alert.informativeText = queue.originalURL == nil
            ? "Save the current order of Up Next. Media files stay where they are."
            : "The original link follows changes on YouTube. A copy keeps the current order of Up Next."
        let field = Self.nameField(queue.suggestedName)
        alert.accessoryView = field
        alert.addButton(withTitle: "Save Queue Copy")
        if queue.originalURL != nil { alert.addButton(withTitle: "Save Original Link") }
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\u{1b}"
        alert.window.initialFirstResponder = field
        saveSheet = alert.window
        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self else { return }
            saveSheet = nil
            let url: String?
            if response == .alertFirstButtonReturn { url = nil }
            else if response == .alertSecondButtonReturn, let original = queue.originalURL { url = original }
            else { return }
            let label = field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            run { [weak self] store in
                if let url { _ = try await store.saveOriginal(label: label, url: url) }
                else { _ = try await store.saveSnapshot(label: label, entries: queue.entries) }
                try Task.checkCancellation()
                self?.app?.statusLayer.show(toast: "Saved to Playlists")
                try await self?.refresh(store)
            }
        }
    }
}
