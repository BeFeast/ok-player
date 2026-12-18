import AppKit
import QuartzCore

/// Pure AppKit presentation for local sidecar, cached, and on-demand LRCLIB lyrics.
///
/// All LRC parsing, sidecar discovery, LRCLIB HTTP matching, disk caching,
/// privacy/opt-in rules, fallback text, and active-line timing come from
/// `okp-core` via `okp-session` (`LyricsLookupSnapshot`); this view only
/// renders rows/status states and forwards explicit user actions.
final class LyricsPanelView: PalettePanel {
    var onSeek: ((Double) -> Void)?
    var onLookupOnline: (() -> Void)?
    var onCancelLookup: (() -> Void)?
    var onStageChanged: (() -> Void)?
    var onClose: (() -> Void)?
    var usesMusicSurface = true {
        didSet {
            guard oldValue != usesMusicSurface else { return }
            updateRowTypography()
            pendingScrollIndex = displayed.activeIndex
            needsLayout = true
            needsDisplay = true
        }
    }
    var reduceMotion = false
    var playbackRate = 0.0
    var playbackSpeed = 1.0
    let practiceBar = LyricsPracticeBar()
    private(set) var presentation: LyricsPresentationWindow?
    private var notice: Timer?

    private(set) var displayed = LyricsLookupSnapshot.empty
    private(set) var syncedRowButtons: [LyricLineButton] = []
    private(set) var plainRowLabels: [NSTextField] = []

    let headerLabel = NSTextField(labelWithString: "LYRICS")
    let originBadgeLabel = NSTextField(labelWithString: "")
    let stageButton = NSButton(title: "Stage", target: nil, action: nil)
    let stage = LyricsStageView()
    let closeButton = TransportOverlay.iconButton("xmark", "Hide Lyrics")
    let scrollView = NSScrollView()
    let fallbackIcon = NSImageView()
    let loadingSpinner = NSProgressIndicator()
    let fallbackMessageLabel = NSTextField(wrappingLabelWithString: "")
    let fallbackDetailLabel = NSTextField(wrappingLabelWithString: "")
    let lookupButton = AccentButton(label: "Look up online", target: nil, action: nil)
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)

    private let listView = FlippedLyricsDocumentView()
    private let fallbackView = FlippedLyricsDocumentView()
    private let quote = NSImageView()
    private let edgeFade = CAGradientLayer()
    private var lastSheetKey: SheetKey?
    private var pendingScrollIndex: Int?

    private struct SheetKey: Equatable {
        let source: MediaSource?
        let generation: UInt64
        let state: LyricsLookupState
        let origin: LyricsSourceKind
        let header: String
        let message: String?
        let detail: String?
        let lines: [LyricsLineView]
        let lookupInFlight: Bool
        let canLookupOnline: Bool
        let privateSession: Bool
    }

    var displayedState: LyricsLookupState { displayed.state }
    var displayedOrigin: LyricsSourceKind { displayed.origin }
    var displayedSource: MediaSource? { displayed.source }
    var displayedGeneration: UInt64 { displayed.generation }
    var displayedActiveIndex: Int? { displayed.activeIndex }
    var stageRequested: Bool { stageButton.state == .on }
    var headerText: String { headerLabel.stringValue }
    var fallbackText: String { fallbackMessageLabel.stringValue }
    var fallbackDetailText: String { fallbackDetailLabel.stringValue }
    var scrollOffsetY: CGFloat { scrollView.contentView.bounds.origin.y }

    override var isFlipped: Bool { true }

    init() {
        super.init(fill: NSColor.panelTint(opacity: 0.80),
                   border: NSColor.labelColor.withAlphaComponent(0.09), radius: 16)
        installBackdrop()
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Lyrics")

        quote.image = NSImage(systemSymbolName: "quote.bubble", accessibilityDescription: nil)
        quote.contentTintColor = .controlAccentColor
        quote.setAccessibilityElement(false)
        headerLabel.font = .systemFont(ofSize: 11, weight: .bold)
        headerLabel.textColor = .labelColor
        headerLabel.lineBreakMode = .byTruncatingTail
        originBadgeLabel.alignment = .right
        originBadgeLabel.font = .systemFont(ofSize: 11, weight: .medium)
        originBadgeLabel.textColor = .secondaryLabelColor
        originBadgeLabel.isHidden = true
        closeButton.contentTintColor = .secondaryLabelColor
        closeButton.target = self
        closeButton.action = #selector(closePressed)
        stageButton.isHidden = true
        stageButton.controlSize = .small
        stageButton.bezelStyle = .rounded
        stageButton.setButtonType(.pushOnPushOff)
        stageButton.keyEquivalent = "k"
        stageButton.keyEquivalentModifierMask = [.command, .option]
        stageButton.setAccessibilityLabel("Karaoke Stage")
        stageButton.toolTip = "Toggle Karaoke Stage (⌥⌘K)"
        stageButton.target = self
        stageButton.action = #selector(toggleStage)
        stage.isHidden = true
        stage.onSeek = { [weak self] seconds in self?.onSeek?(seconds) }
        practiceBar.isHidden = true
        practiceBar.onPresentation = { [weak self] in self?.togglePresentation() }
        practiceBar.visibleLine = { [weak self] in
            guard let self else { return nil }
            if self.stage.current.isEnabled { return self.stage.visibleIndex }
            if self.stage.upcoming.isEnabled { return (self.stage.visibleIndex ?? -1) + 1 }
            return nil
        }

        scrollView.drawsBackground = false
        scrollView.borderType = .noBorder
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = false
        scrollView.autohidesScrollers = true
        scrollView.scrollerStyle = .overlay
        scrollView.documentView = listView
        scrollView.wantsLayer = true
        edgeFade.colors = [NSColor.clear.cgColor, NSColor.black.cgColor, NSColor.black.cgColor, NSColor.clear.cgColor]
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(accessibilityChanged), name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil)

        fallbackIcon.imageScaling = .scaleProportionallyDown
        fallbackIcon.setAccessibilityElement(false)
        loadingSpinner.style = .spinning
        loadingSpinner.controlSize = .small
        loadingSpinner.isDisplayedWhenStopped = false
        loadingSpinner.isHidden = true

        fallbackMessageLabel.alignment = .center
        fallbackMessageLabel.font = .systemFont(ofSize: 14, weight: .semibold)
        fallbackMessageLabel.textColor = .labelColor
        fallbackDetailLabel.alignment = .center
        fallbackDetailLabel.font = .systemFont(ofSize: 12, weight: .regular)
        fallbackDetailLabel.textColor = .secondaryLabelColor

        lookupButton.target = self
        lookupButton.action = #selector(lookupPressed)
        lookupButton.isHidden = true
        lookupButton.setAccessibilityLabel("Look up lyrics online")

        cancelButton.bezelStyle = .rounded
        cancelButton.controlSize = .regular
        cancelButton.target = self
        cancelButton.action = #selector(cancelPressed)
        cancelButton.isHidden = true
        cancelButton.setAccessibilityLabel("Cancel lyrics lookup")

        for view in [fallbackIcon, fallbackMessageLabel, fallbackDetailLabel,
                     lookupButton, cancelButton] as [NSView] {
            fallbackView.addSubview(view)
        }

        for view in [quote, originBadgeLabel, headerLabel, stageButton, closeButton, loadingSpinner, scrollView, stage, practiceBar] as [NSView] {
            addSubview(view)
        }
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    deinit { NSWorkspace.shared.notificationCenter.removeObserver(self) }

    @objc private func accessibilityChanged(_ notification: Notification) {
        syncedRowButtons.forEach { $0.updateInk() }
        needsLayout = true
    }

    private func layoutEdgeFade() {
        let workspace = NSWorkspace.shared
        guard !syncedRowButtons.isEmpty, scrollView.bounds.height > 100,
              !workspace.accessibilityDisplayShouldIncreaseContrast,
              !workspace.accessibilityDisplayShouldReduceTransparency else {
            scrollView.layer?.mask = nil
            return
        }
        // Mask the viewport, never the document. The edges stay fixed as the
        // playhead advances or the user scrolls through the song manually.
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        let edge = min(0.14, 26 / Double(scrollView.bounds.height))
        edgeFade.frame = scrollView.bounds
        edgeFade.locations = [0, NSNumber(value: edge), NSNumber(value: 1 - edge), 1]
        if scrollView.layer?.mask !== edgeFade { scrollView.layer?.mask = edgeFade }
        CATransaction.commit()
    }

    override func layout() {
        super.layout()
        let headerHeight: CGFloat = usesMusicSurface || bounds.height < 180 ? 36 : 42
        let sideInset: CGFloat = usesMusicSurface ? 18 : 20
        let center = headerHeight / 2
        closeButton.frame = NSRect(x: bounds.width - 34, y: center - 14, width: 28, height: 28)
        let badgeWidth: CGFloat = originBadgeLabel.isHidden ? 0 : ceil(originBadgeLabel.intrinsicContentSize.width)
        stageButton.frame = NSRect(x: max(4, closeButton.frame.minX - 64), y: center - 11, width: 60, height: 22)
        let trailing = (stageButton.isHidden ? closeButton.frame.minX : stageButton.frame.minX) - 6
        originBadgeLabel.frame = NSRect(x: trailing - badgeWidth, y: center - 8, width: badgeWidth, height: 16)
        loadingSpinner.frame = NSRect(x: trailing - 16, y: center - 8, width: 16, height: 16)
        let headerEnd = loadingSpinner.isHidden ? originBadgeLabel.frame.minX : loadingSpinner.frame.minX
        quote.frame = NSRect(x: sideInset - 2, y: center - 9, width: 18, height: 18)
        let start = quote.frame.maxX + 6
        headerLabel.frame = NSRect(x: start, y: center - 8, width: max(0, headerEnd - start - 6), height: 16)

        let previousSize = scrollView.bounds.size
        scrollView.frame = NSRect(x: 0, y: headerHeight,
                                  width: bounds.width, height: max(0, bounds.height - headerHeight - 6))
        let toolbarHeight = min(34, scrollView.frame.height)
        let stageHeight = floor(scrollView.frame.height - toolbarHeight)
        stage.frame = NSRect(x: 0, y: headerHeight, width: bounds.width, height: stageHeight)
        practiceBar.frame = NSRect(x: 0, y: stage.frame.maxY, width: bounds.width, height: toolbarHeight)
        let viewport = scrollView.contentView.bounds.size
        layoutEdgeFade()
        if scrollView.documentView === fallbackView {
            layoutFallback(in: viewport, sideInset: sideInset)
            return
        }
        layoutRows(in: viewport, sideInset: sideInset)
        if previousSize != scrollView.bounds.size { pendingScrollIndex = displayed.activeIndex }
        if let pending = pendingScrollIndex, viewport.height > 20, syncedRowButtons.indices.contains(pending) {
            pendingScrollIndex = nil
            scrollRowToCenter(pending)
        }
    }

    /// Update the rendered lyrics from the session's snapshot. Rebuilds row views
    /// only when the sheet changes; moves highlight and auto-scrolls when only
    /// `activeIndex` changes.
    func show(_ snapshot: LyricsLookupSnapshot) {
        let key = SheetKey(
            source: snapshot.source, generation: snapshot.generation,
            state: snapshot.state, origin: snapshot.origin, header: snapshot.header,
            message: snapshot.message, detail: snapshot.detail, lines: snapshot.lines,
            lookupInFlight: snapshot.lookupInFlight, canLookupOnline: snapshot.canLookupOnline,
            privateSession: snapshot.privateSession)
        let previousActive = displayed.activeIndex
        displayed = snapshot
        if key != lastSheetKey {
            lastSheetKey = key
            rebuild(snapshot)
            if let active = snapshot.activeIndex {
                applyActiveIndex(active, previous: nil)
            }
        } else if snapshot.activeIndex != previousActive {
            applyActiveIndex(snapshot.activeIndex, previous: previousActive)
        }
        updateStage()
    }

    @objc private func toggleStage() {
        updateStage()
        onStageChanged?()
        if stage.isHidden, let index = displayed.activeIndex { scrollRowToCenter(index) }
    }

    private func updateStage() {
        stageButton.isHidden = displayed.state != .synced
        stage.isHidden = stageButton.isHidden || !stageRequested
        scrollView.isHidden = !stage.isHidden
        practiceBar.isHidden = stage.isHidden || isHidden
        if practiceBar.isHidden {
            dismissStage()
        } else {
            stage.show(displayed, rate: playbackRate)
            practiceBar.show(displayed, playbackSpeed: playbackSpeed)
            if notice == nil {
                headerLabel.stringValue = displayed.practice?.guidePercent.map { "GUIDE \($0)%" } ?? displayed.header
            }
        }
    }

    func togglePresentation() {
        if let presentation {
            presentation.close()
            return
        }
        guard !stage.isHidden, !isHidden else { return }
        let screen = LyricsPresentationWindow()
        screen.onDismiss = { [weak self] in
            self?.stage.mirror = nil
            self?.presentation = nil
            self?.practiceBar.presenting(false)
        }
        presentation = screen
        screen.stage.onSeek = { [weak self] seconds in
            self?.stage.cancelTransitions()
            self?.onSeek?(seconds)
        }
        stage.mirror = screen.stage
        practiceBar.presenting(true)
        screen.present(from: window)
    }

    func dismissStage() {
        presentation?.close()
        stage.clear()
        practiceBar.isHidden = true
        if notice != nil || displayed.practice?.guidePercent != nil {
            notice?.invalidate()
            notice = nil
            headerLabel.stringValue = displayed.header
            headerLabel.toolTip = nil
        }
    }

    func showPracticeNotice(_ message: String) {
        notice?.invalidate()
        headerLabel.stringValue = message
        headerLabel.toolTip = message
        let timer = Timer(timeInterval: 4, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.notice = nil
                self.headerLabel.stringValue = self.displayed.header
                self.headerLabel.toolTip = nil
            }
        }
        notice = timer
        RunLoop.main.add(timer, forMode: .common)
    }

    /// Immediately clear all rows and reset to unavailable (used on track switch).
    func clear() {
        show(.empty)
    }

    /// Whether the synced row at `index` is currently visible inside the scroll viewport.
    func isRowVisibleInViewport(_ index: Int) -> Bool {
        guard syncedRowButtons.indices.contains(index) else { return false }
        layoutSubtreeIfNeeded()
        let visible = scrollView.documentVisibleRect
        guard !visible.isEmpty else { return false }
        return visible.intersects(syncedRowButtons[index].frame)
    }

    private func rebuild(_ snapshot: LyricsLookupSnapshot) {
        for view in listView.subviews { view.removeFromSuperview() }
        syncedRowButtons.removeAll()
        plainRowLabels.removeAll()
        pendingScrollIndex = nil
        headerLabel.stringValue = snapshot.header
        updateOriginBadge(for: snapshot)
        let hasLyrics = snapshot.state == .synced || snapshot.state == .plain
        scrollView.documentView = hasLyrics ? listView : fallbackView
        scrollView.contentView.scroll(to: .zero)
        scrollView.reflectScrolledClipView(scrollView.contentView)
        lookupButton.isHidden = true
        cancelButton.isHidden = true
        loadingSpinner.isHidden = snapshot.state != .loading
        if loadingSpinner.isHidden {
            loadingSpinner.stopAnimation(nil)
        } else {
            loadingSpinner.startAnimation(nil)
        }

        switch snapshot.state {
        case .synced:
            for (index, line) in snapshot.lines.enumerated() {
                let button = LyricLineButton(line: line, compact: usesMusicSurface)
                button.tag = index
                button.target = self
                button.action = #selector(lyricRowClicked(_:))
                listView.addSubview(button)
                syncedRowButtons.append(button)
            }
            setAccessibilityValue("Synced lyrics, \(snapshot.lines.count) lines")

        case .plain:
            for line in snapshot.lines {
                let label = NSTextField(wrappingLabelWithString: line.text)
                label.font = plainFont
                label.textColor = .labelColor
                label.setAccessibilityRole(.staticText)
                listView.addSubview(label)
                plainRowLabels.append(label)
            }
            setAccessibilityValue("Plain lyrics, \(snapshot.lines.count) lines")

        case .missing, .invalid, .loading, .unavailable, .instrumental, .notFound, .error:
            let (symbol, message, detail) = fallbackContent(for: snapshot)
            fallbackIcon.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)?
                .withSymbolConfiguration(.init(pointSize: 24, weight: .regular))
            fallbackIcon.contentTintColor = snapshot.state == .error || snapshot.state == .invalid
                ? .systemOrange : .secondaryLabelColor
            fallbackMessageLabel.stringValue = message
            fallbackDetailLabel.stringValue = detail
            fallbackDetailLabel.isHidden = detail.isEmpty

            let showCancel = snapshot.state == .loading && snapshot.lookupInFlight
            cancelButton.isHidden = !showCancel
            let showLookup = !showCancel && snapshot.canLookupOnline
            lookupButton.isHidden = !showLookup
            if showLookup {
                let title = (snapshot.state == .notFound || snapshot.state == .error) ? "Try again" : "Look up online"
                lookupButton.title = title
                lookupButton.setAccessibilityLabel(title)
            }
            setAccessibilityValue(message)
        }
        needsLayout = true
        needsDisplay = true
    }

    private func updateOriginBadge(for snapshot: LyricsLookupSnapshot) {
        let label: String? = switch snapshot.origin {
        case .cache: "Cached"
        case .lrclibExact: "LRCLIB"
        case .lrclibSearch: "LRCLIB"
        case .karaoke: "Karaoke"
        case .sidecar, .none: nil
        }
        if let label, snapshot.state == .synced || snapshot.state == .plain || snapshot.state == .instrumental {
            originBadgeLabel.stringValue = label
            originBadgeLabel.isHidden = false
        } else {
            originBadgeLabel.stringValue = ""
            originBadgeLabel.isHidden = true
        }
    }

    private func fallbackContent(for snapshot: LyricsLookupSnapshot) -> (String, String, String) {
        switch snapshot.state {
        case .missing:
            let symbol = snapshot.privateSession ? "lock" : "music.note"
            let message = snapshot.message ?? "No lyrics found for this track"
            let detail = snapshot.detail ?? "Place a matching .lrc file next to the audio file."
            return (symbol, message, detail)
        case .invalid:
            return ("exclamationmark.triangle",
                    snapshot.message ?? "Local lyrics file could not be read",
                    snapshot.detail ?? "Check that the sidecar .lrc file contains valid UTF-8 lyrics.")
        case .loading:
            return ("ellipsis.circle",
                    snapshot.message ?? "Loading local lyrics…",
                    snapshot.detail ?? "")
        case .instrumental:
            return ("waveform",
                    snapshot.message ?? "Instrumental track",
                    snapshot.detail ?? "LRCLIB marks this track as instrumental.")
        case .notFound:
            return ("magnifyingglass",
                    snapshot.message ?? "No lyrics found on LRCLIB",
                    snapshot.detail ?? "No matching lyrics were returned for this track's metadata.")
        case .error:
            return ("exclamationmark.triangle",
                    snapshot.message ?? "Online lyrics lookup failed",
                    snapshot.detail ?? "Try again later.")
        case .unavailable, .synced, .plain:
            return ("music.note", snapshot.message ?? "Lyrics unavailable", snapshot.detail ?? "")
        }
    }

    private func applyActiveIndex(_ active: Int?, previous: Int?) {
        // Touch at most two groups of three. A seek across a long song costs
        // the same as advancing to the very next line.
        let indices = syncedRowButtons.indices
        if let previous, indices.contains(previous) {
            for index in (previous - 1)...(previous + 1) where indices.contains(index) {
                syncedRowButtons[index].setEmphasis(.distant)
            }
        }
        pendingScrollIndex = nil
        guard let active, indices.contains(active) else { return }
        for index in [active - 1, active + 1] where indices.contains(index) {
            syncedRowButtons[index].setEmphasis(.nearby)
        }
        let row = syncedRowButtons[active]
        row.setEmphasis(.current)
        // The type metrics never change on a tick, so following the playhead does
        // not require measuring the entire sheet again.
        if row.frame.height > 0 && scrollView.contentView.bounds.height > 20 {
            scrollRowToCenter(active)
        } else {
            pendingScrollIndex = active
            needsLayout = true
        }
    }

    private func scrollRowToCenter(_ index: Int) {
        guard syncedRowButtons.indices.contains(index) else { return }
        let rowFrame = syncedRowButtons[index].frame
        let clipHeight = scrollView.contentView.bounds.height
        let docHeight = listView.frame.height
        guard clipHeight > 0, docHeight > clipHeight else { return }
        let targetY = max(0, min(rowFrame.midY - clipHeight / 2, docHeight - clipHeight))
        let target = NSPoint(x: 0, y: targetY)
        scrollView.contentView.scroll(to: target)
        scrollView.reflectScrolledClipView(scrollView.contentView)
    }

    private func layoutRows(in viewport: NSSize, sideInset: CGFloat) {
        // The first and last lines need enough space to reach the same reading
        // position as every verse in between, including after a size change.
        let margin = syncedRowButtons.isEmpty ? sideInset : sideInset + 6
        let textWidth = min(540, max(0, viewport.width - 2 * margin))
        var y: CGFloat = 8
        if !syncedRowButtons.isEmpty {
            let width = textWidth + 2 * LyricLineButton.textInset
            let x = (viewport.width - width) / 2
            for (index, button) in syncedRowButtons.enumerated() {
                let height = button.measuredHeight(forWidth: width)
                if index == 0 { y = max(0, (viewport.height - height) / 2) }
                button.frame = NSRect(x: x, y: y, width: width, height: height)
                y += height
            }
            if let last = syncedRowButtons.last {
                y += max(0, (viewport.height - last.frame.height) / 2)
            }
        } else {
            let x = (viewport.width - textWidth) / 2
            for label in plainRowLabels {
                let height = max(20, measuredHeight(of: label, width: textWidth))
                label.frame = NSRect(x: x, y: y, width: textWidth, height: height)
                y += height + 10
            }
        }
        listView.frame = NSRect(x: 0, y: 0, width: viewport.width, height: max(viewport.height, y))
    }

    private func measuredHeight(of label: NSTextField, width: CGFloat) -> CGFloat {
        let box = NSRect(x: 0, y: 0, width: width, height: .greatestFiniteMagnitude)
        return ceil(label.cell?.cellSize(forBounds: box).height ?? label.intrinsicContentSize.height)
    }

    private func layoutFallback(in viewport: NSSize, sideInset: CGFloat) {
        let width = min(360, max(0, viewport.width - 2 * sideInset))
        let x = (viewport.width - width) / 2
        let messageHeight = measuredHeight(of: fallbackMessageLabel, width: width)
        let detailHeight = fallbackDetailLabel.isHidden ? 0 : measuredHeight(of: fallbackDetailLabel, width: width)
        let action: NSButton? = !cancelButton.isHidden ? cancelButton : (!lookupButton.isHidden ? lookupButton : nil)
        let buttonHeight = action.map { max(28, ceil($0.intrinsicContentSize.height)) } ?? 0
        let textHeight = messageHeight + (detailHeight > 0 ? detailHeight + 4 : 0)
        let contentHeight = textHeight + (buttonHeight > 0 ? buttonHeight + 8 : 0)
        fallbackIcon.isHidden = displayed.state == .loading || contentHeight + 56 > viewport.height
        let iconSpace: CGFloat = fallbackIcon.isHidden ? 0 : 36
        let top = max(2, floor((viewport.height - iconSpace - contentHeight) / 2))
        fallbackView.frame = NSRect(x: 0, y: 0, width: viewport.width,
                                    height: max(viewport.height, top + iconSpace + contentHeight + 2))
        fallbackIcon.frame = NSRect(x: viewport.width / 2 - 14, y: top, width: 28, height: 28)
        fallbackMessageLabel.frame = NSRect(x: x, y: top + iconSpace, width: width, height: messageHeight)
        fallbackDetailLabel.frame = NSRect(x: x, y: fallbackMessageLabel.frame.maxY + 4,
                                           width: width, height: detailHeight)
        if let action {
            let buttonWidth = min(width, max(108, ceil(action.intrinsicContentSize.width)))
            action.frame = NSRect(x: (viewport.width - buttonWidth) / 2, y: top + iconSpace + textHeight + 8,
                                  width: buttonWidth, height: buttonHeight)
        }
    }

    private var plainFont: NSFont { .systemFont(ofSize: usesMusicSurface ? 16 : 19, weight: .medium) }

    private func updateRowTypography() {
        for button in syncedRowButtons { button.compact = usesMusicSurface }
        for label in plainRowLabels { label.font = plainFont }
    }

    @objc private func lyricRowClicked(_ sender: LyricLineButton) {
        guard syncedRowButtons.indices.contains(sender.tag) else { return }
        onSeek?(sender.line.timeSeconds)
    }

    @objc private func lookupPressed() {
        onLookupOnline?()
    }

    @objc private func cancelPressed() {
        onCancelLookup?()
    }

    @objc private func closePressed() {
        onClose?()
    }
}

/// One clickable synced lyric line button.
final class LyricLineButton: NSButton {
    enum Emphasis { case current, nearby, distant }
    static let textInset: CGFloat = 18
    let line: LyricsLineView
    var compact: Bool {
        didSet { updateTypography() }
    }
    private var emphasis = Emphasis.distant
    var isActiveLine: Bool { emphasis == .current }

    func setEmphasis(_ emphasis: Emphasis) {
        guard emphasis != self.emphasis else { return }
        self.emphasis = emphasis
        setAccessibilityValue(isActiveLine ? "Current line" : nil)
        updateInk()
    }

    func updateInk() {
        // Keep AppKit's adaptive foreground. Resolving its alpha into a new
        // NSColor before this row joins the window can freeze the wrong theme.
        label.textColor = .labelColor
        if isActiveLine || hovered || NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast {
            label.alphaValue = 1
        } else {
            label.alphaValue = emphasis == .nearby ? 0.74 : 0.55
        }
        needsDisplay = true
    }

    private var hovered = false { didSet { updateInk() } }
    private var tracking: NSTrackingArea?
    private let label = NSTextField(wrappingLabelWithString: "")

    override var isFlipped: Bool { true }

    init(line: LyricsLineView, compact: Bool) {
        self.line = line
        self.compact = compact
        super.init(frame: .zero)
        isBordered = false
        title = ""
        setButtonType(.momentaryChange)
        focusRingType = .none
        updateInk()
        label.setAccessibilityElement(false)
        label.stringValue = line.text
        label.isEditable = false
        label.isSelectable = false
        label.drawsBackground = false
        label.isBezeled = false
        addSubview(label)
        setAccessibilityRole(.button)
        setAccessibilityLabel(line.isGap ? "Instrumental break" : line.text)
        setAccessibilityHelp("Seek to this line")
        updateTypography()
    }

    required init?(coder: NSCoder) { fatalError("Use init(line:compact:)") }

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

    override func hitTest(_ point: NSPoint) -> NSView? {
        super.hitTest(point) == nil ? nil : self
    }

    override func layout() {
        super.layout()
        guard bounds.width > 2 * Self.textInset, bounds.height > 14 else { return }
        label.frame = bounds.insetBy(dx: Self.textInset, dy: 7)
    }

    override func draw(_ dirtyRect: NSRect) {
        let rect = bounds.insetBy(dx: 1, dy: 1)
        let target = NSBezierPath(roundedRect: rect, xRadius: 8, yRadius: 8)
        if hovered || isHighlighted {
            NSColor.labelColor.withAlphaComponent(isHighlighted ? 0.12 : 0.06).setFill()
            target.fill()
        }
        if isActiveLine {
            NSColor.controlAccentColor.setFill()
            for (index, height) in [CGFloat(7), 15, 10].enumerated() {
                let mark = NSRect(x: 3 + CGFloat(index) * 4, y: bounds.midY - height / 2, width: 2.5, height: height)
                NSBezierPath(roundedRect: mark, xRadius: 1.25, yRadius: 1.25).fill()
            }
        }
        if window?.firstResponder === self {
            NSColor.keyboardFocusIndicatorColor.setStroke()
            target.lineWidth = 2
            target.stroke()
        }
    }

    func measuredHeight(forWidth width: CGFloat) -> CGFloat {
        let inner = max(40, width - 2 * Self.textInset)
        let size = label.cell?.cellSize(forBounds: NSRect(x: 0, y: 0, width: inner, height: .greatestFiniteMagnitude))
            ?? CGSize(width: inner, height: 22)
        return ceil(size.height) + 14
    }

    private func updateTypography() {
        let base = NSFont.systemFont(ofSize: compact ? 19 : 26, weight: .bold)
        let rounded = base.fontDescriptor.withDesign(.rounded)
        label.font = rounded.flatMap { NSFont(descriptor: $0, size: base.pointSize) } ?? base
    }
}

private final class FlippedLyricsDocumentView: NSView {
    override var isFlipped: Bool { true }
}
