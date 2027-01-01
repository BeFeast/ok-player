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
    private enum Action {
        case load, edit, add(PlaylistVideoSelection)
    }

    private var action: Task<Void, Never>?
    private var actionKind: Action?
    weak var saveSheet: NSWindow?
    private var pickSheet: (selection: PlaylistVideoSelection, usesJellyfin: Bool)?
    private var versionNotice: String?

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
                if queue.omittedSongs > 0 { app.statusLayer.show(toast: queue.saveNotice, dwell: Toast.sentenceDwell) }
                try await self.refresh(store)
            }
        }
        model.remove = { [weak self] playlist in
            self?.run { [weak self] store in
                try await store.remove(id: playlist.id)
                try await self?.refresh(store)
            }
        }
        model.addVideos = { [weak self] selection, picks, name, playlist in
            self?.add(selection, picks: picks, suggestedName: name, to: playlist)
        }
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
        let needsList = presented || model.localSelection.picking || model.youTubeSelection.picking
        if isBack {
            // The same account, and nobody touched the player: only what is listed changes.
            if needsList { load() }
            return
        }
        cancelAction()
        preview?.cancel()
        if guest || pickSheet?.usesJellyfin != false { closeSaveSheet() }
        if let versionNotice, app.statusLayer.toast.text == versionNotice { app.statusLayer.toast.dismiss() }
        versionNotice = nil
        model.clear()
        model.isPrivate = guest
        if needsList && !guest { load() }
    }

    func youTubeAccountReplaced(_ selection: PlaylistVideoSelection) {
        if pickSheet?.selection === selection { closeSaveSheet() }
        if case .add(let current)? = actionKind, current === selection {
            cancelAction()
            if presented { load() }
        }
    }

    private func closeSaveSheet() {
        if let saveSheet { saveSheet.sheetParent?.endSheet(saveSheet, returnCode: .cancel) }
    }

    private func cancelAction() {
        action?.cancel()
        action = nil
        if case .add? = actionKind {
            app?.statusLayer.show(toast: "Adding videos was interrupted. Check the playlist before trying again.",
                                  dwell: Toast.sentenceDwell)
        }
        actionKind = nil
        model?.busy = false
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
        run(.load) { [weak self] store in try await self?.refresh(store) }
    }

    private func run(_ kind: Action = .edit, _ operation: @escaping @MainActor (SavedPlaylistStore) async throws -> Void) {
        guard let store, let model, !model.isPrivate,
              app?.client?.store.privateSession == false else { return }
        // A name sheet kept across a Jellyfin change can finish while the
        // menu's refreshed list is still loading.
        if case .add = kind, case .load? = actionKind { cancelAction() }
        guard !model.busy else { return }
        model.problem = nil
        model.busy = true
        actionKind = kind
        action = Task { [weak self, weak model] in
            defer {
                if !Task.isCancelled {
                    self?.action = nil
                    self?.actionKind = nil
                    model?.busy = false
                }
            }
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

    private func add(_ selection: PlaylistVideoSelection, picks: [PlaylistVideoPick],
                     suggestedName: String, to playlist: SavedPlaylist?) {
        guard !picks.isEmpty, let model, !model.busy, !model.isPrivate else { return }
        let jellyfin = picks.contains(where: \.isJellyfin)
        guard !jellyfin || profile != nil else { return }
        let revision = selection.revision
        if let playlist {
            guard model.copies.contains(playlist) else { return }
            return savePicks(selection, revision: revision, picks: picks, name: playlist.label) {
                try await $0.append(id: playlist.id, entries: $1)
            }
        }
        guard let window = app?.window, window.attachedSheet == nil,
              app?.client?.store.privateSession == false else { return }
        let alert = NSAlert()
        alert.messageText = "New Playlist"
        let count = picks.count
        let summary = count == 1 ? "Add 1 video." : "Add \(count) videos."
        let warning = jellyfin ? SavedPlaylist.jellyfinAdditionWarning(to: nil) : nil
        alert.informativeText = [summary, warning].compactMap { $0 }.joined(separator: "\n\n")
        let field = Self.nameField(SavedPlaylistEntry.validLabel(suggestedName) ? suggestedName : "New Playlist")
        alert.accessoryView = field
        alert.addButton(withTitle: "Create")
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\u{1b}"
        alert.window.initialFirstResponder = field
        saveSheet = alert.window
        pickSheet = (selection, jellyfin)
        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self else { return }
            saveSheet = nil
            pickSheet = nil
            guard response == .alertFirstButtonReturn, selection.revision == revision else { return }
            let label = field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            savePicks(selection, revision: revision, picks: picks, name: label) {
                _ = try await $0.saveSnapshot(label: label, entries: $1)
            }
        }
    }

    private func savePicks(_ selection: PlaylistVideoSelection, revision: Int,
                           picks: [PlaylistVideoPick], name: String,
                           save: @escaping @MainActor (SavedPlaylistStore, [SavedPlaylistEntry]) async throws -> Void) {
        run(.add(selection)) { [weak self] store in
            guard let self, let app else { return }
            let videos = picks.filter(\.isJellyfin).map(\.id)
            var captures: [String: SavedPlaylistEntry] = [:]
            var choices: [String: String] = [:]
            if !videos.isEmpty {
                let reply = try await app.jellyfinLibrary.playlistRequest([
                    "action": "captureplaylist", "streams": [String](), "videos": videos,
                ])
                try Task.checkCancellation()
                guard let captured = reply.playlistEntries else { throw SavedPlaylistQueue.Failure.jellyfin }
                for entry in captured {
                    guard case .jellyfin(_, let id, _) = entry.source else { throw SavedPlaylistQueue.Failure.jellyfin }
                    captures[Self.itemKey(id.uuidString)] = entry
                }
                for choice in reply.playlistVersionChoices ?? [] {
                    choices[Self.itemKey(choice.item.uuidString)] = choice.label
                }
            }
            // A card may group separate server items. Use only current labels
            // that the core returned, even for a group already known to the view.
            var versions: [String] = []
            let entries = picks.compactMap { row -> SavedPlaylistEntry? in
                switch row.source {
                case .saved(let source): return SavedPlaylistEntry(label: row.title, source: source)
                case .jellyfin:
                    let id = Self.itemKey(row.id)
                    if let choice = choices[id] ?? (row.severalVersions ? captures[id]?.label : nil) {
                        versions.append(choice)
                        return nil
                    }
                    return row.severalVersions ? nil : captures[id]
                }
            }
            if entries.isEmpty {
                guard !versions.isEmpty else { throw SavedPlaylistQueue.Failure.severalVersions }
                reportVersions(versions, summary: "No videos added.", otherSkipped: picks.count - versions.count)
                return
            }
            try await save(store, entries.enumerated().map { $0.element.withSafeLabel(at: $0.offset) })
            try Task.checkCancellation()
            actionKind = .edit
            // A choice made meanwhile is the viewer's next one.
            if selection.revision == revision { selection.stop() }
            let summary = "Added \(entries.count == 1 ? "1 video" : "\(entries.count) videos") to “\(name)”"
            let left = picks.count - entries.count
            if versions.isEmpty {
                app.statusLayer.show(toast: summary + (left > 0 ? ". \(left) skipped: no single playable file" : ""))
            } else {
                reportVersions(versions, summary: summary, otherSkipped: left - versions.count)
            }
            try await refresh(store)
        }
    }

    private static func itemKey(_ id: String) -> String {
        id.lowercased().replacingOccurrences(of: "-", with: "")
    }

    private func reportVersions(_ titles: [String], summary: String, otherSkipped: Int) {
        guard let app else { return }
        let detail = "Skipped videos with more than one version."
            + (otherSkipped > 0 ? " Other unavailable videos skipped: \(otherSkipped)." : "")
        guard let window = app.window, window.attachedSheet == nil else {
            let message = Toast.oneLine(([summary, detail] + titles).joined(separator: " "))
            versionNotice = message
            app.statusLayer.show(toast: message, dwell: Toast.sentenceDwell)
            return
        }

        let alert = NSAlert()
        alert.messageText = summary
        alert.informativeText = detail
        let scroll = NSTextView.scrollableTextView()
        scroll.frame = NSRect(x: 0, y: 0, width: 360, height: min(200, max(64, CGFloat(titles.count) * 24)))
        if let list = scroll.documentView as? NSTextView {
            list.isEditable = false
            list.font = .systemFont(ofSize: NSFont.systemFontSize)
            list.string = titles.map(Toast.oneLine).joined(separator: "\n")
            list.setAccessibilityLabel("Skipped videos")
        }
        alert.accessoryView = scroll
        alert.addButton(withTitle: "OK")
        let sheet = alert.window
        saveSheet = sheet
        alert.beginSheetModal(for: window) { [weak self, weak sheet] _ in
            if self?.saveSheet === sheet { self?.saveSheet = nil }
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
                if url == nil, queue.omittedSongs > 0 {
                    self?.app?.statusLayer.show(toast: queue.saveNotice, dwell: Toast.sentenceDwell)
                } else {
                    self?.app?.statusLayer.show(toast: "Saved to Playlists")
                }
                try await self?.refresh(store)
            }
        }
    }
}
