import AppKit

/// A single side panel with Chapters and Up Next tabs.
final class UpNextPanel: NSView, NSTableViewDataSource, NSTableViewDelegate {
    enum Tab: Int { case chapters, upNext }

    var dispatch: ((Command) -> Void)? {
        didSet { chaptersPane.dispatch = dispatch }
    }
    var onClose: (() -> Void)?
    var onAddFiles: (() -> Void)?
    var onSavePlaylist: (() -> Void)?
    var onDragInvalidated: (() -> Void)?
    var onResizeWidth: ((CGFloat, Bool) -> Void)?
    weak var focusReturn: NSView? {
        didSet { chaptersPane.focusReturn = focusReturn }
    }

    private(set) var list = UpNextList()
    private(set) var selectedTab: Tab = .chapters
    var chaptersView: ChaptersView { chaptersPane.view }
    let chaptersPane = ChaptersPane()
    let chaptersButton = NSButton(title: "Chapters", target: nil, action: nil)
    let upNextButton = NSButton(title: "Up Next", target: nil, action: nil)
    let closeButton = TransportOverlay.iconButton("xmark", "Close Chapters & Up Next")
    let nowPlayingCard = UpNextCardView()
    let nowPlayingTitle = UpNextMaterial.label(size: 12.5, weight: .semibold, color: UpNextMaterial.link)
    let nowPlayingState = UpNextMaterial.label("NOW PLAYING", size: 10.5, weight: .semibold, color: UpNextMaterial.accent)
    let headingLabel = UpNextMaterial.label(size: 11, weight: .semibold, color: UpNextMaterial.muted)
    let emptyLabel = UpNextMaterial.label("Just this file", size: 13, weight: .semibold)
    let addFilesButton = AccentButton(label: "Add files…", target: nil, action: nil)
    let repeatButton = NSButton(title: "", target: nil, action: nil)
    let shuffleButton = NSButton(title: "", target: nil, action: nil)
    let autoAdvanceButton = NSButton(title: "", target: nil, action: nil)
    let saveM3uButton = NSButton(title: "Save .m3u", target: nil, action: nil)
    let tableView = UpNextTableView()
    let insertionLine = NSView()

    private let queue = NSView()
    private let footerBar = NSView()
    private let footerDivider = NSView()
    private let emptyDetail = NSTextField(wrappingLabelWithString: "")
    private let nowPlayingIcon = UpNextThumbnail()
    private let scrollView = NSScrollView()
    let resizeHandle = SidePanelResizeHandle()
    private(set) var rowMenu: NSView?
    private var rowMenuItems: [NSMenuItem] = []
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

    override func draw(_ dirtyRect: NSRect) {
        // Extend the shape past the right edge so only its left corners are rounded.
        let rect = NSRect(x: 0.5, y: 0.5, width: bounds.width + 12, height: bounds.height - 1)
        let body = NSBezierPath(roundedRect: rect, xRadius: 12, yRadius: 12)
        UpNextMaterial.paper.setFill()
        body.fill()
        NSColor.black.withAlphaComponent(0.12).setStroke()
        body.stroke()
    }

    func show(_ list: UpNextList) {
        guard list != self.list else { return }
        dismissRowMenu()
        if drag != nil {
            drag = nil
            onDragInvalidated?()
        }
        let selection = self.list.row(at: tableView.selectedRow)
        self.list = list
        refreshQueue()
        if let selection,
           let row = list.rows.firstIndex(where: { $0.index == selection.index && $0.source == selection.source }),
           list.heading != nil {
            tableView.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        } else {
            tableView.deselectAll(nil)
        }
    }

    func showChapters(_ view: ChaptersView, source: MediaSource? = nil, frameSource: String? = nil,
                      thumbnails: BookmarkThumbnails? = nil) {
        chaptersPane.show(view, source: source, frameSource: frameSource, thumbnails: thumbnails)
    }

    func showBookmarkError(_ message: String?) {
        chaptersPane.showBookmarkError(message)
    }

    func select(_ tab: Tab) {
        guard tab != selectedTab else { refreshTabs(); return }
        dismissRowMenu()
        chaptersPane.hideTitlePopover()
        if tab == .chapters, window?.firstResponder === tableView {
            window?.makeFirstResponder(chaptersButton)
        }
        selectedTab = tab
        refreshTabs()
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
            button.layer?.backgroundColor = selected ? NSColor.white.withAlphaComponent(0.96).cgColor : nil
            button.contentTintColor = selected ? UpNextMaterial.link : UpNextMaterial.muted
            button.attributedTitle = NSAttributedString(string: button.title, attributes: [
                .font: NSFont.systemFont(ofSize: 12.5, weight: .semibold),
                .foregroundColor: selected ? UpNextMaterial.link : UpNextMaterial.muted,
            ])
        }
        chaptersPane.isHidden = selectedTab != .chapters
        queue.isHidden = selectedTab != .upNext
    }

    private func refreshQueue() {
        let now = list.nowPlaying
        nowPlayingCard.isHidden = now == nil
        nowPlayingTitle.stringValue = now?.title ?? ""
        nowPlayingIcon.image = now.flatMap { UpNextMaterial.symbol($0.source.kind == .url ? "network" : "video") }
        nowPlayingCard.toolTip = now?.location
        headingLabel.stringValue = list.heading ?? ""
        headingLabel.isHidden = list.heading == nil
        scrollView.isHidden = list.heading == nil
        emptyLabel.isHidden = list.heading != nil
        emptyDetail.isHidden = list.heading != nil
        addFilesButton.isHidden = list.heading != nil
        emptyLabel.stringValue = list.scanning ? "Scanning folder…" : "Just this file"
        emptyDetail.stringValue = now?.source.kind == .url
            ? "Single URL — no folder. Add files to build a queue."
            : "Add files to build a queue."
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

        saveM3uButton.isEnabled = list.canSavePlaylist
        saveM3uButton.alphaValue = list.canSavePlaylist ? 1.0 : 0.45
        saveM3uButton.attributedTitle = NSAttributedString(string: "Save .m3u", attributes: [
            .font: NSFont.systemFont(ofSize: 11.5, weight: .semibold),
            .foregroundColor: list.canSavePlaylist ? UpNextMaterial.ink : UpNextMaterial.muted,
        ])
    }

    private func styleFooterToggle(_ button: NSButton, active: Bool, label: String, value: String) {
        button.state = active ? .on : .off
        button.contentTintColor = active ? UpNextMaterial.link : UpNextMaterial.muted
        button.layer?.backgroundColor = active ? UpNextMaterial.tint(0.14).cgColor : nil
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
        cell.onActions = { [weak self, weak cell] in
            guard let self, let cell else { return }
            self.showRowMenu(forRow: row, anchoredTo: cell.actions)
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
        rowMenuItems.removeAll()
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
        let width: CGFloat = 178
        let height = CGFloat(items.count) * 26 + 12
        let rect = anchor.convert(anchor.bounds, to: self)
        let menu = PalettePanel(fill: UpNextMaterial.paper, border: NSColor.black.withAlphaComponent(0.14), radius: 8)
        menu.frame = NSRect(x: max(4, rect.maxX - width), y: max(6, rect.minY - height),
                            width: width, height: height)
        menu.setAccessibilityElement(true)
        menu.setAccessibilityRole(.group)
        menu.setAccessibilityLabel("Queue actions")
        for (index, item) in items.enumerated() {
            let button = NSButton(title: item.title, target: self, action: #selector(rowMenuButtonChosen(_:)))
            button.frame = NSRect(x: 8, y: height - 32 - CGFloat(index) * 26, width: width - 16, height: 26)
            button.alignment = .left
            button.isBordered = false
            button.isEnabled = item.isEnabled
            button.contentTintColor = item.isEnabled ? UpNextMaterial.ink : UpNextMaterial.muted
            button.tag = index
            menu.addSubview(button)
        }
        rowMenuItems = items
        rowMenu = menu
        addSubview(menu, positioned: .above, relativeTo: queue)
    }

    @objc private func rowMenuButtonChosen(_ button: NSButton) {
        guard rowMenuItems.indices.contains(button.tag) else { return }
        let item = rowMenuItems[button.tag]
        dismissRowMenu()
        runMenuItem(item)
    }

    func makeMenu(forRow row: Int) -> NSMenu {
        let menu = NSMenu(title: "Queue actions")
        menu.autoenablesItems = false
        for item in menuItems(forRow: row) { menu.addItem(item) }
        return menu
    }

    func menuItems(forRow row: Int) -> [NSMenuItem] {
        guard list.row(at: row) != nil else { return [] }
        let actions = [
            ("Play", list.activation(ofRow: row)),
            ("Play Next", list.playNext(ofRow: row)),
            ("Move Up", list.moving(from: row, before: row - 1)),
            ("Move Down", list.moving(from: row, before: row + 2)),
            ("Remove from Up Next", list.removal(ofRow: row)),
            ("Clear Queue", list.clearing),
        ]
        return actions.map { title, command in
            let item = NSMenuItem(title: title, action: #selector(runMenuItem(_:)), keyEquivalent: "")
            item.isEnabled = command != nil
            item.target = self
            if let command { item.representedObject = MenuAction(rows: list.rows, command: command) }
            return item
        }
    }

    private struct MenuAction {
        let rows: [UpNextRow]
        let command: Command
    }

    @objc private func runMenuItem(_ item: NSMenuItem) {
        guard let action = item.representedObject as? MenuAction, list.rows == action.rows else { return }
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
    @objc private func savePlaylistChosen() { onSavePlaylist?() }

    // MARK: Layout

    private func build() {
        let tabs = NSView()
        tabs.wantsLayer = true
        tabs.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.08).cgColor
        tabs.layer?.cornerRadius = 8
        for button in [chaptersButton, upNextButton] {
            button.setButtonType(.pushOnPushOff)
            button.isBordered = false
            button.wantsLayer = true
            button.layer?.cornerRadius = 6
            button.target = self
            button.action = #selector(tabChosen(_:))
            button.translatesAutoresizingMaskIntoConstraints = false
            tabs.addSubview(button)
            button.widthAnchor.constraint(equalToConstant: 85).isActive = true
        }
        closeButton.contentTintColor = UpNextMaterial.muted
        closeButton.target = self
        closeButton.action = #selector(closeChosen)

        buildRows()
        buildFooter()
        nowPlayingIcon.contentTintColor = NSColor.black.withAlphaComponent(0.58)
        emptyDetail.textColor = UpNextMaterial.muted
        emptyDetail.font = .systemFont(ofSize: 12)
        addFilesButton.font = .systemFont(ofSize: 12, weight: .semibold)
        addFilesButton.target = self
        addFilesButton.action = #selector(addFilesChosen)

        for view in [tabs, closeButton, queue, chaptersPane, resizeHandle] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        resizeHandle.onDrag = { [weak self] deltaX, finished in
            guard let self else { return }
            self.chaptersPane.hideTitlePopover()
            self.onResizeWidth?(self.bounds.width - deltaX, finished)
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
        let footerHeight = footerBar.heightAnchor.constraint(equalToConstant: 44)
        footerHeight.priority = .dragThatCannotResizeWindow
        scrollView.setContentCompressionResistancePriority(.dragThatCannotResizeWindow, for: .vertical)
        queue.clipsToBounds = true
        NSLayoutConstraint.activate([
            tabs.topAnchor.constraint(equalTo: topAnchor, constant: 14),
            tabs.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
            chaptersButton.leadingAnchor.constraint(equalTo: tabs.leadingAnchor, constant: 3),
            chaptersButton.topAnchor.constraint(equalTo: tabs.topAnchor, constant: 3),
            chaptersButton.bottomAnchor.constraint(equalTo: tabs.bottomAnchor, constant: -3),
            chaptersButton.heightAnchor.constraint(equalToConstant: 28),
            upNextButton.leadingAnchor.constraint(equalTo: chaptersButton.trailingAnchor),
            upNextButton.topAnchor.constraint(equalTo: chaptersButton.topAnchor),
            upNextButton.bottomAnchor.constraint(equalTo: chaptersButton.bottomAnchor),
            upNextButton.trailingAnchor.constraint(equalTo: tabs.trailingAnchor, constant: -3),
            closeButton.centerYAnchor.constraint(equalTo: tabs.centerYAnchor),
            closeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            closeButton.leadingAnchor.constraint(greaterThanOrEqualTo: tabs.trailingAnchor),

            queue.topAnchor.constraint(equalTo: tabs.bottomAnchor, constant: 12),
            queue.leadingAnchor.constraint(equalTo: leadingAnchor),
            queue.trailingAnchor.constraint(equalTo: trailingAnchor),
            queue.bottomAnchor.constraint(equalTo: bottomAnchor),
            chaptersPane.topAnchor.constraint(equalTo: queue.topAnchor),
            chaptersPane.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 6),
            chaptersPane.trailingAnchor.constraint(equalTo: queue.trailingAnchor, constant: -6),
            chaptersPane.bottomAnchor.constraint(equalTo: queue.bottomAnchor, constant: -6),
            resizeHandle.topAnchor.constraint(equalTo: topAnchor),
            resizeHandle.leadingAnchor.constraint(equalTo: leadingAnchor),
            resizeHandle.bottomAnchor.constraint(equalTo: bottomAnchor),
            resizeHandle.widthAnchor.constraint(equalToConstant: 8),

            nowPlayingCard.topAnchor.constraint(equalTo: queue.topAnchor),
            nowPlayingCard.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 14),
            nowPlayingCard.trailingAnchor.constraint(equalTo: queue.trailingAnchor, constant: -14),
            nowPlayingHeight,
            nowPlayingIcon.leadingAnchor.constraint(equalTo: nowPlayingCard.leadingAnchor, constant: 8),
            nowPlayingIcon.centerYAnchor.constraint(equalTo: nowPlayingCard.centerYAnchor),
            nowPlayingIcon.widthAnchor.constraint(equalTo: nowPlayingCard.widthAnchor, multiplier: 0.42),
            nowPlayingIcon.heightAnchor.constraint(equalToConstant: 34),
            nowPlayingTitle.leadingAnchor.constraint(equalTo: nowPlayingIcon.trailingAnchor, constant: 10),
            nowPlayingTitle.trailingAnchor.constraint(lessThanOrEqualTo: nowPlayingCard.trailingAnchor, constant: -8),
            nowPlayingTitle.bottomAnchor.constraint(equalTo: nowPlayingCard.centerYAnchor, constant: 1),
            nowPlayingState.leadingAnchor.constraint(equalTo: nowPlayingTitle.leadingAnchor),
            nowPlayingState.topAnchor.constraint(equalTo: nowPlayingCard.centerYAnchor, constant: 2),

            headingLabel.topAnchor.constraint(equalTo: nowPlayingCard.bottomAnchor, constant: 15),
            headingLabel.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 20),
            headingLabel.trailingAnchor.constraint(lessThanOrEqualTo: queue.trailingAnchor, constant: -14),
            scrollView.topAnchor.constraint(equalTo: headingLabel.bottomAnchor, constant: 4),
            scrollView.leadingAnchor.constraint(equalTo: queue.leadingAnchor, constant: 8),
            scrollView.trailingAnchor.constraint(equalTo: queue.trailingAnchor, constant: -8),
            scrollBottom,

            footerBar.leadingAnchor.constraint(equalTo: queue.leadingAnchor),
            footerBar.trailingAnchor.constraint(equalTo: queue.trailingAnchor),
            footerBar.bottomAnchor.constraint(equalTo: queue.bottomAnchor),
            footerHeight,

            emptyLabel.topAnchor.constraint(equalTo: nowPlayingCard.bottomAnchor, constant: 18),
            emptyLabel.leadingAnchor.constraint(equalTo: nowPlayingCard.leadingAnchor),
            emptyDetail.topAnchor.constraint(equalTo: emptyLabel.bottomAnchor, constant: 4),
            emptyDetail.leadingAnchor.constraint(equalTo: emptyLabel.leadingAnchor),
            emptyDetail.trailingAnchor.constraint(equalTo: nowPlayingCard.trailingAnchor),
            addFilesButton.topAnchor.constraint(equalTo: emptyDetail.bottomAnchor, constant: 8),
            addFilesButton.leadingAnchor.constraint(equalTo: emptyLabel.leadingAnchor),
        ])
    }

    private func buildFooter() {
        footerDivider.wantsLayer = true
        footerDivider.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.08).cgColor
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
        saveM3uButton.isBordered = false
        saveM3uButton.wantsLayer = true
        saveM3uButton.layer?.cornerRadius = 7
        saveM3uButton.layer?.backgroundColor = NSColor.white.withAlphaComponent(0.75).cgColor
        saveM3uButton.layer?.borderWidth = 1
        saveM3uButton.layer?.borderColor = NSColor.black.withAlphaComponent(0.14).cgColor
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
        tableView.rowHeight = 54
        tableView.intercellSpacing = NSSize(width: 0, height: 4)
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
        insertionLine.layer?.backgroundColor = UpNextMaterial.accent.cgColor
        insertionLine.layer?.cornerRadius = 1
        insertionLine.isHidden = true
        scrollView.contentView.addSubview(insertionLine, positioned: .above, relativeTo: tableView)
    }
}

/// Invisible drag strip on the left edge of `UpNextPanel` for widening/narrowing the side panel.
final class SidePanelResizeHandle: NSView {
    var onDrag: ((CGFloat, Bool) -> Void)?
    private var lastScreenX: CGFloat?

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .resizeLeftRight)
    }

    override func mouseDown(with event: NSEvent) {
        lastScreenX = NSEvent.mouseLocation.x
    }

    override func mouseDragged(with event: NSEvent) {
        let currentX = NSEvent.mouseLocation.x
        let previousX = lastScreenX ?? currentX
        lastScreenX = currentX
        let delta = currentX - previousX
        if abs(delta) > 0.1 {
            onDrag?(delta, false)
        }
    }

    override func mouseUp(with event: NSEvent) {
        if lastScreenX != nil {
            lastScreenX = nil
            onDrag?(0, true)
        }
    }
}
