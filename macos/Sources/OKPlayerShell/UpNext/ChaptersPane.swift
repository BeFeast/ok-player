import AppKit

/// A completed download can supply precise frames without replacing the
/// playing source. Use millisecond keys, as in the page chapter metadata.
struct ChapterPreviews: Equatable {
    let replayPath: String?
    var duration: Double?
    private(set) var directPlay = false
    private var images: [Int64: Data] = [:]

    init(jellyfinDuration: Double?) {
        self.init()
        directPlay = true
        duration = jellyfinDuration
    }

    init(replayPath: String? = nil, frames: [ChapterFrame] = []) {
        self.replayPath = replayPath.flatMap { $0.hasPrefix("/") ? $0 : nil }
        for frame in frames {
            if let key = Self.key(frame.time) { images[key] = frame.jpeg }
        }
    }

    private static func key(_ time: Double) -> Int64? {
        Int64(exactly: (time * 1000).rounded())
    }

    func image(at time: Double) -> NSImage? {
        guard let key = Self.key(time), let data = images[key] else { return nil }
        return NSImage(data: data)
    }

    /// Skip opening fades in replay previews. The chapter key and seek target
    /// stay at zero. Even a very short first scene keeps its own picture.
    func sampleTime(for time: Double, in view: ChaptersView) -> Double {
        guard replayPath != nil, time == 0 else { return time }
        let next = view.chapters.dropFirst().first?.time ?? view.markers.dropFirst().first?.time
        let end = [next, duration].compactMap { $0 }.filter { $0.isFinite && $0 > 0 }.min()
        return min(1.5, (end ?? 0) / 2)
    }
}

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
    let emptyBox = NSView()
    let emptyLabel = NSTextField(wrappingLabelWithString: "")
    let bookmarksHeadingLabel = UpNextMaterial.label(size: 11, weight: .semibold, color: UpNextMaterial.muted)
    let privacyBanner = NoticeBannerView(tint: PaletteRole.warning.color, symbol: "lock.fill")
    let errorBanner = NoticeBannerView(tint: PaletteRole.danger.color, symbol: "exclamationmark.triangle.fill")
    let addBookmarkButton = AddBookmarkButton()

    private let documentView = FlippedDocumentView()
    private let stack = NSStackView()
    private let chaptersContainer = NSStackView()
    private let markersContainer = NSStackView()
    private let bookmarksContainer = NSStackView()
    private var activeSource: MediaSource?
    private var activeSourcePath: String?
    private var previews = ChapterPreviews()
    private weak var thumbnails: BookmarkThumbnails?

    var requestJellyfinFrame = BookmarkThumbnails.requestJellyfinFrame
    private var jellyfinGeneration: UInt64 = 0
    private var jellyfinBusy = false
    private var failedJellyfinRows = Set<Int>()

    init() {
        super.init(frame: .zero)
        setAccessibilityElement(false)
        build()
        apply()
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ next: ChaptersView, source: MediaSource?, thumbnails: BookmarkThumbnails?,
              previews nextPreviews: ChapterPreviews = ChapterPreviews()) {
        let available = source?.kind == .url && !next.privateSession ? nextPreviews : ChapterPreviews()
        let previewsChanged = previews != available
        previews = available
        let sourcePath = source?.kind == .local ? source?.location : available.replayPath
        let sourceChanged = source != activeSource
        activeSource = source
        activeSourcePath = sourcePath
        self.thumbnails = thumbnails
        thumbnails?.setPrivate(next.privateSession)
        thumbnails?.setActiveSource(sourcePath, persist: source?.kind == .local)

        if sourceChanged {
            editingBookmarkTime = nil
            errorMessage = nil
        }
        let previousCurrent = view.currentIndex
        let changed = view != next || sourceChanged
        // Playback updates can arrive with the pointer still over the selected
        // row. Keep the document mounted while only the current index changes.
        let reuse = changed && !sourceChanged && view.differsOnlyInSelection(from: next)
        view = next
        if previewsChanged || (changed && !reuse) { invalidateJellyfinFrames() }
        if reuse {
            for (row, item) in zip(chapterRows, next.chapters) { row.setCurrent(item.isCurrent) }
        } else if changed {
            apply()
        }
        if previewsChanged && (!changed || reuse) {
            // Preserve scroll position, focus and the existing seek targets.
            for (row, item) in zip(chapterRows, view.chapters) { loadPreview(row, time: item.time) }
            for (row, item) in zip(markerRows, view.markers) { loadPreview(row, time: item.time) }
        }
        if let current = view.currentIndex, current != previousCurrent,
           chapterRows.indices.contains(current) {
            layoutSubtreeIfNeeded()
            let row = chapterRows[current]
            if !row.visibleRect.contains(row.bounds) {
                row.scrollToVisible(row.bounds.insetBy(dx: 0, dy: -8))
            }
        }
        if changed || previewsChanged { scheduleJellyfinFrame() }
    }

    override func viewDidHide() {
        super.viewDidHide()
        invalidateJellyfinFrames()
    }

    override func viewDidUnhide() {
        super.viewDidUnhide()
        scheduleJellyfinFrame()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        invalidateJellyfinFrames()
        scheduleJellyfinFrame()
    }

    override func layout() {
        super.layout()
        scheduleJellyfinFrame()
    }

    private func invalidateJellyfinFrames() {
        jellyfinGeneration &+= 1
        failedJellyfinRows.removeAll()
    }

    private var canReadJellyfinFrames: Bool {
        previews.directPlay && activeSource?.isJellyfinStream == true && !view.privateSession
            && window != nil && !isHiddenOrHasHiddenAncestor
    }

    /// Pick just one row after layout. Scrolls and selection changes reprioritize
    /// the next read without leaving a backlog of requests for invisible rows.
    @objc private func scheduleJellyfinFrame(_ notification: Notification? = nil) {
        guard canReadJellyfinFrames, !jellyfinBusy else { return }
        jellyfinBusy = true
        DispatchQueue.main.async { [weak self] in
            self?.loadNextJellyfinFrame()
        }
    }

    private func loadNextJellyfinFrame() {
        jellyfinBusy = false
        guard canReadJellyfinFrames, let source = activeSource else { return }
        let rows = chapterRows.isEmpty ? markerRows : chapterRows
        func pending(_ index: Int) -> Bool {
            !failedJellyfinRows.contains(index) && !rows[index].hasDecodedThumbnail
        }
        let current = view.currentIndex.flatMap { rows.indices.contains($0) && pending($0) ? $0 : nil }
        // NSView.visibleRect can include the entire row hierarchy while
        // AppKit is laying out a non-clipping stack inside a scroll view.
        let viewport = scrollView.documentVisibleRect
        let next = current ?? rows.indices.first { index in
            let row = rows[index]
            return pending(index) && viewport.intersects(row.convert(row.bounds, to: documentView))
        }
        guard let index = next else { return }

        let row = rows[index]
        let start = row.row.time
        let end = index + 1 < rows.count ? rows[index + 1].row.time : (previews.duration ?? 0)
        let generation = jellyfinGeneration
        jellyfinBusy = true
        requestJellyfinFrame(source.location, start, end) { [weak self, weak row] image in
            guard let self else { return }
            self.jellyfinBusy = false
            if generation == self.jellyfinGeneration, self.canReadJellyfinFrames {
                if let image {
                    row?.setThumbnail(image)
                } else {
                    self.failedJellyfinRows.insert(index)
                }
            }
            self.scheduleJellyfinFrame()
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

    private func loadPreview(_ row: ChapterRowView, time: Double) {
        let fallback = previews.image(at: time)
        guard let path = activeSourcePath, let thumbnails else {
            row.setThumbnail(fallback)
            return
        }
        let sample = previews.sampleTime(for: time, in: view)
        if let cached = thumbnails.cachedImage(path: path, time: sample) {
            row.setThumbnail(cached)
        } else {
            row.setThumbnail(fallback)
            thumbnails.request(path: path, time: sample) { [weak row] image in
                if let image { row?.setThumbnail(image) }
            }
        }
    }

    private func rebuildChapters() {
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
            loadPreview(rowView, time: row.time)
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
            rowView.toolTip = "Jump to this interval marker"
            let time = marker.time
            rowView.onActivate = { [weak self] _ in
                self?.dispatch?(.seek(seconds: time, mode: .absolute, precision: .exact))
            }
            loadPreview(rowView, time: time)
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
        scrollView.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(scheduleJellyfinFrame(_:)),
                                               name: NSView.boundsDidChangeNotification, object: scrollView.contentView)
        scrollView.translatesAutoresizingMaskIntoConstraints = false
        scrollView.setContentCompressionResistancePriority(.dragThatCannotResizeWindow, for: .vertical)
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
        chaptersContainer.spacing = 2
        chaptersContainer.translatesAutoresizingMaskIntoConstraints = false

        markersContainer.orientation = .vertical
        markersContainer.alignment = .leading
        markersContainer.spacing = 2
        markersContainer.translatesAutoresizingMaskIntoConstraints = false
        markersCaptionLabel.font = .systemFont(ofSize: 11.5)
        markersCaptionLabel.textColor = UpNextMaterial.muted

        bookmarksContainer.orientation = .vertical
        bookmarksContainer.alignment = .leading
        bookmarksContainer.spacing = 4
        bookmarksContainer.translatesAutoresizingMaskIntoConstraints = false

        emptyLabel.font = .systemFont(ofSize: 13)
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
        label.textColor = UpNextMaterial.ink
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
    }
}

private extension ChaptersView {
    func differsOnlyInSelection(from other: ChaptersView) -> Bool {
        guard chapters.count == other.chapters.count else { return false }
        var revised = self
        revised.currentIndex = other.currentIndex
        revised.canPrevious = other.canPrevious
        revised.canNext = other.canNext
        for index in chapters.indices {
            revised.chapters[index].isCurrent = other.chapters[index].isCurrent
        }
        return revised == other
    }
}

final class ChapterRowView: NSView {
    private(set) var row: ChapterRow
    private let indicator = NSImageView()
    var onActivate: ((Int) -> Void)?

    private let thumbnail = ChapterThumbnail(width: 80)
    private var textLayout: [NSLayoutConstraint] = []
    private var filmLayout: [NSLayoutConstraint] = []
    let titleLabel: NSTextField
    let timeLabel: NSTextField
    private var tracking: NSTrackingArea?
    private var hovered = false { didSet { needsDisplay = true } }

    init(row: ChapterRow) {
        self.row = row
        titleLabel = UpNextMaterial.title(row.title)
        timeLabel = UpNextMaterial.label(row.timeLabel, size: 12, color: UpNextMaterial.muted)
        timeLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        timeLabel.alignment = .right
        timeLabel.setContentHuggingPriority(.required, for: .horizontal)
        timeLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        super.init(frame: .zero)

        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityIdentifier("chapter-row-\(row.index)")
        toolTip = row.title

        for view in [thumbnail, titleLabel, timeLabel] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: 60),
            thumbnail.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
            thumbnail.centerYAnchor.constraint(equalTo: centerYAnchor),
            titleLabel.leadingAnchor.constraint(equalTo: thumbnail.trailingAnchor, constant: 10),
        ])
        textLayout = [
            titleLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            titleLabel.trailingAnchor.constraint(equalTo: timeLabel.leadingAnchor, constant: row.isCurrent ? -30 : -10),
            timeLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            timeLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
        ]
        filmLayout = [
            titleLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            titleLabel.centerYAnchor.constraint(equalTo: centerYAnchor, constant: -9),
            timeLabel.leadingAnchor.constraint(equalTo: titleLabel.leadingAnchor, constant: row.isCurrent ? 21 : 0),
            timeLabel.topAnchor.constraint(equalTo: titleLabel.bottomAnchor, constant: 3),
        ]
        NSLayoutConstraint.activate(textLayout)
        indicator.image = UpNextMaterial.symbol("waveform", size: 12)
        indicator.contentTintColor = UpNextMaterial.link
        indicator.translatesAutoresizingMaskIntoConstraints = false
        addSubview(indicator)
        NSLayoutConstraint.activate([
            indicator.trailingAnchor.constraint(equalTo: timeLabel.leadingAnchor, constant: -7),
            indicator.centerYAnchor.constraint(equalTo: timeLabel.centerYAnchor),
        ])
        setCurrent(row.isCurrent)
    }

    required init?(coder: NSCoder) { fatalError("Use init(row:)") }

    func setCurrent(_ current: Bool) {
        row.isCurrent = current
        titleLabel.font = .systemFont(ofSize: 14, weight: current ? .semibold : .medium)
        timeLabel.textColor = current ? UpNextMaterial.link : UpNextMaterial.muted
        indicator.isHidden = !current
        textLayout[1].constant = current ? -30 : -10
        filmLayout[2].constant = current ? 21 : 0
        let prefix = current ? "Current chapter, " : ""
        setAccessibilityLabel("\(prefix)\(row.title), \(row.timeLabel)")
        needsDisplay = true
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    override func draw(_ dirtyRect: NSRect) {
        guard row.isCurrent || hovered else { return }
        let fill = row.isCurrent ? UpNextMaterial.tint(hovered ? 0.23 : 0.16) : NSColor.labelColor.withAlphaComponent(0.06)
        fill.setFill()
        NSBezierPath(roundedRect: bounds, xRadius: 13, yRadius: 13).fill()
        if row.isCurrent && !hasDecodedThumbnail {
            UpNextMaterial.accent.setFill()
            NSBezierPath(roundedRect: NSRect(x: 5, y: bounds.midY - 10, width: 3, height: 20),
                         xRadius: 1.5, yRadius: 1.5).fill()
        }
    }

    // The thumbnail, time and text are all part of the same seek target.
    override func hitTest(_ point: NSPoint) -> NSView? {
        super.hitTest(point) == nil ? nil : self
    }

    override func mouseUp(with event: NSEvent) {
        if bounds.contains(convert(event.locationInWindow, from: nil)) { activate() }
    }

    override func accessibilityPerformPress() -> Bool {
        guard onActivate != nil else { return false }
        activate()
        return true
    }

    func activate() {
        onActivate?(row.index)
    }

    var hasDecodedThumbnail: Bool { thumbnail.image != nil }
    var decodedImage: NSImage? { thumbnail.image }

    func setThumbnail(_ image: NSImage?) {
        let hasFrame = image != nil
        if hasFrame != hasDecodedThumbnail {
            NSLayoutConstraint.deactivate(hasFrame ? textLayout : filmLayout)
            NSLayoutConstraint.activate(hasFrame ? filmLayout : textLayout)
            needsDisplay = true
        }
        thumbnail.showFrame(image)
    }
}

/// The row keeps its height when a frame arrives, so subsequent seek targets stay put.
final class ChapterThumbnail: NSImageView {
    private lazy var imageWidth = widthAnchor.constraint(equalToConstant: 0)
    private let frameWidth: CGFloat

    init(width: CGFloat = 56) {
        frameWidth = width
        super.init(frame: .zero)
        setAccessibilityElement(false)
        wantsLayer = true
        layer?.cornerRadius = width > 56 ? 8 : 5
        layer?.cornerCurve = .continuous
        layer?.masksToBounds = true
        imageScaling = .scaleAxesIndependently
        isHidden = true
        NSLayoutConstraint.activate([imageWidth, heightAnchor.constraint(equalToConstant: (width * 9 / 16).rounded())])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func showFrame(_ frame: NSImage?) {
        image = frame
        imageWidth.constant = frame == nil ? 0 : frameWidth
        isHidden = frame == nil
    }
}

final class BookmarkRowView: NSView, NSTextFieldDelegate {
    let row: BookmarkRow
    var onJump: ((Double) -> Void)?
    var onRenameRequest: ((Double) -> Void)?
    var onRenameCommit: ((Double, String) -> Void)?
    var onRenameCancel: (() -> Void)?
    var onRemove: ((Double) -> Void)?

    let thumbnailView = ChapterThumbnail()
    let titleLabel: NSTextField
    let renameField = NSTextField()
    let timeLabel: NSTextField
    let renameButton = TransportOverlay.iconButton("pencil", "Rename bookmark")
    let removeButton = TransportOverlay.iconButton("minus", "Remove bookmark")
    private var cancelledEdit = false
    private(set) var isEditing = false

    init(row: BookmarkRow) {
        self.row = row
        titleLabel = UpNextMaterial.label(row.title, size: 13, color: UpNextMaterial.ink)
        timeLabel = UpNextMaterial.label(row.timeLabel, size: 11, weight: .medium, color: UpNextMaterial.muted)
        timeLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .medium)
        super.init(frame: .zero)

        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("\(row.title), \(row.timeLabel)")

        toolTip = row.title
        renameField.font = .systemFont(ofSize: 13)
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

            titleLabel.leadingAnchor.constraint(equalTo: thumbnailView.trailingAnchor, constant: 8),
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

    var hasDecodedThumbnail: Bool { thumbnailView.image != nil }

    func setThumbnail(_ image: NSImage?) {
        thumbnailView.showFrame(image)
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

    override func hitTest(_ point: NSPoint) -> NSView? {
        let target = super.hitTest(point)
        if target === titleLabel || target === timeLabel || target === thumbnailView { return self }
        return target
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
        NSColor.labelColor.withAlphaComponent(0.05).setFill()
        path.fill()
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        super.hitTest(point) == nil ? nil : self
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
        bezelStyle = .rounded
        title = "Add bookmark at current position"
        font = .systemFont(ofSize: 12, weight: .medium)
        image = UpNextMaterial.symbol("plus", size: 13)
        imagePosition = .imageLeft
        setAccessibilityLabel("Add bookmark at current position")
        heightAnchor.constraint(equalToConstant: 36).isActive = true
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }
}
