import AppKit
import QuartzCore
import UniformTypeIdentifiers

/// The Up Next panel in the player window (#884), with the transport controls'
/// Up Next button and the menu bar's registry item that show and hide it.
///
/// Both run the registry command `chapters-up-next`, which this shell carries out
/// (registered with `PlayerCommands`, so the session config lists it): the panel
/// opens when the registry enables the command (media is open) and the session
/// answers `perform`. It closes from the button, the menu item while it is enabled,
/// or its own close button. Playlist events invalidate the shared queue view.
final class UpNextController: NSObject {
    enum ChapterStep { case previous, next }

    /// The registry command that shows and hides the panel.
    static let commandID = "chapters-up-next"

    let panel = UpNextPanel()
    let bookmarkThumbnails = BookmarkThumbnails()
    /// The transport controls' Up Next button.
    let button = TransportOverlay.iconButton("list.bullet.rectangle", "Chapters & Up Next")
    /// Sends a command to the session.
    var dispatch: ((Command) -> DispatchResult)?
    /// Asks the session.
    var query: ((Query) -> QueryResult?)?
    /// Whether the window is in fullscreen, for the registry query.
    var isFullscreen: () -> Bool = { false }
    private(set) var isShown = false
    var onVisibilityChange: ((Bool) -> Void)?
    var onChaptersChange: ((ChaptersView) -> Void)?
    var onQueueError: ((String) -> Void)?
    /// The verifier can supply a selection while exercising the same picker completion.
    var chooseFiles: ((QueueMode, @escaping ([URL]) -> Void) -> Void)?
    /// The verifier can supply a destination path while exercising the same Save M3U flow.
    var chooseSavePath: ((@escaping (URL) -> Void) -> Void)?
    var verifyMovesDisabled = false
    var verifyAddDisabled = false
    var verifyClearDisabled = false
    var verifyAutoAdvanceDisabled = false
    var verifyChapterArrowsDisabled = false
    var verifyIntervalMarkersDisabled = false
    private(set) var lastChaptersActionResult: ChaptersActionResult?
    private weak var standardRoot: NSView?
    private weak var standardBar: NSView?
    private var standardLayout: [NSLayoutConstraint] = []
    private var musicLayout: [NSLayoutConstraint] = []
    private var shownPlaylist = PlaylistState()
    private var shownTitle: String?
    private var shownSource: MediaSource?
    private var awaitingChapters = false
    /// A private session left the queue of `shownSource`.
    private var shownGuestQueue = false
    private var shownDuration: Double?
    private var previews = ChapterPreviews()
    private var canRequestFrames = false

    override init() {
        super.init()
        panel.isHidden = true
        panel.dispatch = { [weak self] command in
            guard let self else { return }
            if self.verifyMovesDisabled, case .playlist(action: .move) = command { return }
            if self.verifyClearDisabled, case .playlist(action: .clearQueue) = command { return }
            if self.verifyAutoAdvanceDisabled, case .playlist(action: .setAutoAdvance) = command { return }
            self.send(command)
        }
        panel.onAddFiles = { [weak self] in self?.presentAddFiles(mode: .append) }
        panel.onSavePlaylist = { [weak self] in self?.presentSavePlaylist() }
        panel.onDragInvalidated = { [weak self] in self?.onQueueError?("Queue changed. Drag the item again.") }
        panel.onClose = { [weak self] in self?.hide() }
        panel.onSelectChapters = { [weak self] in self?.refreshChapters(framesChanged: true) }
        button.target = self
        button.action = #selector(toggleUpNext(_:))
    }

    /// Lay the panel over the right of `root`, from under the title bar down to just
    /// above `bar` (the transport controls), so it never covers them. Call it after
    /// the video and the controls are in `root`, so the panel is above both.
    func install(in root: NSView, below strip: NSView? = nil, above bar: NSView) {
        panel.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(panel)
        // Leave the playing video visible even at the window floor.
        let width = panel.widthAnchor.constraint(equalToConstant: 352)
        // The preferred panel width must yield to the host window. Otherwise
        // even a hidden panel holds the window at 352 / 0.68 = 518 points.
        width.priority = NSLayoutConstraint.Priority(rawValue: NSLayoutConstraint.Priority.windowSizeStayPut.rawValue - 1)
        standardRoot = root
        standardBar = bar
        // Let a stacked card shorten the queue down to its tabs and one row.
        // Keep both preferences below windowSizeStayPut during live resize.
        let bottom = panel.bottomAnchor.constraint(equalTo: bar.topAnchor, constant: -10)
        bottom.priority = .init(495)
        let oneRow = panel.heightAnchor.constraint(greaterThanOrEqualToConstant: 96)
        oneRow.priority = .init(499)
        standardLayout = [
            panel.topAnchor.constraint(equalTo: strip?.bottomAnchor ?? root.safeAreaLayoutGuide.topAnchor, constant: 4),
            panel.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -14),
            bottom, oneRow,
            panel.leadingAnchor.constraint(greaterThanOrEqualTo: root.leadingAnchor),
            panel.widthAnchor.constraint(lessThanOrEqualToConstant: 352),
            panel.widthAnchor.constraint(lessThanOrEqualTo: root.widthAnchor, multiplier: 0.68),
            width,
        ]
        NSLayoutConstraint.activate(standardLayout)
    }

    func useMusicLayout(_ host: NSView?) {
        NSLayoutConstraint.deactivate(standardLayout + musicLayout)
        panel.removeFromSuperview()
        musicLayout.removeAll()
        if let host {
            host.addSubview(panel)
            musicLayout = [
                panel.topAnchor.constraint(equalTo: host.topAnchor),
                panel.leadingAnchor.constraint(equalTo: host.leadingAnchor),
                panel.trailingAnchor.constraint(equalTo: host.trailingAnchor),
                panel.bottomAnchor.constraint(equalTo: host.bottomAnchor),
            ]
            NSLayoutConstraint.activate(musicLayout)
        } else if let standardRoot {
            // The OSC's bar is a child of the OSC, which is a sibling of the panel.
            standardRoot.addSubview(panel, positioned: .above, relativeTo: standardBar?.superview)
            NSLayoutConstraint.activate(standardLayout)
        }
    }

    /// Carry out the registry command when the menu bar or a key runs it: register
    /// it with `commands` before the session starts.
    func register(with commands: PlayerCommands) {
        commands.register(Self.commandID) { [weak self] in self?.registryCommandRan() }
        commands.register("add-bookmark") { [weak self] in self?.addBookmarkAtCurrentPosition() }
        commands.register("add-to-queue") { [weak self] in self?.presentAddFiles(mode: .append) }
        commands.register("play-next") { [weak self] in self?.presentAddFiles(mode: .playNext) }
        commands.register("repeat-mode") { [weak self] in
            guard let self else { return }
            self.send(.playlist(action: .setRepeat(mode: self.panel.list.nextRepeatMode)))
        }
        commands.register("shuffle") { [weak self] in
            guard let self else { return }
            self.send(.playlist(action: .setShuffle(enabled: !self.panel.list.shuffle, seed: nil)))
        }
        commands.register("auto-advance") { [weak self] in
            guard let self, !self.verifyAutoAdvanceDisabled else { return }
            self.send(.playlist(action: .setAutoAdvance(enabled: !self.panel.list.autoAdvance)))
        }
        commands.register("save-playlist") { [weak self] in self?.presentSavePlaylist() }
    }

    func stepChapter(_ step: ChapterStep) {
        guard !verifyChapterArrowsDisabled else { return }
        send(.chapters(action: step == .previous ? .previous : .next))
    }

    func addBookmarkAtCurrentPosition() {
        panel.dispatch?(.chapters(action: .addBookmark(time: nil, title: nil)))
    }

    /// `PlayerCommands` ran the command and the session handed it to this shell:
    /// show a hidden panel, hide a shown one. The registry already enabled it.
    func registryCommandRan() {
        setShown(!isShown)
    }

    var currentPlaylist: PlaylistState? {
        guard case .playlist(let queue)? = query?(.playlist) else { return nil }
        return queue
    }

    /// The saved list and Up Next have separate lifetimes. Revoking a
    /// Jellyfin profile invalidates its playback grants in both. Never edit
    /// by a cached index, as a more recent open can be waiting to drain.
    /// With `keepsFilm` a film that the core lets play on stays, alone of them.
    func revokeJellyfinStreams(keepsFilm: Bool = false, onStop: () -> Void) -> PlaylistState? {
        let cached = panel.list.rows.contains { $0.source.isJellyfinStream }
        let live = currentPlaylist ?? PlaylistState()
        let kept = live.currentIndex.flatMap { index in
            keepsFilm && live.items.indices.contains(index) && live.items[index].source.outlivesPolicy ? live.items[index].source : nil
        }
        let indices = live.items.indices.filter {
            live.items[$0].source.isJellyfinStream && (kept == nil || $0 != live.currentIndex)
        }
        guard cached || !indices.isEmpty else { return nil }
        if let current = live.currentIndex, indices.contains(current) {
            // A playing item cannot be removed. Stop its revoked reader.
            onStop()
            _ = dispatch?(.close)
        } else {
            for index in indices.reversed() {
                _ = dispatch?(.playlist(action: .remove(index: index)))
            }
        }
        // Signing out need not produce a new playback event. Drop old names
        // synchronously, even if the session just closed or cannot be read.
        shownPlaylist = PlaylistState()
        shownTitle = nil
        guard let updated = currentPlaylist,
              !updated.items.contains(where: { $0.source.isJellyfinStream && $0.source != kept }),
              case .queueView(let view)? = query?(.queueView),
              !view.rows.contains(where: { $0.source.isJellyfinStream && $0.source != kept }) else {
            panel.show(UpNextList())
            return shownPlaylist
        }
        shownPlaylist = updated
        panel.show(view)
        return updated
    }

    /// The session reported a batch; `playlist` and `snapshot` are the store's state
    /// after it.
    func sessionChanged(playlist: PlaylistState, snapshot: SessionSnapshot, playlistChanged: Bool = false,
                        framesChanged: Bool = false) {
        let eligible = snapshot.source?.kind == .url && (snapshot.status == .playing || snapshot.status == .paused)
        if shownSource != snapshot.source {
            // Explicitly browsing interval previews is independent of the
            // Chapters action. Keep that view open across source changes.
            let view = panel.chaptersView
            let intervalsOnly = !view.markers.isEmpty && view.chapters.isEmpty && view.bookmarks.isEmpty
            awaitingChapters = shownSource != nil && snapshot.source != nil && isShown
                && panel.selectedTab == .chapters && !intervalsOnly
        }
        let changed = shownSource != snapshot.source || canRequestFrames != eligible
        if changed { previews = ChapterPreviews() }
        shownSource = snapshot.source
        shownGuestQueue = playlist.guest == true
        shownDuration = snapshot.duration
        canRequestFrames = eligible
        refreshChapters(source: snapshot.source, framesChanged: changed || framesChanged)
        // The opening snapshot has no chapter list, even for a chaptered title.
        if awaitingChapters, snapshot.status == .playing || snapshot.status == .paused {
            awaitingChapters = false
            if isShown, panel.selectedTab == .chapters, snapshot.chapters.isEmpty,
               panel.chaptersView.chapters.isEmpty, panel.chaptersView.bookmarks.isEmpty {
                if playlist.items.count > 1 { panel.select(.upNext) }
                else { hide() }
            }
        }
        guard playlistChanged || playlist != shownPlaylist || snapshot.title != shownTitle else { return }
        if case .queueView(let view)? = query?(.queueView) {
            shownPlaylist = playlist
            shownTitle = snapshot.title
            panel.show(view)
        }
    }

    func refreshChapters(source: MediaSource? = nil, framesChanged: Bool = false) {
        guard case .chapters(var view)? = query?(.chapters) else { return }
        if verifyIntervalMarkersDisabled {
            view.markers = []
            view.markersHeading = nil
            view.markersCaption = nil
            view.markerTicks = []
        }
        let resolvedSource = source ?? shownSource
        if view.privateSession || !canRequestFrames || resolvedSource != shownSource {
            previews = ChapterPreviews()
        } else if resolvedSource?.isJellyfinStream == true {
            // Direct Play has no page storyboard or downloaded replay.
            previews = ChapterPreviews(jellyfinDuration: shownDuration)
        } else if isShown, panel.selectedTab == .chapters,
                  !view.chapters.isEmpty || !view.markers.isEmpty,
                  framesChanged || panel.chaptersView.privateSession
                    || panel.chaptersView.chapters.count != view.chapters.count
                    || panel.chaptersView.markers.count != view.markers.count,
                  case .chapterFrames(let path, let frames)? = query?(.chapterFrames) {
            previews = ChapterPreviews(replayPath: path, frames: frames)
        }
        if previews.replayPath != nil { previews.duration = shownDuration }
        panel.showChapters(view, source: resolvedSource, guestQueue: shownGuestQueue, thumbnails: bookmarkThumbnails, previews: previews)
        onChaptersChange?(view)
    }

    private func presentAddFiles(mode: QueueMode) {
        let append: ([URL]) -> Void = { [weak self] urls in
            let sources = urls.filter(\.isFileURL).map { MediaSource(kind: .local, location: $0.path) }
            guard !sources.isEmpty else { return }
            guard let self, !self.verifyAddDisabled else { return }
            self.send(.playlist(action: .queue(sources: sources, mode: mode)))
        }
        if let chooseFiles { chooseFiles(mode, append); return }
        guard let window = panel.window, window.attachedSheet == nil else { return }
        var formats: OpenFormats?
        if case .openFormats(var media)? = query?(.openFormats) {
            media.subtitle = []
            media.playlist = []
            formats = media
        }
        OpenPanelConfiguration.files(formats).present(on: window, prompt: mode == .append ? "Add" : "Play Next", open: append)
    }

    private func presentSavePlaylist() {
        let save: (URL) -> Void = { [weak self] url in
            guard let self, url.isFileURL else { return }
            self.send(.playlist(action: .savePlaylist(path: url.path)))
        }
        if let chooseSavePath { chooseSavePath(save); return }
        guard let window = panel.window, window.attachedSheet == nil else { return }
        let savePanel = NSSavePanel()
        savePanel.title = "Save playlist"
        savePanel.prompt = "Save"
        savePanel.nameFieldStringValue = "OK Player Playlist.m3u"
        savePanel.canCreateDirectories = true
        if let m3u = UTType(filenameExtension: "m3u") {
            savePanel.allowedContentTypes = [m3u]
        }
        savePanel.beginSheetModal(for: window) { response in
            guard response == .OK, let url = savePanel.url else { return }
            save(url)
        }
    }

    private func send(_ command: Command) {
        let reply = dispatch?(command)
        switch reply {
        case .rejected(_, let message), .failed(_, let message):
            onQueueError?(message)
        case .chapters(let result):
            lastChaptersActionResult = result
            if case .chapters(action: .detectChapters) = command {
                // Detection reports in its own row and a toast, never the bookmark banner.
                if !result.message.isEmpty { onQueueError?(result.message) }
                refreshChapters()
                return
            }
            switch result {
            case .done(let message):
                panel.showBookmarkError(nil)
                if !message.isEmpty { onQueueError?(message) }
                refreshChapters()
            case .unchanged(let message):
                panel.showBookmarkError(nil)
                if !message.isEmpty { onQueueError?(message) }
            case .suppressed(let message), .failed(let message):
                panel.showBookmarkError(message)
                if !message.isEmpty { onQueueError?(message) }
                refreshChapters()
            }
        default:
            break
        }
    }

    /// Whether the registry offers the command now: this shell carries it out, and
    /// the session's state enables it.
    var isOffered: Bool {
        guard case .commandRegistry(let commands)? = query?(.commandRegistry(fullscreen: isFullscreen(), miniPlayer: false)),
              let command = commands.first(where: { $0.id == Self.commandID }) else { return false }
        return command.available && command.enabled
    }

    /// Hide a shown panel, or show a hidden one. Returns whether anything changed.
    @discardableResult
    func toggle() -> Bool {
        if isShown {
            hide()
            return true
        }
        return show()
    }

    /// Each transport button owns one tab of the same panel. Switching tabs
    /// keeps the transport pinned and does not steal focus from the player.
    func toggle(_ tab: UpNextPanel.Tab) {
        if isShown && panel.selectedTab == tab { hide(); return }
        guard show() else { return }
        panel.select(tab)
    }

    /// Show the panel when the registry offers the command and the session leaves it
    /// to this shell. Returns whether it is shown.
    @discardableResult
    func show() -> Bool {
        guard !isShown else { return true }
        guard isOffered, case .perform? = dispatch?(.invokeCommand(id: Self.commandID)) else { return false }
        setShown(true)
        return true
    }

    func hide() {
        guard isShown else { return }
        setShown(false)
    }

    @objc func toggleUpNext(_ sender: Any?) {
        toggle()
    }

    private func setShown(_ shown: Bool) {
        guard isShown != shown else { return }
        isShown = shown
        onVisibilityChange?(shown)
        if !shown {
            panel.returnFocus()
            panel.dismissRowMenu()
        }
        panel.isHidden = !shown
        if shown { panel.revealCurrentRow() }
        if shown && canRequestFrames { refreshChapters(framesChanged: true) }
        if shown, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            panel.wantsLayer = true
            let slide = CABasicAnimation(keyPath: "transform.translation.x")
            slide.fromValue = panel.bounds.width
            slide.toValue = 0
            slide.duration = 0.16
            slide.timingFunction = CAMediaTimingFunction(name: .easeOut)
            panel.layer?.add(slide, forKey: "up-next-reveal")
        }
        button.contentTintColor = (shown ? PaletteRole.link : PaletteRole.text).transport
        let label = shown ? "Hide Chapters & Up Next" : "Chapters & Up Next"
        button.toolTip = label
        button.setAccessibilityLabel(label)
    }
}

// The smoke's check (`--smoke-test`, run by the macOS workflows).
extension UpNextController {
    /// Open the panel if the menu bar has not, and check that it lists `playlist`
    /// (at least two items) with the current item marked, and named only by its row.
    /// Returns what failed.
    func smokeShowFailure(playlist: PlaylistState) -> String? {
        guard show(), !panel.isHidden else { return "The Up Next command did not open the panel" }
        panel.select(.upNext)
        panel.superview?.layoutSubtreeIfNeeded()
        guard panel.frame.width > 0, panel.frame.height > 0 else { return "The Up Next panel has no size" }
        let rows = panel.tableView.numberOfRows
        guard playlist.items.count >= 2, rows == playlist.items.count else {
            return "Up Next lists \(rows) rows for a playlist of \(playlist.items.count) items"
        }
        guard let current = playlist.currentIndex, panel.list.rows.indices.contains(current),
              panel.list.rows[current].isCurrent, panel.nowPlayingCard.isHidden,
              let row = panel.tableView.view(atColumn: 0, row: current, makeIfNecessary: true) as? UpNextCellView,
              row.textField?.stringValue == panel.list.rows[current].displayTitle else {
            return "Up Next does not show the current item once, by its own row"
        }
        return nil
    }

    /// `up_next=shown up_next_rows=N up_next_current=I` for the smoke line.
    var smokeSummary: String {
        let current = panel.list.rows.firstIndex(where: \.isCurrent).map { "\($0)" } ?? "none"
        return "up_next=\(isShown ? "shown" : "hidden") up_next_rows=\(panel.tableView.numberOfRows) "
            + "up_next_current=\(current)"
    }
}
