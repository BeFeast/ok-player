import AppKit

/// The Chapters & Bookmarks tab inside the side panel. Renders the session's projected
/// `ChaptersView` verbatim: embedded chapters with current-chapter highlight, the Detect
/// chapters section for media without chapters, the session's interval markers (a click
/// seeks there), the empty state, and persistent named bookmarks with thumbnails.
final class ChaptersPane: NSView {
    var dispatch: ((Command) -> Void)?
    weak var focusReturn: NSView?

    private(set) var view = ChaptersView()
    private(set) var chapterRows: [ChapterRowView] = []
    private(set) var markerRows: [ChapterRowView] = []
    private(set) var bookmarkRows: [BookmarkRowView] = []
    private(set) var editingBookmarkTime: Double?
    private(set) var errorMessage: String?

    let scrollView = NSScrollView()
    let chaptersHeadingLabel = UpNextMaterial.label(size: 11, weight: .semibold, color: UpNextMaterial.muted)
    let detectionHeadingLabel = UpNextMaterial.label(size: 11, weight: .semibold, color: UpNextMaterial.muted)
    let detectionRow = DetectChaptersRowView()
    let markersHeadingLabel = UpNextMaterial.label(size: 11, weight: .semibold, color: UpNextMaterial.muted)
    let markersCaptionLabel = NSTextField(wrappingLabelWithString: "")
    let emptyBox = EmptyChaptersCardView()
    let emptyLabel = NSTextField(wrappingLabelWithString: "")
    let bookmarksHeadingLabel = UpNextMaterial.label(size: 11, weight: .semibold, color: UpNextMaterial.muted)
    let privacyBanner = NoticeBannerView(tint: NSColor.fromSRGB(0xD97706), symbol: "lock.fill")
    let errorBanner = NoticeBannerView(tint: NSColor.fromSRGB(0xDC2626), symbol: "exclamationmark.triangle.fill")
    let addBookmarkButton = AddBookmarkButton()

    private let documentView = FlippedDocumentView()
    private let stack = NSStackView()
    private let chaptersContainer = NSStackView()
    private let markersContainer = NSStackView()
    private let bookmarksContainer = NSStackView()
    private var activeSourcePath: String?
    var activeFrameSourceForTesting: String? { activeSourcePath }
    private weak var thumbnails: BookmarkThumbnails?
    let titlePopover = ChapterTitlePopover()
    private weak var hoveredRow: ChapterRowView?

    init() {
        super.init(frame: .zero)
        setAccessibilityElement(false)
        build()
        apply()
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
        titlePopover.removeFromSuperview()
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ next: ChaptersView, source: MediaSource?, frameSource: String? = nil, thumbnails: BookmarkThumbnails?) {
        let sourcePath = frameSource ?? (source?.kind == .local ? source?.location : nil)
        let sourceChanged = sourcePath != activeSourcePath
        activeSourcePath = sourcePath
        self.thumbnails = thumbnails
        thumbnails?.setPrivate(next.privateSession)
        thumbnails?.setActiveSource(sourcePath)

        if sourceChanged {
            editingBookmarkTime = nil
            errorMessage = nil
        }
        let previousCurrent = view.currentIndex
        let changed = view != next || sourceChanged
        view = next
        if changed {
            apply()
        }
        if let current = view.currentIndex, current != previousCurrent,
           chapterRows.indices.contains(current) {
            chapterRows[current].scrollToVisible(chapterRows[current].bounds.insetBy(dx: 0, dy: -8))
        }
    }

    func showBookmarkError(_ message: String?) {
        errorMessage = message?.isEmpty == true ? nil : message
        errorBanner.text = errorMessage ?? ""
        errorBanner.isHidden = errorMessage == nil
    }

    func beginRename(at time: Double) {
        editingBookmarkTime = time
        if let row = bookmarkRows.first(where: { abs($0.row.time - time) < 0.01 }) {
            row.beginEditing()
        }
    }

    func commitRename(at time: Double, title: String) {
        editingBookmarkTime = nil
        dispatch?(.chapters(action: .renameBookmark(time: time, title: title)))
    }

    private func apply() {
        chaptersHeadingLabel.stringValue = view.chaptersHeading ?? ""
        chaptersHeadingLabel.isHidden = view.chaptersHeading == nil

        detectionHeadingLabel.stringValue = view.detection?.heading ?? ""
        detectionHeadingLabel.isHidden = view.detection == nil
        detectionRow.show(view.detection)

        emptyLabel.stringValue = view.emptyMessage ?? ""
        emptyBox.isHidden = view.emptyMessage == nil

        rebuildChapters()

        markersHeadingLabel.stringValue = view.markersHeading ?? ""
        markersHeadingLabel.isHidden = view.markersHeading == nil
        markersCaptionLabel.stringValue = view.markersCaption ?? ""
        markersCaptionLabel.isHidden = view.markersCaption == nil
        rebuildMarkers()

        bookmarksHeadingLabel.stringValue = view.bookmarksHeading ?? ""
        bookmarksHeadingLabel.isHidden = !view.bookmarksSupported

        privacyBanner.text = view.privacyNotice ?? ""
        privacyBanner.isHidden = view.privacyNotice == nil

        errorBanner.text = errorMessage ?? ""
        errorBanner.isHidden = errorMessage == nil

        rebuildBookmarks()
        bookmarksContainer.isHidden = !view.bookmarksSupported || view.bookmarks.isEmpty

        addBookmarkButton.isHidden = !view.bookmarksSupported
        addBookmarkButton.alphaValue = view.privateSession ? 0.72 : 1.0
        addBookmarkButton.toolTip = view.privateSession
            ? "Private session — bookmarks won’t be saved"
            : "Save a bookmark at the current position"
    }

    func hideTitlePopover() {
        hoveredRow = nil
        titlePopover.hide()
    }

    func handleRowHover(_ rowView: ChapterRowView, hovered: Bool) {
        if !hovered {
            if hoveredRow === rowView {
                hideTitlePopover()
            }
            return
        }
        guard rowView.isTitleTruncated else {
            if hoveredRow === rowView {
                hideTitlePopover()
            }
            return
        }
        hoveredRow = rowView
        showTitlePopover(for: rowView)
    }

    private func showTitlePopover(for rowView: ChapterRowView) {
        let host: NSView = window?.contentView ?? superview ?? self
        if titlePopover.superview !== host {
            titlePopover.removeFromSuperview()
            host.addSubview(titlePopover)
        }
        titlePopover.show(title: rowView.row.title)
        let size = titlePopover.preferredSize(maxWidth: 360)
        let rowRectInHost = rowView.convert(rowView.bounds, to: host)
        let panelInHost = (superview ?? self).convert((superview ?? self).bounds, to: host)
        let margin: CGFloat = 8

        let x: CGFloat
        let y: CGFloat
        if panelInHost.minX - margin - size.width >= host.bounds.minX + margin {
            // Place cleanly to the left of the side panel, aligned with the row.
            x = panelInHost.minX - margin - size.width
            y = min(max(host.bounds.minY + margin, rowRectInHost.midY - size.height / 2),
                    max(host.bounds.minY + margin, host.bounds.maxY - size.height - margin))
        } else {
            // Fallback when there is no room to the left (e.g. narrow window or standalone pane).
            x = min(max(host.bounds.minX + margin, rowRectInHost.minX + 6),
                    max(host.bounds.minX + margin, host.bounds.maxX - size.width - margin))
            let aboveY = host.isFlipped ? rowRectInHost.minY - size.height - 4 : rowRectInHost.maxY + 4
            let belowY = host.isFlipped ? rowRectInHost.maxY + 4 : rowRectInHost.minY - size.height - 4
            if aboveY >= host.bounds.minY + margin && aboveY + size.height <= host.bounds.maxY - margin {
                y = aboveY
            } else {
                y = min(max(host.bounds.minY + margin, belowY),
                        max(host.bounds.minY + margin, host.bounds.maxY - size.height - margin))
            }
        }
        titlePopover.frame = NSRect(origin: NSPoint(x: round(x), y: round(y)), size: size)
    }

    @objc private func scrollBoundsDidChange(_ notification: Notification) {
        hideTitlePopover()
    }

    private func rebuildChapters() {
        hideTitlePopover()
        for existing in chaptersContainer.arrangedSubviews {
            chaptersContainer.removeArrangedSubview(existing)
            existing.removeFromSuperview()
        }
        chapterRows.removeAll()
        chaptersContainer.isHidden = view.chapters.isEmpty
        for row in view.chapters {
            let rowView = ChapterRowView(row: row)
            rowView.onActivate = { [weak self] index in
                self?.dispatch?(.chapters(action: .select(index: index)))
            }
            rowView.onHoverChange = { [weak self] view, hovered in
                self?.handleRowHover(view, hovered: hovered)
            }
            if let path = activeSourcePath, let thumbnails {
                if let cached = thumbnails.cachedImage(path: path, time: row.time) {
                    rowView.setThumbnail(cached)
                } else {
                    thumbnails.request(path: path, time: row.time) { [weak rowView] image in
                        rowView?.setThumbnail(image)
                    }
                }
            }
            chapterRows.append(rowView)
            chaptersContainer.addArrangedSubview(rowView)
            rowView.widthAnchor.constraint(equalTo: chaptersContainer.widthAnchor).isActive = true
        }
    }

    private func rebuildMarkers() {
        for existing in markersContainer.arrangedSubviews {
            markersContainer.removeArrangedSubview(existing)
            existing.removeFromSuperview()
        }
        markerRows.removeAll()
        markersContainer.isHidden = view.markers.isEmpty
        for marker in view.markers {
            let row = ChapterRow(index: marker.index, time: marker.time, title: marker.title,
                                 timeLabel: marker.timeLabel, isCurrent: false)
            let rowView = ChapterRowView(row: row)
            rowView.setAccessibilityIdentifier("interval-marker-row-\(marker.index)")
            let time = marker.time
            rowView.onActivate = { [weak self] _ in
                self?.dispatch?(.seek(seconds: time, mode: .absolute, precision: .exact))
            }
            rowView.onHoverChange = { [weak self] view, hovered in
                self?.handleRowHover(view, hovered: hovered)
            }
            if let path = activeSourcePath, let thumbnails {
                if let cached = thumbnails.cachedImage(path: path, time: time) {
                    rowView.setThumbnail(cached)
                } else {
                    thumbnails.request(path: path, time: time) { [weak rowView] image in
                        rowView?.setThumbnail(image)
                    }
                }
            }
            markerRows.append(rowView)
            markersContainer.addArrangedSubview(rowView)
            rowView.widthAnchor.constraint(equalTo: markersContainer.widthAnchor).isActive = true
        }
    }

    private func rebuildBookmarks() {
        for existing in bookmarksContainer.arrangedSubviews {
            bookmarksContainer.removeArrangedSubview(existing)
            existing.removeFromSuperview()
        }
        bookmarkRows.removeAll()
        for row in view.bookmarks {
            let rowView = BookmarkRowView(row: row)
            rowView.onJump = { [weak self] time in
                self?.dispatch?(.chapters(action: .jumpBookmark(time: time)))
            }
            rowView.onRenameCommit = { [weak self] time, newTitle in
                self?.editingBookmarkTime = nil
                self?.dispatch?(.chapters(action: .renameBookmark(time: time, title: newTitle)))
            }
            rowView.onRenameCancel = { [weak self] in
                guard let self else { return }
                self.editingBookmarkTime = nil
                if let focusReturn = self.focusReturn {
                    self.window?.makeFirstResponder(focusReturn)
                }
            }
            rowView.onRenameRequest = { [weak self] time in
                self?.editingBookmarkTime = time
            }
            rowView.onRemove = { [weak self] time in
                self?.editingBookmarkTime = nil
                self?.dispatch?(.chapters(action: .removeBookmark(time: time)))
            }
            if let path = activeSourcePath, let thumbnails {
                if let cached = thumbnails.cachedImage(path: path, time: row.time) {
                    rowView.setThumbnail(cached)
                } else {
                    thumbnails.request(path: path, time: row.time) { [weak rowView] image in
                        rowView?.setThumbnail(image)
                    }
                }
            }
            bookmarkRows.append(rowView)
            bookmarksContainer.addArrangedSubview(rowView)
            rowView.widthAnchor.constraint(equalTo: bookmarksContainer.widthAnchor).isActive = true
            if let editing = editingBookmarkTime, abs(editing - row.time) < 0.01 {
                rowView.beginEditing()
            }
        }
    }

    @objc private func addBookmarkChosen() {
        dispatch?(.chapters(action: .addBookmark(time: nil, title: nil)))
    }

    private func build() {
        scrollView.drawsBackground = false
        scrollView.hasVerticalScroller = true
        scrollView.autohidesScrollers = true
        scrollView.translatesAutoresizingMaskIntoConstraints = false
        scrollView.setContentCompressionResistancePriority(.dragThatCannotResizeWindow, for: .vertical)
        scrollView.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(scrollBoundsDidChange(_:)),
            name: NSView.boundsDidChangeNotification,
            object: scrollView.contentView
        )
        addSubview(scrollView)

        documentView.translatesAutoresizingMaskIntoConstraints = false
        scrollView.documentView = documentView

        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.translatesAutoresizingMaskIntoConstraints = false
        documentView.addSubview(stack)

        chaptersContainer.orientation = .vertical
        chaptersContainer.alignment = .leading
        chaptersContainer.spacing = 4
        chaptersContainer.translatesAutoresizingMaskIntoConstraints = false

        markersContainer.orientation = .vertical
        markersContainer.alignment = .leading
        markersContainer.spacing = 4
        markersContainer.translatesAutoresizingMaskIntoConstraints = false
        markersCaptionLabel.font = .systemFont(ofSize: 11.5)
        markersCaptionLabel.textColor = UpNextMaterial.muted

        bookmarksContainer.orientation = .vertical
        bookmarksContainer.alignment = .leading
        bookmarksContainer.spacing = 4
        bookmarksContainer.translatesAutoresizingMaskIntoConstraints = false

        emptyLabel.font = .systemFont(ofSize: 12.5)
        emptyLabel.textColor = UpNextMaterial.muted
        emptyLabel.alignment = .center
        emptyLabel.translatesAutoresizingMaskIntoConstraints = false
        emptyBox.addSubview(emptyLabel)
        NSLayoutConstraint.activate([
            emptyLabel.topAnchor.constraint(equalTo: emptyBox.topAnchor, constant: 22),
            emptyLabel.bottomAnchor.constraint(equalTo: emptyBox.bottomAnchor, constant: -22),
            emptyLabel.leadingAnchor.constraint(equalTo: emptyBox.leadingAnchor, constant: 14),
            emptyLabel.trailingAnchor.constraint(equalTo: emptyBox.trailingAnchor, constant: -14),
        ])

        addBookmarkButton.target = self
        addBookmarkButton.action = #selector(addBookmarkChosen)
        detectionRow.onActivate = { [weak self] in
            self?.dispatch?(.chapters(action: .detectChapters))
        }

        // The Linux order: chapters, Detect chapters, then the empty state or the markers.
        let views: [NSView] = [
            chaptersHeadingLabel,
            chaptersContainer,
            detectionHeadingLabel,
            detectionRow,
            emptyBox,
            markersHeadingLabel,
            markersCaptionLabel,
            markersContainer,
            bookmarksHeadingLabel,
            privacyBanner,
            errorBanner,
            bookmarksContainer,
            addBookmarkButton,
        ]
        for subview in views {
            subview.translatesAutoresizingMaskIntoConstraints = false
            stack.addArrangedSubview(subview)
            if subview !== chaptersHeadingLabel && subview !== bookmarksHeadingLabel && subview !== markersHeadingLabel
                && subview !== detectionHeadingLabel {
                subview.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
            }
        }
        stack.setCustomSpacing(12, after: chaptersContainer)
        stack.setCustomSpacing(4, after: detectionHeadingLabel)
        stack.setCustomSpacing(12, after: detectionRow)
        stack.setCustomSpacing(4, after: markersHeadingLabel)
        stack.setCustomSpacing(12, after: markersContainer)
        stack.setCustomSpacing(12, after: emptyBox)
        stack.setCustomSpacing(10, after: bookmarksContainer)

        NSLayoutConstraint.activate([
            scrollView.topAnchor.constraint(equalTo: topAnchor),
            scrollView.leadingAnchor.constraint(equalTo: leadingAnchor),
            scrollView.trailingAnchor.constraint(equalTo: trailingAnchor),
            scrollView.bottomAnchor.constraint(equalTo: bottomAnchor),

            documentView.topAnchor.constraint(equalTo: scrollView.contentView.topAnchor),
            documentView.leadingAnchor.constraint(equalTo: scrollView.contentView.leadingAnchor),
            documentView.widthAnchor.constraint(equalTo: scrollView.contentView.widthAnchor),

            stack.topAnchor.constraint(equalTo: documentView.topAnchor, constant: 2),
            stack.leadingAnchor.constraint(equalTo: documentView.leadingAnchor, constant: 8),
            stack.trailingAnchor.constraint(equalTo: documentView.trailingAnchor, constant: -8),
            stack.bottomAnchor.constraint(equalTo: documentView.bottomAnchor, constant: -10),
        ])
    }
}

private final class FlippedDocumentView: NSView {
    override var isFlipped: Bool { true }
}

final class EmptyChaptersCardView: NSView {
    override func draw(_ dirtyRect: NSRect) {
        let rect = bounds.insetBy(dx: 0.75, dy: 0.75)
        let path = NSBezierPath(roundedRect: rect, xRadius: 8, yRadius: 8)
        NSColor.white.withAlphaComponent(0.45).setFill()
        path.fill()
        NSColor.black.withAlphaComponent(0.16).setStroke()
        path.lineWidth = 1
        let pattern: [CGFloat] = [3, 3]
        path.setLineDash(pattern, count: 2, phase: 0)
        path.stroke()
    }
}

final class NoticeBannerView: NSView {
    private let tint: NSColor
    private let icon = NSImageView()
    let label = NSTextField(wrappingLabelWithString: "")

    var text: String {
        get { label.stringValue }
        set { label.stringValue = newValue }
    }

    init(tint: NSColor, symbol: String) {
        self.tint = tint
        super.init(frame: .zero)
        icon.image = UpNextMaterial.symbol(symbol, size: 12)
        icon.contentTintColor = tint
        label.font = .systemFont(ofSize: 11.5, weight: .medium)
        label.textColor = tint.blended(withFraction: 0.35, of: .black) ?? tint
        for view in [icon, label] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        NSLayoutConstraint.activate([
            icon.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            icon.topAnchor.constraint(equalTo: topAnchor, constant: 7),
            icon.widthAnchor.constraint(equalToConstant: 14),
            icon.heightAnchor.constraint(equalToConstant: 14),
            label.leadingAnchor.constraint(equalTo: icon.trailingAnchor, constant: 6),
            label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            label.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            label.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init(tint:symbol:)") }

    override func draw(_ dirtyRect: NSRect) {
        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let path = NSBezierPath(roundedRect: rect, xRadius: 6, yRadius: 6)
        tint.withAlphaComponent(0.11).setFill()
        path.fill()
        tint.withAlphaComponent(0.32).setStroke()
        path.stroke()
    }
}

final class ChapterRowView: NSView {
    let row: ChapterRow
    var onActivate: ((Int) -> Void)?
    var onHoverChange: ((ChapterRowView, Bool) -> Void)?

    private let rail = NSView()
    private let thumbBox = ChapterThumbBox()
    let titleLabel: NSTextField
    let timeLabel: NSTextField
    private var hoverTrackingArea: NSTrackingArea?

    init(row: ChapterRow) {
        self.row = row
        titleLabel = UpNextMaterial.label(
            row.title, size: 13, weight: row.isCurrent ? .semibold : .regular,
            color: row.isCurrent ? UpNextMaterial.link : UpNextMaterial.ink
        )
        titleLabel.usesSingleLineMode = false
        titleLabel.maximumNumberOfLines = 2
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.cell?.wraps = true
        titleLabel.cell?.truncatesLastVisibleLine = true
        titleLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        timeLabel = UpNextMaterial.label(
            row.timeLabel, size: 11, weight: row.isCurrent ? .semibold : .medium,
            color: row.isCurrent ? UpNextMaterial.link : UpNextMaterial.muted
        )
        timeLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: row.isCurrent ? .semibold : .medium)
        timeLabel.alignment = .right
        timeLabel.setContentHuggingPriority(.required, for: .horizontal)
        timeLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        super.init(frame: .zero)

        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityIdentifier("chapter-row-\(row.index)")
        let prefix = row.isCurrent ? "Current chapter, " : ""
        setAccessibilityLabel("\(prefix)\(row.title), \(row.timeLabel)")

        rail.wantsLayer = true
        rail.layer?.cornerRadius = 1.5
        rail.layer?.backgroundColor = row.isCurrent ? UpNextMaterial.accent.cgColor : NSColor.clear.cgColor
        thumbBox.isCurrent = row.isCurrent

        for view in [rail, thumbBox, titleLabel, timeLabel] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        NSLayoutConstraint.activate([
            heightAnchor.constraint(greaterThanOrEqualToConstant: 44),
            rail.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            rail.centerYAnchor.constraint(equalTo: centerYAnchor),
            rail.widthAnchor.constraint(equalToConstant: 3),
            rail.heightAnchor.constraint(equalToConstant: 34),

            thumbBox.leadingAnchor.constraint(equalTo: rail.trailingAnchor, constant: 7),
            thumbBox.centerYAnchor.constraint(equalTo: centerYAnchor),
            thumbBox.widthAnchor.constraint(equalToConstant: 56),
            thumbBox.heightAnchor.constraint(equalToConstant: 32),

            titleLabel.leadingAnchor.constraint(equalTo: thumbBox.trailingAnchor, constant: 10),
            titleLabel.trailingAnchor.constraint(equalTo: timeLabel.leadingAnchor, constant: -8),
            titleLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            titleLabel.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 6),
            titleLabel.bottomAnchor.constraint(lessThanOrEqualTo: bottomAnchor, constant: -6),

            timeLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            timeLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init(row:)") }

    override func layout() {
        super.layout()
        let availableWidth = titleLabel.bounds.width
        if availableWidth > 0 && abs(titleLabel.preferredMaxLayoutWidth - availableWidth) > 0.5 {
            titleLabel.preferredMaxLayoutWidth = availableWidth
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let hoverTrackingArea {
            removeTrackingArea(hoverTrackingArea)
        }
        let area = NSTrackingArea(
            rect: .zero,
            options: [.mouseEnteredAndExited, .activeInKeyWindow, .activeInActiveApp, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        hoverTrackingArea = area
    }

    override func mouseEntered(with event: NSEvent) {
        super.mouseEntered(with: event)
        onHoverChange?(self, true)
    }

    override func mouseExited(with event: NSEvent) {
        super.mouseExited(with: event)
        onHoverChange?(self, false)
    }

    /// True when the title does not fit within the 2-line budget of `titleLabel`.
    var isTitleTruncated: Bool {
        guard !row.title.isEmpty, let font = titleLabel.font else { return false }
        let width = titleLabel.bounds.width > 1 ? titleLabel.bounds.width : titleLabel.preferredMaxLayoutWidth
        guard width > 1 else { return false }
        let attrs: [NSAttributedString.Key: Any] = [.font: font]
        let fullHeight = NSAttributedString(string: row.title, attributes: attrs)
            .boundingRect(
                with: NSSize(width: width, height: .greatestFiniteMagnitude),
                options: [.usesLineFragmentOrigin, .usesFontLeading]
            ).height
        let twoLineHeight = NSAttributedString(string: "Ag\nAg", attributes: attrs)
            .boundingRect(
                with: NSSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude),
                options: [.usesLineFragmentOrigin, .usesFontLeading]
            ).height
        return fullHeight > twoLineHeight + 1.0
    }

    override func draw(_ dirtyRect: NSRect) {
        guard row.isCurrent else { return }
        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let path = NSBezierPath(roundedRect: rect, xRadius: 6, yRadius: 6)
        UpNextMaterial.tint(0.11).setFill()
        path.fill()
        UpNextMaterial.tint(0.24).setStroke()
        path.stroke()
    }

    override func mouseUp(with event: NSEvent) {
        let local = convert(event.locationInWindow, from: nil)
        if bounds.contains(local) {
            activate()
        }
    }

    func activate() {
        onActivate?(row.index)
    }

    var hasDecodedThumbnail: Bool { thumbBox.hasImage }
    var decodedImage: NSImage? { thumbBox.image }

    func setThumbnail(_ image: NSImage?) {
        thumbBox.setImage(image)
    }
}

/// Instant hover popover for truncated chapter titles, matching `SeekPreviewTooltip`.
final class ChapterTitlePopover: NSView {
    let card = PalettePanel(
        fill: NSColor.fromSRGB(0x0E0F12).withAlphaComponent(0.94),
        border: NSColor.white.withAlphaComponent(0.12),
        radius: 9
    )
    let titleLabel = NSTextField(wrappingLabelWithString: "")

    init() {
        super.init(frame: .zero)
        isHidden = true
        appearance = NSAppearance(named: .darkAqua)
        wantsLayer = true
        layer?.shadowColor = NSColor.black.cgColor
        layer?.shadowOpacity = 0.42
        layer?.shadowRadius = 12
        layer?.shadowOffset = CGSize(width: 0, height: -4)

        card.translatesAutoresizingMaskIntoConstraints = false
        addSubview(card)

        titleLabel.font = .systemFont(ofSize: 12, weight: .medium)
        titleLabel.textColor = NSColor.white.withAlphaComponent(0.92)
        titleLabel.lineBreakMode = .byWordWrapping
        titleLabel.maximumNumberOfLines = 0
        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        card.addSubview(titleLabel)

        NSLayoutConstraint.activate([
            card.topAnchor.constraint(equalTo: topAnchor),
            card.bottomAnchor.constraint(equalTo: bottomAnchor),
            card.leadingAnchor.constraint(equalTo: leadingAnchor),
            card.trailingAnchor.constraint(equalTo: trailingAnchor),

            titleLabel.topAnchor.constraint(equalTo: card.topAnchor, constant: 8),
            titleLabel.bottomAnchor.constraint(equalTo: card.bottomAnchor, constant: -8),
            titleLabel.leadingAnchor.constraint(equalTo: card.leadingAnchor, constant: 10),
            titleLabel.trailingAnchor.constraint(equalTo: card.trailingAnchor, constant: -10),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func show(title: String) {
        titleLabel.stringValue = title
        isHidden = false
    }

    func hide() {
        isHidden = true
    }

    func preferredSize(maxWidth: CGFloat) -> NSSize {
        let paddingH: CGFloat = 20
        let paddingV: CGFloat = 16
        let textMaxW = max(80, maxWidth - paddingH)
        let font = titleLabel.font ?? .systemFont(ofSize: 12, weight: .medium)
        let rect = NSAttributedString(string: titleLabel.stringValue, attributes: [.font: font])
            .boundingRect(
                with: NSSize(width: textMaxW, height: .greatestFiniteMagnitude),
                options: [.usesLineFragmentOrigin, .usesFontLeading]
            )
        let width = ceil(min(maxWidth, max(120, rect.width + paddingH + 4)))
        let height = ceil(max(28, rect.height + paddingV + 2))
        return NSSize(width: width, height: height)
    }
}

private final class ChapterThumbBox: NSView {
    var isCurrent = false { didSet { needsDisplay = true } }
    private let imageView = NSImageView()
    private let icon = NSImageView()
    private(set) var hasImage = false
    var image: NSImage? { imageView.image }

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 4
        layer?.masksToBounds = true

        imageView.imageScaling = .scaleAxesIndependently
        imageView.isHidden = true
        imageView.translatesAutoresizingMaskIntoConstraints = false
        addSubview(imageView)

        icon.image = UpNextMaterial.symbol("photo", size: 13)
        icon.contentTintColor = UpNextMaterial.muted
        icon.translatesAutoresizingMaskIntoConstraints = false
        addSubview(icon)
        NSLayoutConstraint.activate([
            imageView.topAnchor.constraint(equalTo: topAnchor),
            imageView.bottomAnchor.constraint(equalTo: bottomAnchor),
            imageView.leadingAnchor.constraint(equalTo: leadingAnchor),
            imageView.trailingAnchor.constraint(equalTo: trailingAnchor),
            icon.centerXAnchor.constraint(equalTo: centerXAnchor),
            icon.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func setImage(_ image: NSImage?) {
        hasImage = image != nil
        imageView.image = image
        imageView.isHidden = image == nil
        icon.isHidden = image != nil
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard !hasImage else { return }
        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let path = NSBezierPath(roundedRect: rect, xRadius: 4, yRadius: 4)
        (isCurrent ? UpNextMaterial.tint(0.10) : NSColor.black.withAlphaComponent(0.06)).setFill()
        path.fill()
        (isCurrent ? UpNextMaterial.tint(0.45) : NSColor.black.withAlphaComponent(0.12)).setStroke()
        path.stroke()
    }
}

final class BookmarkRowView: NSView, NSTextFieldDelegate {
    let row: BookmarkRow
    var onJump: ((Double) -> Void)?
    var onRenameRequest: ((Double) -> Void)?
    var onRenameCommit: ((Double, String) -> Void)?
    var onRenameCancel: (() -> Void)?
    var onRemove: ((Double) -> Void)?

    let thumbnailView = BookmarkThumbView()
    let titleLabel: NSTextField
    let renameField = NSTextField()
    let timeLabel: NSTextField
    let renameButton = TransportOverlay.iconButton("pencil", "Rename bookmark")
    let removeButton = TransportOverlay.iconButton("minus", "Remove bookmark")
    private var cancelledEdit = false
    private(set) var isEditing = false

    init(row: BookmarkRow) {
        self.row = row
        titleLabel = UpNextMaterial.label(row.title, size: 12.5, weight: .medium, color: UpNextMaterial.ink)
        timeLabel = UpNextMaterial.label(row.timeLabel, size: 11, weight: .medium, color: UpNextMaterial.muted)
        timeLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .medium)
        super.init(frame: .zero)

        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("\(row.title), \(row.timeLabel)")

        renameField.appearance = NSAppearance(named: .aqua)
        renameField.font = .systemFont(ofSize: 12.5, weight: .medium)
        renameField.textColor = UpNextMaterial.ink
        renameField.isBordered = true
        renameField.isBezeled = true
        renameField.bezelStyle = .roundedBezel
        renameField.focusRingType = .default
        renameField.stringValue = row.customTitle ?? row.title
        renameField.placeholderString = "Bookmark name"
        renameField.isHidden = true
        renameField.delegate = self

        for (button, symbol, action) in [
            (renameButton, "pencil", #selector(renameClicked)),
            (removeButton, "minus", #selector(removeClicked)),
        ] {
            button.image = UpNextMaterial.symbol(symbol, size: 11)
            button.contentTintColor = UpNextMaterial.muted
            button.target = self
            button.action = action
        }

        for view in [thumbnailView, titleLabel, renameField, timeLabel, renameButton, removeButton] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: 44),
            thumbnailView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
            thumbnailView.centerYAnchor.constraint(equalTo: centerYAnchor),
            thumbnailView.widthAnchor.constraint(equalToConstant: 56),
            thumbnailView.heightAnchor.constraint(equalToConstant: 32),

            titleLabel.leadingAnchor.constraint(equalTo: thumbnailView.trailingAnchor, constant: 10),
            titleLabel.trailingAnchor.constraint(lessThanOrEqualTo: renameButton.leadingAnchor, constant: -4),
            titleLabel.bottomAnchor.constraint(equalTo: centerYAnchor, constant: 0),

            renameField.leadingAnchor.constraint(equalTo: thumbnailView.trailingAnchor, constant: 8),
            renameField.trailingAnchor.constraint(equalTo: renameButton.leadingAnchor, constant: -4),
            renameField.centerYAnchor.constraint(equalTo: centerYAnchor),
            renameField.heightAnchor.constraint(equalToConstant: 24),

            timeLabel.leadingAnchor.constraint(equalTo: titleLabel.leadingAnchor),
            timeLabel.topAnchor.constraint(equalTo: centerYAnchor, constant: 1),
            timeLabel.trailingAnchor.constraint(lessThanOrEqualTo: renameButton.leadingAnchor, constant: -4),

            removeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            removeButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            removeButton.widthAnchor.constraint(equalToConstant: 24),
            removeButton.heightAnchor.constraint(equalToConstant: 24),

            renameButton.trailingAnchor.constraint(equalTo: removeButton.leadingAnchor, constant: -2),
            renameButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            renameButton.widthAnchor.constraint(equalToConstant: 24),
            renameButton.heightAnchor.constraint(equalToConstant: 24),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init(row:)") }

    var hasDecodedThumbnail: Bool { thumbnailView.hasImage }

    func setThumbnail(_ image: NSImage?) {
        thumbnailView.setImage(image)
    }

    func beginEditing() {
        cancelledEdit = false
        isEditing = true
        titleLabel.isHidden = true
        timeLabel.isHidden = true
        renameField.stringValue = row.customTitle ?? ""
        renameField.isHidden = false
        window?.makeFirstResponder(renameField)
    }

    func endEditing(commit: Bool) {
        guard isEditing else { return }
        isEditing = false
        let entered = renameField.stringValue
        renameField.isHidden = true
        titleLabel.isHidden = false
        timeLabel.isHidden = false
        if commit {
            onRenameCommit?(row.time, entered)
        } else {
            onRenameCancel?()
        }
    }

    func jump() {
        guard !isEditing else { return }
        onJump?(row.time)
    }

    override func mouseUp(with event: NSEvent) {
        let local = convert(event.locationInWindow, from: nil)
        guard bounds.contains(local), !isEditing,
              !renameButton.frame.contains(local), !removeButton.frame.contains(local) else { return }
        jump()
    }

    @objc private func renameClicked() {
        onRenameRequest?(row.time)
        beginEditing()
    }

    @objc private func removeClicked() {
        onRemove?(row.time)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        switch selector {
        case #selector(NSResponder.insertNewline(_:)):
            cancelledEdit = false
            endEditing(commit: true)
            return true
        case #selector(NSResponder.cancelOperation(_:)):
            cancelledEdit = true
            endEditing(commit: false)
            return true
        default:
            return false
        }
    }

    func controlTextDidEndEditing(_ notification: Notification) {
        if isEditing {
            endEditing(commit: !cancelledEdit)
        }
    }
}

final class BookmarkThumbView: NSView {
    private let imageView = NSImageView()
    private let fallbackIcon = NSImageView()
    private(set) var hasImage = false

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 4
        layer?.masksToBounds = true

        imageView.imageScaling = .scaleProportionallyUpOrDown
        imageView.isHidden = true

        fallbackIcon.image = UpNextMaterial.symbol("bookmark", size: 13)
        fallbackIcon.contentTintColor = UpNextMaterial.accent

        for view in [imageView, fallbackIcon] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        NSLayoutConstraint.activate([
            imageView.topAnchor.constraint(equalTo: topAnchor),
            imageView.bottomAnchor.constraint(equalTo: bottomAnchor),
            imageView.leadingAnchor.constraint(equalTo: leadingAnchor),
            imageView.trailingAnchor.constraint(equalTo: trailingAnchor),
            fallbackIcon.centerXAnchor.constraint(equalTo: centerXAnchor),
            fallbackIcon.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func setImage(_ image: NSImage?) {
        hasImage = image != nil
        imageView.image = image
        imageView.isHidden = image == nil
        fallbackIcon.isHidden = image != nil
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard !hasImage else { return }
        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let path = NSBezierPath(roundedRect: rect, xRadius: 4, yRadius: 4)
        UpNextMaterial.tint(0.10).setFill()
        path.fill()
        UpNextMaterial.tint(0.28).setStroke()
        path.stroke()
    }
}

/// The Detect chapters row: the action (title and subtitle) while idle, otherwise the
/// detection status, which is not clickable.
final class DetectChaptersRowView: NSView {
    var onActivate: (() -> Void)?
    private(set) var row: DetectionRow?

    private let icon = NSImageView()
    let titleLabel = UpNextMaterial.label(size: 13, weight: .regular, color: UpNextMaterial.ink)
    let subtitleLabel = UpNextMaterial.label(size: 11, weight: .regular, color: UpNextMaterial.muted)
    private let labels = NSStackView()

    var canDetect: Bool { row?.canDetect == true }

    init() {
        super.init(frame: .zero)
        setAccessibilityElement(true)
        setAccessibilityIdentifier("detect-chapters-row")
        icon.contentTintColor = UpNextMaterial.muted
        titleLabel.lineBreakMode = .byWordWrapping
        titleLabel.maximumNumberOfLines = 2
        labels.orientation = .vertical
        labels.alignment = .leading
        labels.spacing = 2
        labels.addArrangedSubview(titleLabel)
        labels.addArrangedSubview(subtitleLabel)
        for view in [icon, labels] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        NSLayoutConstraint.activate([
            heightAnchor.constraint(greaterThanOrEqualToConstant: 40),
            icon.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            icon.centerYAnchor.constraint(equalTo: centerYAnchor),
            icon.widthAnchor.constraint(equalToConstant: 16),
            icon.heightAnchor.constraint(equalToConstant: 16),
            labels.leadingAnchor.constraint(equalTo: icon.trailingAnchor, constant: 10),
            labels.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -8),
            labels.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            labels.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
        ])
        show(nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ next: DetectionRow?) {
        row = next
        isHidden = next == nil
        guard let next else { return }
        titleLabel.stringValue = next.title
        subtitleLabel.stringValue = next.subtitle ?? ""
        subtitleLabel.isHidden = next.subtitle == nil
        icon.image = UpNextMaterial.symbol(next.canDetect ? "sparkle.magnifyingglass" : "info.circle", size: 13)
        titleLabel.textColor = next.canDetect ? UpNextMaterial.ink : UpNextMaterial.muted
        toolTip = next.canDetect ? "Scan the video for scene changes" : nil
        setAccessibilityRole(next.canDetect ? .button : .staticText)
        setAccessibilityLabel(next.title)
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard canDetect else { return }
        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let path = NSBezierPath(roundedRect: rect, xRadius: 6, yRadius: 6)
        NSColor.black.withAlphaComponent(0.04).setFill()
        path.fill()
        NSColor.black.withAlphaComponent(0.10).setStroke()
        path.stroke()
    }

    override func mouseUp(with event: NSEvent) {
        let local = convert(event.locationInWindow, from: nil)
        if bounds.contains(local) {
            activate()
        }
    }

    override func accessibilityPerformPress() -> Bool {
        guard canDetect else { return false }
        activate()
        return true
    }

    func activate() {
        guard canDetect else { return }
        onActivate?()
    }
}

final class AddBookmarkButton: NSButton {
    init() {
        super.init(frame: .zero)
        isBordered = false
        wantsLayer = true
        layer?.cornerRadius = 7
        layer?.backgroundColor = UpNextMaterial.accent.cgColor
        image = UpNextMaterial.symbol("plus", size: 13)
        imagePosition = .imageLeft
        contentTintColor = .white
        attributedTitle = NSAttributedString(
            string: " Add bookmark at current position",
            attributes: [
                .font: NSFont.systemFont(ofSize: 12.5, weight: .semibold),
                .foregroundColor: NSColor.white,
            ]
        )
        setAccessibilityLabel("Add bookmark at current position")
        heightAnchor.constraint(equalToConstant: 36).isActive = true
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }
}
