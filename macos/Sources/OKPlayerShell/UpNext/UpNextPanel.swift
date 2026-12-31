import AppKit

/// A single side panel with Chapters and Up Next tabs.
final class UpNextPanel: NSView, NSTableViewDataSource, NSTableViewDelegate {
    enum Tab: Int { case chapters, upNext }

    var dispatch: ((Command) -> Void)? {
        didSet { chaptersPane.dispatch = dispatch }
    }
    var onClose: (() -> Void)?
    var onSelectChapters: (() -> Void)?
    var onTabChange: ((Tab) -> Void)?
    var onAddFiles: (() -> Void)?
    var onSavePlaylist: (() -> Void)?
    var onSaveToLibrary: (() -> Void)? { didSet { refreshSaveButton() } }
    var librarySavingAllowed = false { didSet { if oldValue != librarySavingAllowed { refreshSaveButton() } } }
    let saveToLibraryButton = TransportOverlay.iconButton("plus", "Save to Playlists…")
    private lazy var saveWidth = saveToLibraryButton.widthAnchor.constraint(equalToConstant: 0)
    var onDragInvalidated: (() -> Void)?
    weak var focusReturn: NSView? {
        didSet { chaptersPane.focusReturn = focusReturn }
    }

    private(set) var list = UpNextList()
    private var queueRevision = 0
    private(set) var selectedTab: Tab = .chapters
    var chaptersView: ChaptersView { chaptersPane.view }
    let chaptersPane = ChaptersPane()
    let chaptersButton = NSButton(title: "Chapters", target: nil, action: nil)
    let upNextButton = NSButton(title: "Up Next", target: nil, action: nil)
    let closeButton = TransportOverlay.iconButton("xmark", "Close Chapters & Up Next")
    let nowPlayingCard = PalettePanel(fill: .labelColor.withAlphaComponent(0.055), border: .clear, radius: 14)
    let nowPlayingTitle = UpNextMaterial.title(weight: .semibold)
    let nowPlayingState = UpNextMaterial.label("Now playing", size: 12, weight: .medium, color: UpNextMaterial.link)
    let headingLabel = UpNextMaterial.label(size: 11, weight: .semibold, color: UpNextMaterial.muted)
    let emptyLabel = UpNextMaterial.label("Just this file", size: 13, weight: .semibold)
    let addFilesButton = AccentButton(label: "Add files…", target: nil, action: nil)
    let repeatButton = NSButton(title: "", target: nil, action: nil)
    let shuffleButton = NSButton(title: "", target: nil, action: nil)
    let autoAdvanceButton = NSButton(title: "", target: nil, action: nil)
    let saveM3uButton = NSButton(title: "Save .m3u", target: nil, action: nil)
    let tableView = UpNextTableView()
    let insertionLine = NSView()

    private let backdrop = PalettePanel(fill: NSColor.panelTint(opacity: 0.52),
                                        border: .separatorColor, radius: 20)
    private let queue = NSView()
    private let footerBar = NSView()
    private let footerDivider = NSView()
    private let emptyDetail = NSTextField(wrappingLabelWithString: "")
    let nowPlayingIcon = NSImageView()
    private var currentRowPoster: NSImage?
    private lazy var artworkWidth = nowPlayingIcon.widthAnchor.constraint(equalToConstant: 32)
    private let scrollView = NSScrollView()
    private var fullLayout: [NSLayoutConstraint] = []
    private var compactLayout: [NSLayoutConstraint] = []
    private var compact = false
    private lazy var footerHeight = footerBar.heightAnchor.constraint(equalToConstant: 44)
    private(set) var rowMenu: NSView?
    var drag: (row: Int, list: UpNextList)?

    init() {
        super.init(frame: .zero)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Chapters & Up Next")
        build()
        refreshTabs()
        refreshQueue()
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateLayerColors()
    }

    // Layer colors are snapshots. Resolve them again when the player changes theme.
    private func updateLayerColors() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            for button in [chaptersButton, upNextButton] {
                button.layer?.backgroundColor = button.state == .on ? NSColor.labelColor.withAlphaComponent(0.105).cgColor : nil
            }
            for button in [repeatButton, shuffleButton, autoAdvanceButton] {
                button.layer?.backgroundColor = button.state == .on ? UpNextMaterial.tint(0.14).cgColor : nil
            }
            footerDivider.layer?.backgroundColor = NSColor.separatorColor.cgColor
            insertionLine.layer?.backgroundColor = UpNextMaterial.accent.cgColor
        }
    }

    func show(_ list: UpNextList) {
        guard list != self.list else { return }
        dismissRowMenu()
        if drag != nil {
            drag = nil
            onDragInvalidated?()
        }
        let selection = self.list.row(at: tableView.selectedRow)
        let resetArtwork = self.list.nowPlaying?.source != list.nowPlaying?.source ||
            self.list.nowPlaying?.unavailableReason != list.nowPlaying?.unavailableReason
        // Removing or moving other rows is no new item: it leaves the list where the
        // viewer scrolled it.
        let anotherItem = resetArtwork || (self.list.currentIndex != list.currentIndex
            && self.list.rows.map(\.source) == list.rows.map(\.source))
        let reveals = anotherItem || showsCurrentRow
        self.list = list
        queueRevision &+= 1
        if resetArtwork { showArtwork(nil, for: nil) }
        refreshQueue()
        if let selection,
           let row = list.rows.firstIndex(where: { $0.index == selection.index && $0.source == selection.source }),
           list.heading != nil {
            tableView.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        } else {
            tableView.deselectAll(nil)
        }
        if reveals { revealCurrentRow() }
    }

    /// The playing item's whole row is in sight, or there is no list yet to scroll.
    private var showsCurrentRow: Bool {
        guard let row = list.currentIndex, row < tableView.numberOfRows else { return true }
        let seen = scrollView.documentVisibleRect
        let rect = tableView.rect(ofRow: row)
        return rect.minY >= seen.minY - 1 && rect.maxY <= seen.maxY + 1
    }

    /// The list names what plays by its own row alone, so that row comes into sight
    /// when the list opens and when another item starts, as on Linux.
    func revealCurrentRow() {
        guard selectedTab == .upNext, let row = list.currentIndex, row < tableView.numberOfRows else { return }
        // The Music window gives the panel its height only while it is open, and the
        // height decides how tall the rows are.
        (window?.contentView ?? self).layoutSubtreeIfNeeded()
        tableView.scrollRowToVisible(row)
    }

    func showChapters(_ view: ChaptersView, source: MediaSource? = nil, guestQueue: Bool = false,
                      thumbnails: BookmarkThumbnails? = nil, previews: ChapterPreviews = ChapterPreviews()) {
        chaptersPane.show(view, source: source, guestQueue: guestQueue, thumbnails: thumbnails, previews: previews)
    }

    func showBookmarkError(_ message: String?) {
        chaptersPane.showBookmarkError(message)
    }

    func select(_ tab: Tab) {
        guard tab != selectedTab else { refreshTabs(); return }
        dismissRowMenu()
        if tab == .chapters, window?.firstResponder === tableView {
            window?.makeFirstResponder(chaptersButton)
        }
        selectedTab = tab
        refreshTabs()
        revealCurrentRow()
        onTabChange?(tab)
        if tab == .chapters { onSelectChapters?() }
    }

    func returnFocus() {
        guard let window, let responder = window.firstResponder as? NSView, responder.isDescendant(of: self) else { return }
        _ = window.makeFirstResponder(focusReturn)
    }

    private func refreshTabs() {
        let buttons: [(Tab, NSButton)] = [(.chapters, chaptersButton), (.upNext, upNextButton)]
        for (tab, button) in buttons {
            let selected = tab == selectedTab
            button.state = selected ? .on : .off
            button.contentTintColor = selected ? UpNextMaterial.ink : UpNextMaterial.muted
            button.attributedTitle = NSAttributedString(string: button.title, attributes: [
                .font: NSFont.systemFont(ofSize: 14, weight: selected ? .semibold : .medium),
                .foregroundColor: selected ? UpNextMaterial.ink : UpNextMaterial.muted,
            ])
        }
        updateLayerColors()
        chaptersPane.isHidden = selectedTab != .chapters
        queue.isHidden = selectedTab != .upNext
        refreshSaveButton()
    }

    private func refreshSaveButton() {
        saveToLibraryButton.isHidden = selectedTab != .upNext || !librarySavingAllowed || onSaveToLibrary == nil
        saveWidth.constant = saveToLibraryButton.isHidden ? 0 : 28
        saveToLibraryButton.isEnabled = list.nowPlaying != nil && !list.scanning
    }

    override func layout() {
        // At minimum window height the card or the heading would push the
        // queue or the Add Files action behind the footer.
        let needsCompact = bounds.height < 270
        let rowsResize = compact != needsCompact
        if rowsResize {
            compact = needsCompact
            tableView.rowHeight = compact ? 40 : 48
            NSLayoutConstraint.deactivate(compact ? fullLayout : compactLayout)
            NSLayoutConstraint.activate(compact ? compactLayout : fullLayout)
            updateSummaryVisibility()
        }
        // 48 for the tabs, 42 for a row including spacing, 6 above the footer.
        let hideFooter = bounds.height < 140 && list.heading != nil
        if footerBar.isHidden != hideFooter {
            footerBar.isHidden = hideFooter
            footerHeight.constant = hideFooter ? 0 : 44
        }
        let previousHeight = scrollView.bounds.height
        super.layout()
        queue.layoutSubtreeIfNeeded()
        if selectedTab == .upNext, rowsResize || scrollView.bounds.height < previousHeight,
           let row = list.currentIndex, row < tableView.numberOfRows {
            // The table still has its rows at their former height, and would scroll to the wrong place.
            if rowsResize { tableView.tile() }
            tableView.scrollRowToVisible(row)
        }
    }

    /// The card says what is playing where there is no list to say it.
    private func updateSummaryVisibility() {
        nowPlayingCard.isHidden = compact || list.heading != nil || list.nowPlaying == nil
        headingLabel.isHidden = compact || list.heading == nil
        emptyDetail.isHidden = compact || list.heading != nil
    }

    func showArtwork(_ image: CGImage?, for source: MediaSource?) {
        guard source == nil || source == list.nowPlaying?.source else { return }
        let unavailable = list.nowPlaying?.unavailableReason != nil
        let previous = currentRowPoster
        if let image, source != nil, !unavailable {
            artworkWidth.constant = image.width > image.height ? 80 : 46
            nowPlayingIcon.image = NSImage(cgImage: image, size: NSSize(width: image.width, height: image.height))
            nowPlayingIcon.contentTintColor = nil
            currentRowPoster = (source?.isYouTubeVideoPage == true || source?.isJellyfinStream == true) ? nowPlayingIcon.image : nil
        } else {
            artworkWidth.constant = 32
            nowPlayingIcon.image = UpNextMaterial.symbol(unavailable ? "exclamationmark.triangle" : "waveform", size: 22)
            nowPlayingIcon.contentTintColor = UpNextMaterial.link
            currentRowPoster = nil
        }
        // A short panel hides the summary. Update an already visible row
        // too, without rebuilding the list or disturbing selection.
        guard previous !== currentRowPoster, let index = list.currentIndex,
              index < tableView.numberOfRows, list.nowPlaying?.isCurrent == true, !unavailable,
              let cell = tableView.view(atColumn: 0, row: index, makeIfNecessary: false) as? UpNextCellView else { return }
        cell.showCurrentArtwork(currentRowPoster)
    }

    private func refreshQueue() {
        let now = list.nowPlaying
        updateSummaryVisibility()
        nowPlayingState.stringValue = now?.unavailableReason == nil ? "Now playing" : "Up Next"
        nowPlayingTitle.stringValue = now?.displayTitle ?? ""
        nowPlayingCard.toolTip = now?.toolTip
        headingLabel.stringValue = list.heading ?? ""
        scrollView.isHidden = list.heading == nil
        needsLayout = true
        emptyLabel.isHidden = list.heading != nil
        addFilesButton.isHidden = list.heading != nil
        emptyLabel.stringValue = list.scanning ? "Scanning folder…" : "Just this file"
        emptyDetail.stringValue = "Add files to build a queue."
        refreshFooter()
        showInsertion(before: nil)
        tableView.reloadData()
    }

    private func refreshFooter() {
        let repeatActive = list.repeat != .off
        let repeatTitle: String
        let repeatValue: String
        switch list.repeat {
        case .off:
            repeatTitle = "Repeat: Off"
            repeatValue = "Off"
            repeatButton.image = UpNextMaterial.symbol("repeat", size: 12)
        case .one:
            repeatTitle = "Repeat: One"
            repeatValue = "One"
            repeatButton.image = UpNextMaterial.symbol("repeat.1", size: 12)
        case .all:
            repeatTitle = "Repeat: All"
            repeatValue = "All"
            repeatButton.image = UpNextMaterial.symbol("repeat", size: 12)
        }
        styleFooterToggle(repeatButton, active: repeatActive, label: repeatTitle, value: repeatValue)
        styleFooterToggle(shuffleButton, active: list.shuffle,
                          label: list.shuffle ? "Shuffle: On" : "Shuffle: Off",
                          value: list.shuffle ? "On" : "Off")
        styleFooterToggle(autoAdvanceButton, active: list.autoAdvance,
                          label: list.autoAdvance ? "Auto-advance: On" : "Auto-advance: Off",
                          value: list.autoAdvance ? "On" : "Off")

        refreshSaveButton()
        saveM3uButton.isEnabled = list.canSavePlaylist
        updateLayerColors()
    }

    private func styleFooterToggle(_ button: NSButton, active: Bool, label: String, value: String) {
        button.state = active ? .on : .off
        button.contentTintColor = active ? UpNextMaterial.link : UpNextMaterial.muted
        button.toolTip = label
        button.setAccessibilityLabel(label)
        button.setAccessibilityValue(value)
    }

    // MARK: Rows and actions

    func numberOfRows(in tableView: NSTableView) -> Int { list.heading == nil ? 0 : list.rows.count }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        let cell = tableView.makeView(withIdentifier: UpNextCellView.reuseIdentifier, owner: self) as? UpNextCellView
            ?? UpNextCellView()
        cell.show(list.rows[row])
        if row == list.currentIndex, let currentRowPoster {
            cell.showCurrentArtwork(currentRowPoster)
        }
        let revision = queueRevision
        cell.onActions = { [weak self, weak cell] in
            guard let self, let cell, revision == self.queueRevision else { return }
            self.showRowMenu(forRow: row, anchoredTo: cell.actions)
        }
        if list.rows[row].unavailableReason != nil {
            cell.onRetry = { [weak self, weak cell] in
                guard let self, let cell, revision == self.queueRevision,
                      self.selectedTab == .upNext, self.tableView.row(for: cell) == row else { return }
                self.handle(.activate, row: row)
            }
        }
        return cell
    }

    func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
        let view = UpNextRowView()
        view.isCurrent = list.rows[row].isCurrent
        return view
    }

    @discardableResult
    func dismissRowMenu() -> Bool {
        guard let rowMenu else { return false }
        rowMenu.removeFromSuperview()
        self.rowMenu = nil
        return true
    }

    func dismissRowMenu(outside windowPoint: NSPoint) -> Bool {
        guard let rowMenu, !rowMenu.bounds.contains(rowMenu.convert(windowPoint, from: nil)) else {
            return false
        }
        return dismissRowMenu()
    }

    private func showRowMenu(forRow row: Int, anchoredTo anchor: NSView) {
        dismissRowMenu()
        let items = menuItems(forRow: row)
        guard !items.isEmpty else { return }
        let width: CGFloat = 204
        let rowHeight = min(28, max(20, floor((bounds.height - 20) / CGFloat(items.count))))
        let height = CGFloat(items.count) * rowHeight + 10
        let rect = anchor.convert(anchor.bounds, to: self)
        let menu = PalettePanel(fill: .windowBackgroundColor, border: .separatorColor, radius: 10)
        let fitsBelow = rect.minY - height >= 5
        let origin = fitsBelow ? rect.minY - height : min(rect.maxY, bounds.height - height - 5)
        menu.frame = NSRect(x: max(5, rect.maxX - width), y: max(5, origin), width: width, height: height)
        menu.setAccessibilityElement(true)
        menu.setAccessibilityRole(.group)
        menu.setAccessibilityLabel("Queue actions")
        for (index, item) in items.enumerated() {
            let button = CommandPopoverRow(title: item.title, hints: [], checked: false, enabled: item.isEnabled,
                                           hasPage: false, accessibilityLabel: nil) { [weak self] in
                self?.dismissRowMenu()
                self?.runMenuItem(item)
            }
            button.symbol = item.image
            button.frame = NSRect(x: 4, y: height - 5 - CGFloat(index + 1) * rowHeight,
                                  width: width - 8, height: rowHeight)
            menu.addSubview(button)
        }
        rowMenu = menu
        addSubview(menu, positioned: .above, relativeTo: queue)
    }

    func makeMenu(forRow row: Int) -> NSMenu {
        let menu = NSMenu(title: "Queue actions")
        menu.autoenablesItems = false
        for item in menuItems(forRow: row) { menu.addItem(item) }
        return menu
    }

    func menuItems(forRow row: Int) -> [NSMenuItem] {
        guard let entry = list.row(at: row) else { return [] }
        let retry = entry.unavailableReason != nil
        let actions = [
            (retry ? "Retry" : "Play", retry ? "arrow.clockwise" : "play.fill", list.activation(ofRow: row)),
            ("Play Next", "text.insert", list.playNext(ofRow: row)),
            ("Move Up", "arrow.up", list.moving(from: row, before: row - 1)),
            ("Move Down", "arrow.down", list.moving(from: row, before: row + 2)),
            ("Remove from Up Next", "minus.circle", list.removal(ofRow: row)),
            ("Clear Queue", "trash", list.clearing),
        ]
        return actions.map { title, symbol, command in
            let item = NSMenuItem(title: title, action: #selector(runMenuItem(_:)), keyEquivalent: "")
            item.image = UpNextMaterial.symbol(symbol)
            item.isEnabled = command != nil
            item.target = self
            if let command { item.representedObject = MenuAction(revision: queueRevision, command: command) }
            return item
        }
    }

    private struct MenuAction {
        let revision: Int
        let command: Command
    }

    @objc private func runMenuItem(_ item: NSMenuItem) {
        guard let action = item.representedObject as? MenuAction, queueRevision == action.revision else { return }
        dispatch?(action.command)
    }

    private func handle(_ key: UpNextKey, row: Int) {
        let command = key == .activate ? list.activation(ofRow: row) : list.removal(ofRow: row)
        if let command { dispatch?(command) }
    }

    @objc private func rowDoubleClicked(_ sender: Any?) {
        if let command = list.activation(ofRow: tableView.clickedRow) { dispatch?(command) }
    }

    @objc private func tabChosen(_ sender: NSButton) {
        select(sender === chaptersButton ? .chapters : .upNext)
    }

    @objc private func addFilesChosen() { onAddFiles?() }
    @objc private func closeChosen() { onClose?() }
    @objc private func repeatChosen() { dispatch?(.playlist(action: .setRepeat(mode: list.nextRepeatMode))) }
    @objc private func shuffleChosen() { dispatch?(.playlist(action: .setShuffle(enabled: !list.shuffle, seed: nil))) }
    @objc private func autoAdvanceChosen() { dispatch?(.playlist(action: .setAutoAdvance(enabled: !list.autoAdvance))) }
    @objc private func saveToLibraryChosen() {
        if librarySavingAllowed && !saveToLibraryButton.isHidden && saveToLibraryButton.isEnabled { onSaveToLibrary?() }
    }
    @objc private func savePlaylistChosen() { onSavePlaylist?() }

    // MARK: Layout

    private func build() {
        clipsToBounds = true
        backdrop.installBackdrop()
        backdrop.translatesAutoresizingMaskIntoConstraints = false
        addSubview(backdrop)
        NSLayoutConstraint.activate([
            backdrop.leadingAnchor.constraint(equalTo: leadingAnchor),
            backdrop.topAnchor.constraint(equalTo: topAnchor),
            backdrop.bottomAnchor.constraint(equalTo: bottomAnchor),
            backdrop.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])

        let tabs = NSView()
        for button in [chaptersButton, upNextButton] {
            button.setButtonType(.pushOnPushOff)
            button.isBordered = false
            button.wantsLayer = true
            button.layer?.cornerRadius = 15
            button.layer?.cornerCurve = .continuous
            button.image = UpNextMaterial.symbol(button === chaptersButton ? "film.stack" : "text.line.first.and.arrowtriangle.forward")
            button.imagePosition = .imageLeading
            button.imageHugsTitle = true
            button.target = self
            button.action = #selector(tabChosen(_:))
            button.translatesAutoresizingMaskIntoConstraints = false
            tabs.addSubview(button)
        }
        saveToLibraryButton.contentTintColor = UpNextMaterial.ink
        saveToLibraryButton.target = self
        saveToLibraryButton.action = #selector(saveToLibraryChosen)
        closeButton.contentTintColor = UpNextMaterial.muted
        closeButton.target = self
        closeButton.action = #selector(closeChosen)

        buildRows()
        buildFooter()
        nowPlayingIcon.wantsLayer = true
        nowPlayingIcon.layer?.cornerRadius = 8
        nowPlayingIcon.layer?.cornerCurve = .continuous
        nowPlayingIcon.layer?.masksToBounds = true
        nowPlayingIcon.imageScaling = .scaleProportionallyUpOrDown
        nowPlayingIcon.setAccessibilityElement(false)
        showArtwork(nil, for: nil)
        nowPlayingTitle.font = .systemFont(ofSize: 14, weight: .semibold)
        emptyDetail.textColor = UpNextMaterial.muted
        emptyDetail.font = .systemFont(ofSize: 12)
        addFilesButton.font = .systemFont(ofSize: 12, weight: .semibold)
        addFilesButton.target = self
        addFilesButton.action = #selector(addFilesChosen)

        for view in [tabs, saveToLibraryButton, closeButton, queue, chaptersPane] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        for view in [nowPlayingCard, headingLabel, scrollView, emptyLabel, emptyDetail, addFilesButton, footerBar] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            queue.addSubview(view)
        }
        for view in [nowPlayingIcon, nowPlayingTitle, nowPlayingState] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            nowPlayingCard.addSubview(view)
        }
        let nowPlayingHeight = nowPlayingCard.heightAnchor.constraint(equalToConstant: 66)
        nowPlayingHeight.priority = .dragThatCannotResizeWindow
        let scrollBottom = scrollView.bottomAnchor.constraint(equalTo: footerBar.topAnchor, constant: -6)
        scrollBottom.priority = .dragThatCannotResizeWindow
        footerHeight.priority = .dragThatCannotResizeWindow
        scrollView.setContentCompressionResistancePriority(.dragThatCannotResizeWindow, for: .vertical)
        queue.clipsToBounds = true
        NSLayoutConstraint.activate([
            tabs.topAnchor.constraint(equalTo: topAnchor, constant: 10),
            tabs.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            chaptersButton.leadingAnchor.constraint(equalTo: tabs.leadingAnchor),
            chaptersButton.topAnchor.constraint(equalTo: tabs.topAnchor),
            chaptersButton.bottomAnchor.constraint(equalTo: tabs.bottomAnchor),
            chaptersButton.heightAnchor.constraint(equalToConstant: 30),
            upNextButton.leadingAnchor.constraint(equalTo: chaptersButton.trailingAnchor, constant: 4),
            upNextButton.widthAnchor.constraint(equalTo: chaptersButton.widthAnchor),
            upNextButton.topAnchor.constraint(equalTo: chaptersButton.topAnchor),
            upNextButton.bottomAnchor.constraint(equalTo: chaptersButton.bottomAnchor),
            upNextButton.trailingAnchor.constraint(equalTo: tabs.trailingAnchor),
            closeButton.centerYAnchor.constraint(equalTo: tabs.centerYAnchor),
            closeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            saveToLibraryButton.leadingAnchor.constraint(equalTo: tabs.trailingAnchor, constant: 4),
            saveToLibraryButton.trailingAnchor.constraint(equalTo: closeButton.leadingAnchor, constant: -4),
            saveWidth,
            saveToLibraryButton.heightAnchor.constraint(equalToConstant: 28),
            saveToLibraryButton.centerYAnchor.constraint(equalTo: tabs.centerYAnchor),
            closeButton.widthAnchor.constraint(equalToConstant: 28),
            closeButton.heightAnchor.constraint(equalToConstant: 28),

            queue.topAnchor.constraint(equalTo: tabs.bottomAnchor, constant: 8),
            queue.leadingAnchor.constraint(equalTo: leadingAnchor),
            queue.trailingAnchor.constraint(equalTo: trailingAnchor),
            queue.bottomAnchor.constraint(equalTo: bottomAnchor),
            chaptersPane.topAnchor.constraint(equalTo: queue.topAnchor),
            chaptersPane.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 6),
            chaptersPane.trailingAnchor.constraint(equalTo: queue.trailingAnchor, constant: -6),
            chaptersPane.bottomAnchor.constraint(equalTo: queue.bottomAnchor, constant: -6),

            nowPlayingCard.topAnchor.constraint(equalTo: queue.topAnchor),
            nowPlayingCard.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 14),
            nowPlayingCard.trailingAnchor.constraint(equalTo: queue.trailingAnchor, constant: -14),
            nowPlayingHeight,
            nowPlayingIcon.leadingAnchor.constraint(equalTo: nowPlayingCard.leadingAnchor, constant: 12),
            nowPlayingIcon.centerYAnchor.constraint(equalTo: nowPlayingCard.centerYAnchor),
            artworkWidth,
            nowPlayingIcon.heightAnchor.constraint(equalToConstant: 46),
            nowPlayingTitle.leadingAnchor.constraint(equalTo: nowPlayingIcon.trailingAnchor, constant: 10),
            nowPlayingTitle.trailingAnchor.constraint(equalTo: nowPlayingCard.trailingAnchor, constant: -10),
            nowPlayingState.leadingAnchor.constraint(equalTo: nowPlayingTitle.leadingAnchor),
            nowPlayingState.topAnchor.constraint(equalTo: nowPlayingCard.topAnchor, constant: 9),
            nowPlayingTitle.topAnchor.constraint(equalTo: nowPlayingState.bottomAnchor, constant: 2),

            // A heading and the card are never shown together.
            headingLabel.topAnchor.constraint(equalTo: queue.topAnchor, constant: 2),
            headingLabel.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 20),
            headingLabel.trailingAnchor.constraint(lessThanOrEqualTo: queue.trailingAnchor, constant: -14),
            scrollView.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 8),
            scrollView.trailingAnchor.constraint(equalTo: queue.trailingAnchor, constant: -8),
            scrollBottom,

            footerBar.leadingAnchor.constraint(equalTo: queue.leadingAnchor),
            footerBar.trailingAnchor.constraint(equalTo: queue.trailingAnchor),
            footerBar.bottomAnchor.constraint(equalTo: queue.bottomAnchor),
            footerHeight,

            emptyLabel.leadingAnchor.constraint(equalTo: nowPlayingCard.leadingAnchor),
            emptyDetail.topAnchor.constraint(equalTo: emptyLabel.bottomAnchor, constant: 4),
            emptyDetail.leadingAnchor.constraint(equalTo: emptyLabel.leadingAnchor),
            emptyDetail.trailingAnchor.constraint(equalTo: nowPlayingCard.trailingAnchor),
        ])
        fullLayout = [
            scrollView.topAnchor.constraint(equalTo: headingLabel.bottomAnchor, constant: 4),
            emptyLabel.topAnchor.constraint(equalTo: nowPlayingCard.bottomAnchor, constant: 18),
            addFilesButton.topAnchor.constraint(equalTo: emptyDetail.bottomAnchor, constant: 8),
            addFilesButton.leadingAnchor.constraint(equalTo: emptyLabel.leadingAnchor),
        ]
        compactLayout = [
            scrollView.topAnchor.constraint(equalTo: queue.topAnchor),
            addFilesButton.topAnchor.constraint(equalTo: queue.topAnchor),
            addFilesButton.trailingAnchor.constraint(equalTo: nowPlayingCard.trailingAnchor),
            emptyLabel.centerYAnchor.constraint(equalTo: addFilesButton.centerYAnchor),
        ]
        NSLayoutConstraint.activate(fullLayout)
    }

    private func buildFooter() {
        footerDivider.wantsLayer = true
        for (button, symbol, action) in [
            (repeatButton, "repeat", #selector(repeatChosen)),
            (shuffleButton, "shuffle", #selector(shuffleChosen)),
            (autoAdvanceButton, "forward.end", #selector(autoAdvanceChosen)),
        ] {
            button.isBordered = false
            button.image = UpNextMaterial.symbol(symbol, size: 12)
            button.imagePosition = .imageOnly
            button.wantsLayer = true
            button.layer?.cornerRadius = 7
            button.target = self
            button.action = action
        }
        saveM3uButton.bezelStyle = .rounded
        saveM3uButton.controlSize = .small
        saveM3uButton.toolTip = "Save playlist as .m3u"
        saveM3uButton.setAccessibilityLabel("Save .m3u")
        saveM3uButton.target = self
        saveM3uButton.action = #selector(savePlaylistChosen)

        for view in [footerDivider, repeatButton, shuffleButton, autoAdvanceButton, saveM3uButton] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            footerBar.addSubview(view)
        }
        NSLayoutConstraint.activate([
            footerDivider.topAnchor.constraint(equalTo: footerBar.topAnchor),
            footerDivider.leadingAnchor.constraint(equalTo: footerBar.leadingAnchor, constant: 14),
            footerDivider.trailingAnchor.constraint(equalTo: footerBar.trailingAnchor, constant: -14),
            footerDivider.heightAnchor.constraint(equalToConstant: 1),

            repeatButton.leadingAnchor.constraint(equalTo: footerBar.leadingAnchor, constant: 14),
            repeatButton.centerYAnchor.constraint(equalTo: footerBar.centerYAnchor, constant: 1),
            repeatButton.widthAnchor.constraint(equalToConstant: 30),
            repeatButton.heightAnchor.constraint(equalToConstant: 30),

            shuffleButton.leadingAnchor.constraint(equalTo: repeatButton.trailingAnchor, constant: 6),
            shuffleButton.centerYAnchor.constraint(equalTo: repeatButton.centerYAnchor),
            shuffleButton.widthAnchor.constraint(equalToConstant: 30),
            shuffleButton.heightAnchor.constraint(equalToConstant: 30),

            autoAdvanceButton.leadingAnchor.constraint(equalTo: shuffleButton.trailingAnchor, constant: 6),
            autoAdvanceButton.centerYAnchor.constraint(equalTo: repeatButton.centerYAnchor),
            autoAdvanceButton.widthAnchor.constraint(equalToConstant: 30),
            autoAdvanceButton.heightAnchor.constraint(equalToConstant: 30),

            saveM3uButton.trailingAnchor.constraint(equalTo: footerBar.trailingAnchor, constant: -14),
            saveM3uButton.centerYAnchor.constraint(equalTo: repeatButton.centerYAnchor),
            saveM3uButton.heightAnchor.constraint(equalToConstant: 28),
            saveM3uButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 78),
        ])
    }

    private func buildRows() {
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("item"))
        column.resizingMask = .autoresizingMask
        tableView.addTableColumn(column)
        tableView.headerView = nil
        tableView.style = .plain
        tableView.backgroundColor = .clear
        tableView.rowHeight = 48
        tableView.intercellSpacing = NSSize(width: 0, height: 2)
        tableView.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        tableView.allowsMultipleSelection = false
        tableView.focusRingType = .none
        tableView.setAccessibilityLabel("Up Next items")
        tableView.dataSource = self
        tableView.delegate = self
        tableView.target = self
        tableView.doubleAction = #selector(rowDoubleClicked(_:))
        tableView.onKey = { [weak self] key, row in self?.handle(key, row: row) }
        tableView.forward = { [weak self] event in self?.focusReturn?.keyDown(with: event) }
        tableView.menuForRow = { [weak self] in self?.makeMenu(forRow: $0) }
        tableView.onDragExit = { [weak self] in self?.showInsertion(before: nil) }
        tableView.registerForDraggedTypes([Self.reorderType])
        tableView.setDraggingSourceOperationMask(.move, forLocal: true)
        tableView.draggingDestinationFeedbackStyle = .none
        scrollView.documentView = tableView
        scrollView.drawsBackground = false
        scrollView.hasVerticalScroller = true
        scrollView.autohidesScrollers = true
        insertionLine.wantsLayer = true
        insertionLine.layer?.cornerRadius = 1
        insertionLine.isHidden = true
        scrollView.contentView.addSubview(insertionLine, positioned: .above, relativeTo: tableView)
    }
}
