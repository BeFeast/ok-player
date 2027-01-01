import AppKit
import Combine
import SwiftUI

struct LibraryBrowser: View {
    let library: JellyfinLibrary
    let catalog: LocalCatalog
    let chrome: BrowserChrome
    let close: () -> Void
    let play: (MediaSource, Double?) -> Void
    let enqueue: (MediaSource) -> Void

    var body: some View {
        let server = chrome.librarySource == .jellyfin
        ZStack {
            JellyfinView(library: library, close: close, play: { play($0, $1) }, openSeparate: { play($0, nil) },
                         playingInCorner: chrome.playing && library.musicTrack == nil, catalog: catalog, inspectLocal: { file in
                             catalog.select(file)
                             if catalog.selection == file { chrome.local = true }
                         }, playlists: chrome.saved)
                .id(chrome.isPrivate)
                .opacity(server ? 1 : 0).disabled(!server).accessibilityHidden(!server)
                .allowsHitTesting(server)
            if chrome.librarySource == .playlists {
                SavedPlaylistsView(model: chrome.saved, playingInCorner: chrome.playing && library.musicTrack == nil)
            }
            if let youTube = chrome.youTube, chrome.librarySource == .youtube || youTube.page != nil {
                let active = chrome.librarySource == .youtube
                YouTubePageView(model: youTube, playlists: chrome.saved)
                    .opacity(active ? 1 : 0).disabled(!active).accessibilityHidden(!active)
                    .allowsHitTesting(active)
            }
            if chrome.local || catalog.loaded {
                LocalCatalogView(catalog: catalog, library: library, play: play, enqueue: enqueue,
                                 inspect: { item in
                                     library.selectViewing(item)
                                     if library.selection == item { chrome.local = false }
                                 }, playlists: chrome.saved)
                .opacity(chrome.local ? 1 : 0).disabled(!chrome.local).accessibilityHidden(!chrome.local)
                .allowsHitTesting(chrome.local)
                .onChange(of: chrome.local) { _, active in if active { catalog.refreshHistory() } }
            }
        }
        .onChange(of: chrome.librarySource) { old, _ in
            switch old {
            case .jellyfin:
                library.directory?.stopPicking()
                chrome.saved.jellyfinSelection.stop()
            case .local: chrome.saved.localSelection.stop()
            case .youtube: chrome.saved.youTubeSelection.stop()
            default: break
            }
        }
        .environment(\.browserFindRequests, chrome.findRequests.eraseToAnyPublisher())
    }
}

extension PlayerApp {
    func connectViewing(_ config: SessionConfig) {
        let directory = URL(fileURLWithPath: config.configDir, isDirectory: true)
        let cache = smoke ? nil : URL(fileURLWithPath: config.cacheDir, isDirectory: true)
        MainActor.assumeIsolated { self.browser.playlists.connect(self, directory: directory) }
        localCatalog = LocalCatalog(configDirectory: directory, cacheDirectory: cache, sharing: history.posters)
        localCatalog?.setPrivate(client?.store.privateSession ?? true)
        localCatalog?.readHistory = { [weak self] paths in
            self?.client?.query(.history(query: .libraryMarks(paths: paths)))
        }
        connectYouTubePage(config)
        if let client { jellyfinLibrary.connectMusicRecovery(client) }
        jellyfinLibrary.configureHistory(directory: directory,
                                         dataDirectory: URL(fileURLWithPath: config.dataDir, isDirectory: true),
                                         cacheDirectory: cache)
        MainActor.assumeIsolated {
            jellyfinSubtitleMemory.useLegacyFile(URL(fileURLWithPath: config.dataDir, isDirectory: true)
                .appendingPathComponent("jellyfin-subtitles.json"))
            let isPrivate = client?.store.privateSession ?? true
            Task { [jellyfinSubtitleMemory] in await jellyfinSubtitleMemory.tidyStored(privateSession: isPrivate) }
        }
        jellyfinLibrary.accountSignedOut = { [weak self] account in
            MainActor.assumeIsolated {
                guard let self else { return false }
                self.jellyfinStoredSubtitles.forget()
                return self.jellyfinSubtitleMemory.removeStored(account: account)
            }
        }
        jellyfinLibrary.removeLeftAccounts()
        jellyfinLibrary.viewingChanged = { [weak self] in
            guard let self, !shuttingDown else { return }
            // A film can play before its account is known.
            MainActor.assumeIsolated { self.updateJellyfinSubtitles() }
            MainActor.assumeIsolated { self.browser.playlists.syncScope() }
            prepareScenes()
            if history.showsWelcome { history.refreshWelcome() }
            if history.showsHistory { history.page.refresh() }
            if jellyfinLibrary.user == nil || jellyfinLibrary.applyingVisibility { browser.chrome.dismissSearch() }
        }
        jellyfinLibrary.mayAnswerChanged = { [weak self] in
            guard let self, !shuttingDown else { return }
            showWaiting()
        }
        jellyfinLibrary.namesScenesChanged = { [weak self] in
            guard let self, !shuttingDown else { return }
            prepareScenes()
            // A paused film sends no ticks.
            MainActor.assumeIsolated { self.updateFocus() }
        }
        powerWatch = PowerWatch { [weak self] in self?.prepareScenes() }
        history.page.refreshPrivacy()
        configureJellyfinSignIn(directory: directory)
    }

    /// Any playback comes first, also a local file, an online video or music.
    func prepareScenes() {
        guard !smoke, verification == nil, !shuttingDown else { return }
        jellyfinLibrary.prepareScenes(during: client?.store.snapshot.status ?? .idle, plentiful: PowerWatch.plentiful)
    }

    func updateViewing(_ store: SessionStore, batch: EventBatch) {
        let guest = store.privateSession
        jellyfinLibrary.observePlayback(store.snapshot, privateSession: guest, batch: batch)
        prepareScenes()
        localCatalog?.setPrivate(guest)
        browser.chrome.youTube?.setPrivate(guest)
        MainActor.assumeIsolated { self.browser.playlists.syncScope() }
        guard browser.chrome.isPrivate != guest else { return }
        // A saved-file toast may contain a thumbnail, filename and reveal link.
        statusLayer.toast.dismiss()
        browser.chrome.isPrivate = guest
        browser.chrome.playlist = PlaylistState()
        browser.chrome.dismissSearch()
        browser.chrome.local = false
        history.page.resetBrowsing()
        history.welcome.showAll = false
        history.posters.setPrivate(guest)
        let wasWatching = navigation.section == nil
        navigation.clear()
        jellyfinLibrary.selection = nil
        // Use live state. The playlist event for a restored queue can lag the snapshot.
        if case .snapshot(let live)? = client?.query(.snapshot), let source = live.source,
           case .playlist(let queue)? = client?.query(.playlist) {
            let localPlayback = source.kind == .local && (live.status == .playing || live.status == .paused)
                && queue.currentIndex.map { index in
                    queue.items.indices.contains(index) && queue.items[index].source == source
                } == true
            if guest ? !localPlayback : queue.guest == true {
                client?.dispatch(.close)
            } else if wasWatching && localPlayback {
                navigation.expand()
                leaveBrowser(keepingSelection: false)
                return
            }
        }
        MainActor.assumeIsolated { browse(.home) }
    }

    @MainActor func playViewing(_ id: String, _ opening: HistoryOpening, _ preview: Bool) {
        guard let item = jellyfinLibrary.remoteViewing(id), client?.store.privateSession == false else { return }
        let returnSection = navigation.section
        browser.chrome.local = false
        browse(.library)
        jellyfinLibrary.resumeViewing(item, fromStart: opening == .fromStart, preview: preview) { [weak self] source, start in
            guard let self, navigation.section == .library, client?.store.privateSession == false else { return }
            if let returnSection { navigation.browse(returnSection) }
            play(source, resumeFrom: start)
        }
    }

    func queueViewing(_ entry: HistoryEntry) {
        guard client?.store.privateSession == false else { return }
        if let id = entry.remoteId {
            guard let item = jellyfinLibrary.remoteViewing(id) else { return }
            if item.multiple == true {
                browser.chrome.local = false
                MainActor.assumeIsolated { browse(.library) }
                jellyfinLibrary.selectViewing(item)
            } else { jellyfinLibrary.queueNext(item) }
        } else { queueNext(entry.source) }
    }

    func queueNext(_ source: MediaSource) {
        guard let client, !source.isJellyfinStream else { return }
        if PlayerApp.playNextStarts(client.store) { play(source); return }
        queueNext(source, in: client)
    }

    /// A row that the library has just given out. With nothing open it waits for Play.
    func queueNext(fromLibrary row: MediaSource) {
        if let client { queueNext(row, in: client) }
    }

    private func queueNext(_ source: MediaSource, in client: SessionClient) {
        let result = client.dispatch(.playlist(action: .queue(sources: [source], mode: .playNext)))
        if case .rejected(_, let message) = result { statusLayer.show(toast: message) }
        else if case .failed(_, let message) = result { statusLayer.show(toast: message) }
        else { statusLayer.show(toast: "Playing next") }
    }
}

extension BrowserChrome {
    @MainActor func findInPage(in window: NSWindow) {
        if !searching, let destination {
            if destination == .history, let field = historyField, field.window === window,
               !field.isHiddenOrHasHiddenAncestor,
               field.currentEditor() != nil || window.makeFirstResponder(field),
               let editor = field.currentEditor() {
                editor.selectAll(nil)
                return
            }
            let request = BrowserFindRequest(destination: destination, window: window)
            findRequests.send(request)
            if request.handled { return }
        }
        find()
    }

    /// A second Find belongs to the open popover. Rebuilding the search would
    /// replace its history model and leave the existing query without results.
    @MainActor func presentSearch(_ makeView: () -> AnyView) {
        if searching {
            focusSearch()
            return
        }
        queueShown = false
        searchView = makeView()
        searching = true
    }

    /// Opened over a film, an untouched search takes one Escape back to it.
    /// With text in the field, Escape only closes the search.
    func cancelEmptySearch() -> Bool {
        guard searching, searchText.isEmpty, let back = searchReturn else { return false }
        dismissSearch()
        back()
        return true
    }

    @MainActor func focusSearch() {
        guard searching, let searchField, let window = searchField.window,
              window.attachedSheet == nil, !searchField.isHiddenOrHasHiddenAncestor else { return }
        if searchField.currentEditor() == nil { window.makeFirstResponder(searchField) }
        searchField.currentEditor()?.selectAll(nil)
    }
}

struct LibrarySearch: View {
    let chrome: BrowserChrome
    let library: JellyfinLibrary
    let catalog: LocalCatalog
    let history: HistoryPageModel
    let posters: HistoryPosters
    let select: (JellyfinTitle) -> Void
    let local: (LocalCatalogItem) -> Void
    var opensLink: (String) -> Bool = { _ in false }
    var openLink: (String) -> Void = { _ in }

    /// What the server is asked for: again when other folders hide their titles.
    private struct Lookup: Equatable {
        let text: String
        let hiddenSet: Int
    }

    @State private var results: [JellyfinTitle] = []
    @State private var typed = ""
    @State private var hiddenSet = 0
    private var cards: [LibrarySearchCard] {
        var watched: [HistoryEntry] = []
        if !chrome.isPrivate, case .sections(let sections) = history.content {
            watched = sections.flatMap(\.entries)
        }
        return LibrarySearchCard.collect(watched: watched, server: results, files: catalog.matches(chrome.searchText),
                                         candidates: chrome.isPrivate ? [] : library.historyCandidates, guest: chrome.isPrivate,
                                         resolve: library.remoteViewing)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                // With the popover key, Command-F no longer goes to PlayerWindow.
                Button(action: chrome.focusSearch) { Image(systemName: "magnifyingglass") }
                    .buttonStyle(.plain).keyboardShortcut("f", modifiers: .command)
                    .accessibilityLabel("Focus search")
                HistorySearchField(text: Binding(get: { chrome.searchText }, set: { chrome.searchText = $0 }),
                                   placeholder: chrome.isPrivate ? "Search Library or paste a link" : "Search History and Library, or paste a link",
                                   onCreate: { chrome.searchField = $0 }, onCancel: chrome.cancelEmptySearch)
                    .frame(maxWidth: .infinity).frame(height: 18)
                Button(action: chrome.dismissSearch) { Image(systemName: "xmark.circle.fill") }.buttonStyle(.plain)
            }
            Divider()
            let link = chrome.searchText.trimmingCharacters(in: .whitespacesAndNewlines)
            if link.contains(":"), opensLink(link) {
                result("Open link", link, "link") { openLink(link) }
                    .keyboardShortcut(.defaultAction)
                Spacer()
            } else if !chrome.searchText.isEmpty {
                let matches = cards
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 6) {
                        if !chrome.isPrivate && !history.summary.isEmpty {
                            Text(history.summary).font(.caption).foregroundStyle(.secondary)
                        }
                        ForEach(matches) { card in searchCard(card) }
                        if history.hasMore && !chrome.isPrivate {
                            Button("More history", action: history.loadMore)
                        }
                        if let wait = library.lookupWait {
                            FolderWaitNote(wait: wait) { look(for: chrome.searchText) }.padding()
                        } else if matches.isEmpty {
                            Text("No matches").foregroundStyle(.secondary).padding()
                        }
                    }
                }
            } else {
                Text(chrome.isPrivate ? "Private session · Only library titles are visible." :
                     "Search by title, source or day, or paste a link. Try “yesterday” or “YouTube”.")
                    .font(.callout).foregroundStyle(.secondary)
                Spacer()
            }
        }
        .padding(16)
        .frame(width: 406, height: 310)
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self) { catalog.searchControls?($0) }
        .onAppear {
            chrome.focusSearch()
            if !catalog.loaded { catalog.refresh() }
        }
        .task {
            // The field joins the popover's window after the first appearance.
            try? await Task.sleep(for: .milliseconds(60))
            guard chrome.searchField?.currentEditor() == nil else { return }
            chrome.searchField?.window?.makeKey()
            chrome.focusSearch()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { note in
            guard let window = note.object as? NSWindow, window === chrome.searchField?.window,
                  chrome.searchField?.currentEditor() == nil else { return }
            chrome.focusSearch()
        }
        .onChange(of: library.viewingHistory) { _, _ in
            if chrome.searching && !chrome.isPrivate { history.refresh() }
        }
        .task(id: Lookup(text: chrome.searchText, hiddenSet: library.hiddenSet)) {
            let text = chrome.searchText
            if text != typed {
                typed = text
                results = []
                if !chrome.isPrivate { history.setSearch(text) }
            }
            // One of these can be hidden now, and the server may not answer.
            if library.hiddenSet != hiddenSet {
                hiddenSet = library.hiddenSet
                results = []
            }
            guard !text.isEmpty, library.user != nil else { return }
            do { try await Task.sleep(for: .milliseconds(300)) } catch { return }
            look(for: text)
        }
    }

    private func look(for text: String) {
        library.searchCatalogue(text) { entries in
            guard chrome.searching, text == chrome.searchText else { return }
            results = entries
        }
    }

    @ViewBuilder private func searchCard(_ card: LibrarySearchCard) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            if let cluster = card.cluster {
                if cluster.entries.count > 1 {
                    DisclosureGroup {
                        ForEach(cluster.entries) { entry in
                            HistoryRow(entry: entry, model: history, posters: posters)
                        }
                    } label: {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(cluster.title).fontWeight(.medium).lineLimit(1)
                            Text(historyStateText(cluster.entries[0])).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                } else {
                    HistoryRow(entry: cluster.entries[0], model: history, posters: posters)
                }
            }
            if card.files.count + card.server.count > 2 {
                Menu("Sources") {
                    ForEach(card.server) { item in
                        Button("Jellyfin · " + item.title) { select(item) }
                    }
                    ForEach(card.files) { file in
                        Button(file.filename) { local(file) }
                    }
                }.fixedSize()
            } else if card.cluster != nil || card.files.count + card.server.count > 1 {
                if card.cluster == nil { Text(card.server.first?.title ?? card.files.first?.title ?? "").fontWeight(.medium) }
                HStack(spacing: 10) {
                    ForEach(card.server) { item in
                        Button(item.multiple == true ? "Jellyfin versions" : "Jellyfin details") { select(item) }
                    }
                    ForEach(card.files) { file in
                        Button("On My Mac") { local(file) }.help(file.filename)
                            .historyBounds("folder-result:" + file.path, action: { local(file) })
                    }
                }.buttonStyle(.link).font(.caption)
            } else if let item = card.server.first {
                result(item.title, "Jellyfin · " + item.caption, "rectangle.stack") { select(item) }
            } else if let file = card.files.first {
                result(file.title, file.filename, "film") { local(file) }
                    .historyBounds("folder-result:" + file.path, action: { local(file) })
            }
        }.padding(.vertical, 3)
    }

    private func result(_ name: String, _ caption: String, _ symbol: String,
                        select: @escaping () -> Void) -> some View {
        Button(action: select) {
            HStack(spacing: 12) {
                Image(systemName: symbol).frame(width: 54, height: 38).background(.quaternary, in: RoundedRectangle(cornerRadius: 6))
                VStack(alignment: .leading) {
                    Text(name).fontWeight(.medium)
                    Text(caption).font(.caption).foregroundStyle(.secondary)
                }.lineLimit(1)
                Spacer()
                Image(systemName: "chevron.right").foregroundStyle(.secondary)
            }.contentShape(Rectangle())
        }.buttonStyle(.plain)
    }
}

extension PlayerApp {
    @MainActor func showUnifiedSearch() {
        guard window?.attachedSheet == nil, let localCatalog, let client else { return }
        let overMedia = navigation.section == nil && navigation.hasPlayback
        if navigation.section == nil { browse(.home) }
        browser.chrome.presentSearch { makeLibrarySearch(client: client, localCatalog: localCatalog) }
        if overMedia {
            browser.chrome.searchReturn = { [weak self] in self?.closeJellyfinLibrary(keepingSelection: true) }
        }
    }

    @MainActor private func makeLibrarySearch(client: SessionClient, localCatalog: LocalCatalog) -> AnyView {
        let link = HistorySessionLink(query: { [weak client] in client?.query($0) },
            dispatch: { [weak client] in client?.dispatch($0) ?? .noOp },
            candidates: { [weak self] in self?.jellyfinLibrary.historyCandidates ?? [] },
            playRemote: { [weak self] id, opening, preview in
                MainActor.assumeIsolated { self?.playViewing(id, opening, preview) }
            }, enqueue: { [weak self] in self?.queueViewing($0) })
        let model = HistoryPageModel(session: link, open: { [weak self] source, start in
            self?.playFromHistory(source, resumeFrom: start)
        }, reveal: { url in NSWorkspace.shared.activateFileViewerSelecting([url]) })
        model.confirmTrash = history.page.confirmTrash
        model.onSaveVideo = history.page.onSaveVideo
        model.onOpenInKaraoke = history.page.onOpenInKaraoke
        return AnyView(LibrarySearch(chrome: browser.chrome, library: jellyfinLibrary, catalog: localCatalog,
            history: model, posters: history.posters, select: { [weak self] item in
                guard let self else { return }
                browser.chrome.local = false
                browse(.library)
                jellyfinLibrary.selectViewing(item)
            }, local: { [weak self] item in
                guard let self else { return }
                browser.chrome.local = true
                browse(.library)
                localCatalog.select(item)
            }, opensLink: { [weak self] text in
                if HandoffRouter.isOkPlayerURI(text) { return true }
                guard text.contains("://") else { return false }
                switch self?.planOpenURL(text) {
                case .playDirect, .playResolved, .toolingMissing: return true
                default: return false
                }
            }, openLink: { [weak self] text in
                guard let self else { return }
                browser.chrome.dismissSearch()
                openURLText(text)
            }))
    }
}
