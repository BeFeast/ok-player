import AppKit

/// The bottom transport surface and the input that reveals it over video.
final class TransportOverlay: NSView, NSMenuDelegate {
    enum Pin: Hashable { case pointer, scrub, volume, menu, panel, tracks, context }

    struct Slot {
        let id: String
        let view: NSView
        let minWidth: Int
        let required: Bool
        let menuItem: (() -> NSMenuItem)?
    }

    /// Sends a command to the session.
    var dispatch: ((Command) -> Void)?
    /// The session's transport view, at a drag position when one is given.
    var query: ((Double?) -> TransportView?)?
    /// Whether the registry has Play / Pause switched on. While something opens it says so only for a
    /// film that went on by itself after an update, which Pause takes back.
    var playPauseEnabled: (() -> Bool)?
    var querySeekDetails: (() -> SeekDetailsView?)?
    var querySeekPreview: ((Double) -> SeekPreviewView?)?
    var copyPreviewFrame: ((String) -> NSImage?)?
    var onClearAbLoop: (() -> Void)?
    var queryLayout: ((Int, [OscSlotMeasure]) -> OscBarLayout?)? {
        didSet { invalidateSlotLayout() }
    }
    weak var playlist: SessionPlaylist?
    /// The window already redacts addresses and credentials in media titles.
    var mediaTitle: (() -> String?)?
    var onChapters: (() -> Void)?
    var onQueue: (() -> Void)?

    /// The More menu exposes chapter actions separately from the two playlist arrows.
    var onPrevious: (() -> Void)? { didSet { updateStepButtons() } }
    var onNext: (() -> Void)? { didSet { updateStepButtons() } }
    /// Whether the active media can step to a previous or next chapter.
    var chapterSteps = (previous: false, next: false) { didSet { updateStepButtons() } }
    /// Called whenever the controls show or hide.
    var onRevealChange: ((Bool) -> Void)?
    /// The session owning subtitles for the video surface this overlay fills.
    weak var subtitleSession: SessionClient?
    /// Where keyboard focus goes when the scrubber may no longer hold it (the
    /// controls hid, or the media cannot be sought): the video.
    weak var focusReturn: NSView?

    let autoHide: AutoHide
    let scrim = TransportScrim()
    private static let panelRadius: CGFloat = 16
    let panel = PalettePanel(fill: PaletteRole.surface.transport.withAlphaComponent(0.94),
                             border: PaletteRole.borderSubtle.transport, radius: TransportOverlay.panelRadius)
    let artwork = NSImageView()
    let titleLabel = NSTextField(labelWithString: "")
    let detailLabel = NSTextField(labelWithString: "")
    let queuePreviousButton = TransportOverlay.iconButton("backward.end.fill", "Previous item")
    let queueNextButton = TransportOverlay.iconButton("forward.end.fill", "Next item")
    let chaptersButton = TransportOverlay.iconButton("book", "Chapters")
    let queueButton = TransportOverlay.iconButton("music.note.list", "Up Next")
    private let divider = PaletteSurface(fill: .borderSubtle)
    let scrubber = ScrubberView()
    let elapsedLabel = NSTextField(labelWithString: "--:--")
    let trailingLabel = NSButton(title: "--:--", target: nil, action: nil)
    let previousButton = TransportOverlay.iconButton("backward.end.fill", "Previous chapter")
    let playButton = TransportOverlay.iconButton("play.fill", "Play")
    let nextButton = TransportOverlay.iconButton("forward.end.fill", "Next chapter")
    let speedButton = TransportTextButton(title: "1.00×", label: "Playback speed")
    let muteButton = TransportOverlay.iconButton("speaker.wave.2.fill", "Mute")
    let volumeSlider = VolumeSliderView()
    let volumeReadout = VolumeReadoutField()
    let volumeCapsule = NSView()
    private var volumePointer: NSPoint?
    let fullscreenButton = TransportOverlay.iconButton("arrow.up.left.and.arrow.down.right", "Enter Full Screen")
    let moreButton = TransportOverlay.iconButton("ellipsis", "More")
    let seekPreview = SeekPreviewTooltip()
    let abLoopBadge = AbLoopBadgeView()
    private(set) var seekDetails: SeekDetailsView?
    private var hoverAnchorX: CGFloat?
    private(set) var slots: [Slot] = []
    private(set) var collapsed: [Slot] = []
    private var pins: Set<Pin> = []
    private var openMenus: Set<ObjectIdentifier> = []
    private var pointerInside = false
    private var consumedPanelPress = false
    private(set) var cursorHidden = false
    var onMenuOpen: ((NSMenu) -> Void)?
    var moreActions: (() -> [NSMenuItem])?
    var acceptsVolumeWheel = true
    /// Option-click on the speaker or the inline volume control sets exactly 100 %
    /// (Linux Ctrl-click, #282); off only for the hosted negative control.
    var acceptsUnityReset = true
    var collapsesSlots = true
    /// Shift the actual playback title for the hosted alignment negative control.
    var verificationTitleOffset: CGFloat = 0

    /// The last transport view the session gave.
    private(set) var transport: TransportView?
    private var snapshot = SessionSnapshot()
    private var scrub = ScrubState()
    private var trailing = TrailingTime.total
    private var scrollSteps = VolumeScrollAccumulator()
    private var surface: OscSurface?
    private var subtitleClearance: (height: CGFloat, bottom: CGFloat)?
    private var windowObservers: [NSObjectProtocol] = []
    private var layoutWidth: Int?
    private var suspended = false

    init(hideTimer: HideTimer = MainQueueHideTimer()) {
        autoHide = AutoHide(timer: hideTimer)
        super.init(frame: .zero)
        autoHide.onChange = { [weak self] revealed in self?.revealChanged(revealed) }
        buildPanel()
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                                       owner: self, userInfo: nil))
        for view in [scrim, panel, abLoopBadge, seekPreview] { view.isHidden = true }
    }

    required init?(coder: NSCoder) { fatalError("Use init(hideTimer:)") }

    override func layout() {
        super.layout()
        layoutSlots()
        updateSubtitleClearance()
    }

    private func updateSubtitleClearance() {
        guard !suspended, let subtitleSession, bounds.height > 0 else { return }
        let coversVideo = surface?.hitTestable == true && !panel.isHidden
        let top = panel.frame.maxY
        guard !coversVideo || panel.frame.height > 0 else { return }
        // Both the panel and the video use view points, including on Retina.
        let bottom = coversVideo ? top - bounds.minY + 8 : 0
        let height = bounds.height
        if let previous = subtitleClearance, previous.height == height, previous.bottom == bottom { return }
        if subtitleSession.setSubtitleClearance(surfaceHeight: height, obscuredBottom: bottom) {
            subtitleClearance = (height, bottom)
        }
    }

    // MARK: Session

    /// The session reported a batch; `snapshot` is the store's state after it.
    func sessionChanged(_ snapshot: SessionSnapshot) {
        let sourceChanged = self.snapshot.source != snapshot.source
            || (snapshot.status == .opening && self.snapshot.status != .opening)
        if sourceChanged {
            endScrub()
            scrubber.resetClipMark()
            closeVolume()
            hideSeekPreview()
            showArtwork(nil, for: nil)
        }
        self.snapshot = snapshot
        updateMedia()
        if !suspended {
            refresh()
            refreshSeekDetails(sourceChanged: sourceChanged)
        }
    }

    func refreshSeekDetails(sourceChanged: Bool = false) {
        guard let view = querySeekDetails?() else { return }
        let generationChanged = seekDetails?.sourceGeneration != view.sourceGeneration
        seekDetails = view
        scrubber.abLoop = view.abLoop
        abLoopBadge.update(view.abLoop)
        if sourceChanged || generationChanged {
            seekPreview.resetForSourceChange(generation: view.sourceGeneration)
            hoverAnchorX = nil
        }
        syncAbLoopBadgeVisibility()
    }

    private func syncAbLoopBadgeVisibility() {
        let active = !showsClockPlaceholder && seekDetails?.abLoop.active == true
        let mapped = surface?.mapped ?? true
        abLoopBadge.isHidden = !(active && mapped)
        abLoopBadge.alphaValue = (surface?.hitTestable ?? true) ? 1 : 0
        if !abLoopBadge.isHidden {
            positionAbLoopBadge()
        }
    }

    func previewFrameReady(key: String, sourceGeneration: UInt64) {
        guard let image = copyPreviewFrame?(key) else { return }
        seekPreview.applyDecodedFrame(image, key: key, sourceGeneration: sourceGeneration)
        if !seekPreview.isHidden {
            positionSeekPreview()
        }
    }

    func hoverScrubber(atFraction fraction: Double) {
        guard surface?.hitTestable == true, !scrubber.isHidden else {
            hideSeekPreview()
            return
        }
        let clamped = Swift.min(Swift.max(fraction, 0), 1)
        let scrubberInSelf = scrubber.convert(scrubber.bounds, to: self)
        let usable = Swift.max(0, scrubberInSelf.width - 2 * ScrubberView.inset)
        let anchorX = scrubberInSelf.minX + ScrubberView.inset + usable * CGFloat(clamped)
        updateSeekPreview(fraction: clamped, anchorX: anchorX)
    }

    private func updateSeekPreview(fraction: Double, anchorX: CGFloat) {
        guard !showsClockPlaceholder, let preview = querySeekPreview?(fraction), preview.visible else {
            hideSeekPreview()
            return
        }
        let image: NSImage? = if preview.thumbnailReady, let key = preview.thumbnailKey {
            copyPreviewFrame?(key)
        } else {
            nil
        }
        hoverAnchorX = anchorX
        seekPreview.show(preview, image: image)
        positionSeekPreview()
    }

    func hideSeekPreview() {
        let wasShown = !seekPreview.isHidden || hoverAnchorX != nil
        hoverAnchorX = nil
        seekPreview.hide()
        if wasShown {
            dispatch?(.seekDetails(action: .clearPreviewHover))
        }
    }

    func suspend(_ suspend: Bool) {
        suspended = suspend
        subtitleClearance = nil
        isHidden = suspend
        if suspend {
            closeVolume()
            hideSeekPreview()
            endScrub()
            pointerLeft()
            autoHide.update(allowed: false, hideAfter: 0)
        } else {
            noteActivity()
            refresh()
            refreshSeekDetails()
        }
    }

    /// The controls are shown.
    var isRevealed: Bool { autoHide.revealed }

    /// Show the controls as pointer movement would.
    func noteActivity() {
        autoHide.activity()
        showCursor()
    }

    func setPinned(_ pinned: Bool, by owner: Pin) {
        if pinned {
            if pins.insert(owner).inserted { autoHide.pin() }
        } else if pins.remove(owner) != nil {
            autoHide.unpin()
        }
    }

    // Keep both fields blank until a fresh readout arrives, even if the user
    // switches between remaining and total time while a query is unavailable.
    private var showsClockPlaceholder = false

    // The session can present a decoder failure at EOF. Follow the card that
    // the status layer already presented, without inferring failure from time.
    private var failureCardShown: Bool {
        superview?.subviews.contains { ($0 as? StatusOverlay)?.cardPanel.isHidden == false } == true
    }

    private func refresh() {
        let placeholder = snapshot.status == .opening
            || (snapshot.status == .ended && (snapshot.endReason == .error || failureCardShown))
        let takesBack = snapshot.status == .opening && playPauseEnabled?() == true
        playButton.isEnabled = snapshot.source != nil && (!placeholder || takesBack)
        if placeholder {
            showsClockPlaceholder = true
            endScrub()
            hideSeekPreview()
            syncAbLoopBadgeVisibility()
        }
        let at = scrub.dragPosition(duration: snapshot.duration)
        guard var view = query?(at) ?? (placeholder ? transport : nil) else { return }
        showsClockPlaceholder = placeholder
        if !view.seekable && scrub.isDragging {
            // The media stopped being seekable under the drag (the file ended): the
            // drag is over, and the next file shows its own playhead.
            endScrub()
            if at != nil, let current = query?(nil) { view = current }
        }
        let hideChapters = snapshot.chapters.isEmpty && view.chapterTicks.isEmpty && scrubber.bookmarkTicks.isEmpty
        if chaptersButton.isHidden != hideChapters {
            chaptersButton.isHidden = hideChapters
            invalidateSlotLayout()
        }
        let previousSpeaker = transport.map { Self.speakerSymbol($0.volume) }
        transport = view
        elapsedLabel.stringValue = placeholder ? "--:--" : view.elapsed
        updateTrailingTitle(view)
        scrubber.isEnabled = view.seekable && !placeholder
        scrubber.progress = placeholder ? 0 : view.progress
        scrubber.buffered = placeholder ? 0 : view.buffered
        scrubber.ticks = placeholder ? [] : view.chapterTicks
        scrubber.showAccessibilityPosition(placeholder ? nil : view)
        volumeSlider.volume = view.volume
        volumeSlider.toolTip = view.volume.readout
        volumeSlider.setAccessibilityValue(view.volume.readout)
        volumeReadout.update(view.volume)
        let muteLabel = view.volume.muted ? "Unmute" : "Mute"
        let speaker = Self.speakerSymbol(view.volume)
        if speaker != previousSpeaker {
            muteButton.image = Self.symbol(speaker, muteLabel)
            muteButton.setAccessibilityLabel(muteLabel)
        }
        muteButton.setAccessibilityValueDescription(view.volume.readout)
        muteButton.toolTip = Self.muteToolTip(muteLabel)
        let warn = view.volume.muted || view.volume.boosted
        muteButton.contentTintColor = (warn ? PaletteRole.warning : PaletteRole.text).transport
        speedButton.value = view.speed
        let playing = snapshot.status == .playing
        let pauses = playing || takesBack
        Self.setSymbol(playButton, pauses ? "pause.fill" : "play.fill", pauses ? "Pause" : "Play")
        speedButton.isEnabled = playing || snapshot.status == .paused
        updateFullscreenButton()
        autoHide.update(allowed: view.osc.autoHide, hideAfter: view.osc.hideAfter)
        applySurface()
    }

    private func applySurface() {
        guard !suspended, let view = transport else { return }
        let next = view.osc.surface(revealed: autoHide.revealed)
        let previous = surface
        surface = next
        if !next.mapped || !next.hitTestable {
            hideSeekPreview()
        }
        if !next.mapped {
            endScrub()
            closeVolume()
            setPinned(false, by: .pointer)
        }
        if next.hitTestable != previous?.hitTestable || next.mapped != previous?.mapped {
            for view in [scrim, panel] { present(view, visible: next.hitTestable, mapped: next.mapped) }
            syncAbLoopBadgeVisibility()
        }
        updateSubtitleClearance()
        scrubber.allowsFocus = next.focusable
        if !next.focusable || !scrubber.isEnabled { returnFocus(onlyScrubber: next.focusable) }
    }

    private func present(_ view: NSView, visible: Bool, mapped: Bool) {
        let fade = !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        NSAnimationContext.runAnimationGroup { context in
            context.duration = fade ? (visible ? 0.15 : 0.12) : 0
            view.animator().alphaValue = visible ? 1 : 0
        }
        view.isHidden = !mapped
    }

    private func returnFocus(onlyScrubber: Bool = false) {
        guard let window, let focused = window.firstResponder as? NSView else { return }
        let ownsFocus = focused.isDescendant(of: self)
        guard onlyScrubber ? focused === scrubber : ownsFocus else { return }
        _ = window.makeFirstResponder(focusReturn)
    }

    private func revealChanged(_ revealed: Bool) {
        applySurface()
        if revealed { showCursor() } else { hideCursorIfOver() }
        onRevealChange?(revealed)
    }

    private func hideCursorIfOver() {
        guard !cursorHidden, let window, window.isKeyWindow, NSApp.isActive else { return }
        let actualPointer = convert(window.mouseLocationOutsideOfEventStream, from: nil)
        guard pointerInside || bounds.contains(actualPointer) else { return }
        NSCursor.hide()
        cursorHidden = true
    }

    private func showCursor() {
        guard cursorHidden else { return }
        NSCursor.unhide()
        cursorHidden = false
    }

    // MARK: Pointer and scrolling

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard let surface, surface.mapped, !isHiddenOrHasHiddenAncestor else { return nil }
        let hit = surface.hitTestable ? super.hitTest(point) : nil
        // The A–B badge has its own action above the island.
        if let hit, hit !== self, hit !== panel, !hit.isDescendant(of: panel) { return hit }
        let local = panel.convert(point, from: superview)
        guard !panel.isHidden, panel.bounds.contains(local),
              NSBezierPath(roundedRect: panel.bounds, xRadius: Self.panelRadius,
                           yRadius: Self.panelRadius).contains(local) else { return nil }
        // The session withdraws the controls before AppKit finishes fading
        // them out. Keep the painted island inert until the video is exposed.
        guard surface.hitTestable else {
            // An entirely disabled surface is not an auto-hiding panel.
            guard transport?.osc.revealed.hitTestable == true else { return nil }
            let fading = panel.alphaValue > 0 ||
                (window?.isVisible == true && (panel.layer?.presentation()?.opacity ?? 0) > 0)
            return fading ? panel : nil
        }
        return hit === self ? panel : (hit ?? panel)
    }

    override func mouseMoved(with event: NSEvent) {
        pointerMoved(to: event.locationInWindow)
    }

    override func mouseEntered(with event: NSEvent) {
        pointerMoved(to: event.locationInWindow)
    }

    override func mouseExited(with event: NSEvent) {
        pointerLeft()
    }

    private func pointerMoved(to point: NSPoint) {
        let local = convert(point, from: nil)
        guard bounds.contains(local) else { pointerLeft(); return }
        pointerInside = true
        noteActivity()
        guard surface?.hitTestable == true else { return }
        let overPanel = panel.frame.contains(local)
        setPinned(overPanel, by: .pointer)
        volumePointer = overPanel ? point : nil
        updateVolumeReadout()
        let inPanel = panel.convert(local, from: self)
        let overScrubber = overPanel && !scrubber.isHidden && scrubber.frame.contains(inPanel)
        if overScrubber {
            let localInScrubber = scrubber.convert(local, from: self)
            let fraction = TrackGeometry.fraction(
                atX: Double(localInScrubber.x),
                width: Double(scrubber.bounds.width),
                inset: Double(ScrubberView.inset)
            )
            updateSeekPreview(fraction: fraction, anchorX: local.x)
        } else if !scrub.isDragging {
            hideSeekPreview()
        }
    }

    private func pointerLeft() {
        pointerInside = false
        volumePointer = nil
        updateVolumeReadout()
        showCursor()
        hideSeekPreview()
        setPinned(false, by: .pointer)
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        super.viewWillMove(toWindow: newWindow)
        for observer in windowObservers { NotificationCenter.default.removeObserver(observer) }
        windowObservers = []
        consumedPanelPress = false
        scrollSteps = VolumeScrollAccumulator()
        pointerLeft()
        closeVolume()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        guard let window else { return }
        let center = NotificationCenter.default
        windowObservers = [NSWindow.didEnterFullScreenNotification, NSWindow.didExitFullScreenNotification].map { name in
            center.addObserver(forName: name, object: window, queue: .main) { [weak self] _ in self?.updateFullscreenButton() }
        }
        windowObservers.append(center.addObserver(forName: NSWindow.didResignKeyNotification,
                                                  object: window, queue: .main) { [weak self] _ in
            self?.pointerLeft()
            self?.closeVolume()
        })
        // A shell failure shows or clears the card with no session event, so the
        // clocks, Play and seeking follow the card itself (#1155).
        windowObservers.append(center.addObserver(forName: StatusOverlay.cardVisibilityChanged,
                                                  object: nil, queue: nil) { [weak self] note in
            guard let self, !self.suspended,
                  let status = note.object as? StatusOverlay, status.superview === self.superview else { return }
            self.refresh()
        })
    }

    func handleWindowInput(_ event: NSEvent) -> Bool {
        let point: NSPoint
        if let eventWindow = event.window {
            guard eventWindow === window else { return false }
            point = event.locationInWindow
        } else if let window {
            // Windowless CGEvents are positioned in screen coordinates.
            point = window.convertPoint(fromScreen: event.locationInWindow)
        } else {
            return false
        }
        switch event.type {
        case .scrollWheel:
            return scrolled(event, at: point)
        case .mouseMoved:
            pointerMoved(to: point)
        case .leftMouseDragged:
            return consumedPanelPress
        case .leftMouseUp:
            if consumedPanelPress { updateVolumePointer(at: point, hit: windowHit(at: point)) }
            defer { consumedPanelPress = false }
            return consumedPanelPress
        case .leftMouseDown, .rightMouseDown:
            // Decide ownership before activity can reveal the controls. A
            // release must never reach VideoView for a press in a gap, even
            // when the pointer moves or the panel hides in the meantime.
            let hit = windowHit(at: point)
            if event.type == .leftMouseDown {
                // A click can be the first event after the window activates.
                updateVolumePointer(at: point, hit: hit)
                consumedPanelPress = hit === panel || hit === divider || hit === volumeCapsule ||
                    hit === artwork || hit === titleLabel || hit === detailLabel || hit === elapsedLabel
                if event.modifierFlags.contains(.option), resetVolume(at: point) {
                    consumedPanelPress = true
                    return true
                }
            }
            // Starting entry installs a field editor under the pointer. Keep
            // the original press and release together across that change.
            if event.type == .leftMouseDown, hit === volumeReadout || hit === volumeReadout.unit,
               volumeReadout.currentEditor() == nil {
                consumedPanelPress = true
                noteActivity()
                volumeReadout.beginEntry()
                return true
            }
            if takesInput(at: point, hit: hit) {
                if event.type == .leftMouseDown, hit === focusReturn, surface?.hitTestable == false {
                    // Give the press to the uncovered video before revealing
                    // buttons under the same point.
                    DispatchQueue.main.async { [weak self] in self?.noteActivity() }
                } else {
                    noteActivity()
                }
            }
            if event.type == .leftMouseDown && !capsuleRect.contains(convert(point, from: nil)) {
                _ = dismissVolume()
            }
            return event.type == .leftMouseDown && consumedPanelPress
        default:
            break
        }
        return false
    }

    /// A scroll over video or the OSC adjusts the session's gain, even with the OSC hidden.
    private func scrolled(_ event: NSEvent, at point: NSPoint) -> Bool {
        let hit = windowHit(at: point)
        guard surface?.mapped == true, takesInput(at: point, hit: hit) else { return false }
        let input = ScrollInput(event: event)
        if input.deltaY != 0 && !input.momentum {
            updateVolumePointer(at: point, hit: hit)
            noteActivity()
        }
        if acceptsVolumeWheel, let command = VolumeScrollAccumulator.command(steps: scrollSteps.steps(for: input)) {
            if event.modifierFlags.contains(.shift), case .nudgeVolume(let delta) = command {
                dispatch?(.nudgeVolume(delta: delta / 10))
            } else {
                dispatch?(command)
            }
        }
        return true
    }

    private func windowHit(at point: NSPoint) -> NSView? {
        guard let root = window?.contentView else { return nil }
        return root.hitTest(root.superview?.convert(point, from: nil) ?? point)
    }

    private func takesInput(at point: NSPoint, hit: NSView?) -> Bool {
        guard bounds.contains(convert(point, from: nil)) else { return false }
        guard let hit else { return true }
        return hit === focusReturn || hit.isDescendant(of: self)
    }

    /// Register an existing player action before Full Screen, in canonical order.
    func addTrailingControl(_ control: NSButton, id: String,
                            menuItem: (() -> NSMenuItem)? = nil) {
        let slot = Slot(id: id, view: control, minWidth: 32, required: false,
                        menuItem: menuItem ?? { [weak self, weak control] in
            guard let self, let control else { return NSMenuItem() }
            return self.buttonItem(control)
        })
        slots.insert(slot, at: slots.count - 2)
        panel.addSubview(control)
        invalidateSlotLayout()
    }

    /// A media-specific control must leave both the row and the overflow menu.
    func removeTrailingControl(_ control: NSButton) {
        if window?.firstResponder === control { returnFocus() }
        slots.removeAll { $0.view === control }
        collapsed.removeAll { $0.view === control }
        control.removeFromSuperview()
        invalidateSlotLayout()
    }

    // MARK: Controls

    @objc private func togglePause() { dispatch?(.togglePause) }
    @objc private func previousInQueue() { _ = playlist?.step(.previous) }
    @objc private func nextInQueue() { _ = playlist?.step(.next) }
    @objc private func showChapters() { onChapters?() }
    @objc private func showQueue() { onQueue?() }

    func showPanel(_ tab: UpNextPanel.Tab?) {
        for (button, selected) in [(chaptersButton, tab == .chapters), (queueButton, tab == .upNext)] {
            button.state = selected ? .on : .off
            button.contentTintColor = (selected ? PaletteRole.link : PaletteRole.text).transport
            button.setAccessibilityValue(selected)
        }
    }

    private func updateMedia() {
        let source = snapshot.source
        let local = source?.kind == .local
        let fallback = local ? source.map { OpenNotice.displayName(for: $0) } : nil
        let title = mediaTitle?() ?? fallback ?? "OK Player"
        let origin = local ? "On My Mac" : source?.isJellyfinStream == true ? "Jellyfin" : "Stream"
        let detail = snapshot.video.map { "\(origin) · \($0.width) × \($0.height)" } ?? origin
        if titleLabel.stringValue != title {
            titleLabel.stringValue = title
            titleLabel.toolTip = title
        }
        if detailLabel.stringValue != detail { detailLabel.stringValue = detail }
        queuePreviousButton.isHidden = playlist?.canStep(.previous) != true
        queueNextButton.isHidden = playlist?.canStep(.next) != true
    }

    func showArtwork(_ image: CGImage?, for source: MediaSource?) {
        guard source == nil || source == snapshot.source else { return }
        if let image, source != nil {
            artwork.image = NSImage(cgImage: image, size: NSSize(width: image.width, height: image.height))
            artwork.contentTintColor = nil
        } else {
            artwork.image = NSImage(systemSymbolName: "film", accessibilityDescription: nil)
            artwork.contentTintColor = PaletteRole.textMuted.transport
        }
    }

    @objc private func previousItem() { onPrevious?() }
    @objc private func nextItem() { onNext?() }

    private func updateStepButtons() {
        previousButton.isEnabled = onPrevious != nil && chapterSteps.previous
        nextButton.isEnabled = onNext != nil && chapterSteps.next
    }
    /// An Option-click on the speaker or the inline volume control sets audible unity
    /// instead of the control's own click, as Ctrl-click does on Linux (#282). It is
    /// taken before the button or slider sees the press, so the mute toggle and the
    /// slider position do not also apply.
    private func resetVolume(at point: NSPoint) -> Bool {
        guard acceptsUnityReset, surface?.hitTestable == true, transport != nil,
              volumeReadout.currentEditor() == nil else { return false }
        let local = convert(point, from: nil)
        let overSpeaker = !panel.isHidden && !muteButton.isHidden &&
            muteButton.frame.contains(panel.convert(local, from: self))
        let overCapsule = !volumeCapsule.isHidden && capsuleRect.contains(local)
        guard overSpeaker || overCapsule else { return false }
        noteActivity()
        dispatch?(.setVolume(volume: VolumeView.unityLevel))
        return true
    }

    static func muteToolTip(_ label: String) -> String { "\(label) (M) · Option-click: 100%" }

    @objc private func toggleMute() {
        dispatch?(.toggleMute)
    }

    @objc private func toggleFullscreen() { window?.toggleFullScreen(nil) }

    @objc private func toggleTrailing() {
        trailing = trailing.toggled
        if let transport { updateTrailingTitle(transport) }
    }

    private func updateTrailingTitle(_ view: TransportView) {
        trailingLabel.title = showsClockPlaceholder ? "--:--" : trailing.text(in: view)
        trailingLabel.toolTip = trailing.toolTip
        trailingLabel.setAccessibilityLabel(trailing.toolTip)
        trailingLabel.setAccessibilityValue(trailingLabel.title)
    }

    @objc private func showSpeedMenu() {
        popUp(speedMenu(), from: speedButton)
    }

    func speedMenu() -> NSMenu {
        let menu = NSMenu()
        for choice in transport?.speeds ?? [] {
            let item = NSMenuItem(title: choice.label, action: #selector(chooseSpeed(_:)), keyEquivalent: "")
            item.target = self
            item.representedObject = choice.speed
            item.state = choice.selected ? .on : .off
            menu.addItem(item)
        }
        return menu
    }

    private func buttonItem(_ button: NSButton) -> NSMenuItem {
        let item = NSMenuItem(title: button.toolTip ?? button.title, action: button.action, keyEquivalent: "")
        item.target = button.target
        item.isEnabled = button.isEnabled
        return item
    }

    private func popUp(_ menu: NSMenu, from button: NSView) {
        closeVolume()
        menu.delegate = self
        menu.autoenablesItems = false
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: button.bounds.height + 4), in: button)
    }

    @objc private func showMore() {
        popUp(moreMenu(), from: moreButton)
    }

    func moreMenu() -> NSMenu {
        let menu = NSMenu()
        for slot in collapsed {
            guard let item = slot.menuItem?() else { continue }
            item.representedObject = slot.id
            menu.addItem(item)
        }
        if previousButton.isEnabled || nextButton.isEnabled {
            if menu.numberOfItems > 0 { menu.addItem(.separator()) }
            menu.addItem(buttonItem(previousButton))
            menu.addItem(buttonItem(nextButton))
        }
        let actions = moreActions?() ?? []
        if menu.numberOfItems > 0 && !actions.isEmpty { menu.addItem(.separator()) }
        actions.forEach { menu.addItem($0) }
        return menu
    }

    func menuWillOpen(_ menu: NSMenu) {
        openMenus.insert(ObjectIdentifier(menu))
        noteActivity()
        setPinned(true, by: .menu)
        onMenuOpen?(menu)
    }

    func menuDidClose(_ menu: NSMenu) {
        openMenus.remove(ObjectIdentifier(menu))
        setPinned(!openMenus.isEmpty, by: .menu)
        if let window { pointerMoved(to: window.mouseLocationOutsideOfEventStream) }
    }

    @objc private func chooseSpeed(_ item: NSMenuItem) {
        guard let speed = item.representedObject as? Double else { return }
        dispatch?(.setSpeed(speed: speed))
    }

    private func scrubbed(_ phase: ScrubberView.Phase, _ fraction: Double) {
        let duration = scrubber.isEnabled ? snapshot.duration : nil
        let command: Command?
        switch phase {
        case .began:
            command = scrub.begin(at: fraction, duration: duration)
            setPinned(scrub.isDragging, by: .scrub)
            if scrub.isDragging { hoverScrubber(atFraction: fraction) }
        case .moved:
            command = scrub.move(to: fraction, duration: duration)
            if scrub.isDragging { hoverScrubber(atFraction: fraction) }
        case .ended:
            command = scrub.end(at: fraction, duration: duration)
            setPinned(false, by: .scrub)
            hideSeekPreview()
        }
        if let command { dispatch?(command) }
        refresh()
    }

    /// The drag ended without a release.
    private func endScrub() {
        scrub.cancel()
        setPinned(false, by: .scrub)
    }

    private func volumeDragged(to fraction: Double) {
        guard let volume = transport?.volume else { return }
        dispatch?(.setVolume(volume: VolumeTrack.level(atFraction: fraction, maximum: volume.max)))
    }

    private func updateVolumePointer(at point: NSPoint, hit: NSView?) {
        volumePointer = surface?.hitTestable == true && hit?.isDescendant(of: panel) == true ? point : nil
        updateVolumeReadout()
    }

    private func updateVolumeReadout() {
        // A single target covers the speaker, the gap, the slider and the
        // reserved number area. Crossing between them never hides the field.
        let group = muteButton.frame.union(volumeCapsule.frame)
        let hovering = volumePointer.map { group.contains(panel.convert($0, from: nil)) } ?? false
        volumeReadout.showsValue = hovering || pins.contains(.volume)
    }

    private func volumeInteraction(_ active: Bool) {
        setPinned(active || volumeSlider.isPressed, by: .volume)
        updateVolumeReadout()
    }

    private func updateFullscreenButton() {
        let fullscreen = window?.styleMask.contains(.fullScreen) == true
        Self.setSymbol(fullscreenButton,
                       fullscreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                       fullscreen ? "Exit Full Screen" : "Enter Full Screen")
    }

    @discardableResult
    func dismissVolume() -> Bool {
        guard volumeReadout.currentEditor() != nil || volumeSlider.isPressed ||
            window?.firstResponder === volumeSlider else { return false }
        closeVolume()
        return true
    }

    private func closeVolume() {
        if volumeReadout.currentEditor() != nil || window?.firstResponder === volumeSlider
            || window?.firstResponder === muteButton {
            window?.makeFirstResponder(focusReturn)
        }
        volumeSlider.cancelPress()
        volumeInteraction(false)
    }

    // MARK: Layout

    private func buildPanel() {
        for view in [scrim, panel] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        for view in [abLoopBadge, seekPreview] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = true
            addSubview(view)
        }
        abLoopBadge.onClear = { [weak self] in self?.onClearAbLoop?() }
        if !Riviera.enabled { panel.appearance = NSAppearance(named: .darkAqua) }
        panel.installBackdrop(.hudWindow)
        let fill = panel.widthAnchor.constraint(equalTo: widthAnchor, constant: -32)
        fill.priority = NSLayoutConstraint.Priority(NSLayoutConstraint.Priority.windowSizeStayPut.rawValue - 10)
        NSLayoutConstraint.activate([
            scrim.bottomAnchor.constraint(equalTo: bottomAnchor),
            scrim.leadingAnchor.constraint(equalTo: leadingAnchor),
            scrim.trailingAnchor.constraint(equalTo: trailingAnchor),
            scrim.heightAnchor.constraint(equalToConstant: 220),
            panel.centerXAnchor.constraint(equalTo: centerXAnchor),
            panel.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -14),
            panel.widthAnchor.constraint(lessThanOrEqualToConstant: 1280),
            panel.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 8),
            panel.heightAnchor.constraint(equalToConstant: 104),
            fill,
        ])
        elapsedLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        elapsedLabel.textColor = PaletteRole.textMuted.transport
        elapsedLabel.alignment = .right
        trailingLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        trailingLabel.isBordered = false
        trailingLabel.alignment = .left
        trailingLabel.contentTintColor = PaletteRole.textMuted.transport
        trailingLabel.refusesFirstResponder = true
        trailingLabel.toolTip = trailing.toolTip
        titleLabel.font = .systemFont(ofSize: 14, weight: .semibold)
        titleLabel.textColor = PaletteRole.text.transport
        detailLabel.font = .systemFont(ofSize: 12)
        detailLabel.textColor = PaletteRole.textMuted.transport
        for label in [titleLabel, detailLabel] {
            label.lineBreakMode = .byTruncatingTail
            label.maximumNumberOfLines = 1
        }
        artwork.imageScaling = .scaleProportionallyUpOrDown
        artwork.wantsLayer = true
        artwork.layer?.cornerRadius = 5
        artwork.layer?.masksToBounds = true
        artwork.setAccessibilityElement(false)
        for view in [volumeCapsule, artwork, titleLabel, detailLabel, chaptersButton, queueButton, divider] as [NSView] {
            panel.addSubview(view)
        }
        (playButton as? TransportIconButton)?.primary = true
        playButton.contentTintColor = PaletteRole.onAccent.transport
        for (button, action) in [(queuePreviousButton, #selector(previousInQueue)), (queueNextButton, #selector(nextInQueue)),
                                 (chaptersButton, #selector(showChapters)), (queueButton, #selector(showQueue)),
                                 (previousButton, #selector(previousItem)), (playButton, #selector(togglePause)),
                                 (nextButton, #selector(nextItem)), (muteButton, #selector(toggleMute)),
                                 (fullscreenButton, #selector(toggleFullscreen)), (moreButton, #selector(showMore)),
                                 (speedButton, #selector(showSpeedMenu)), (trailingLabel, #selector(toggleTrailing))] {
            button.target = self
            button.action = action
        }
        queuePreviousButton.isHidden = true
        queueNextButton.isHidden = true
        chaptersButton.isHidden = true
        previousButton.isEnabled = false
        nextButton.isEnabled = false
        muteButton.toolTip = Self.muteToolTip("Mute")
        (muteButton as? TransportIconButton)?.onFocusChange = { [weak self] in self?.volumeInteraction($0) }
        scrubber.onScrub = { [weak self] phase, fraction in self?.scrubbed(phase, fraction) }
        scrubber.onAccessibilityStep = { [weak self] command in self?.dispatch?(command) }
        volumeSlider.onFraction = { [weak self] fraction in self?.volumeDragged(to: fraction) }
        volumeSlider.onFocusChange = { [weak self] focused in self?.volumeInteraction(focused) }
        volumeSlider.onPress = { [weak self] in self?.volumeInteraction(true) }
        volumeSlider.onRelease = { [weak self] event in
            guard let self else { return }
            pointerMoved(to: event.locationInWindow)
            // A mouse drag borrows keyboard focus only until release.
            if window?.firstResponder === volumeSlider { window?.makeFirstResponder(focusReturn) }
            volumeInteraction(false)
        }
        volumeReadout.onEditing = { [weak self] editing in self?.volumeInteraction(editing) }
        volumeSlider.onNudge = { [weak self] delta in self?.dispatch?(.nudgeVolume(delta: delta)) }
        volumeReadout.onCommit = { [weak self] value in self?.dispatch?(.setVolume(volume: value)) }
        volumeReadout.onFinish = { [weak self] in
            guard let self else { return }
            self.window?.makeFirstResponder(self.focusReturn)
            if let window = self.window { self.pointerMoved(to: window.mouseLocationOutsideOfEventStream) }
        }
        volumeCapsule.addSubview(volumeSlider)
        volumeCapsule.addSubview(volumeReadout)
        volumeCapsule.addSubview(volumeReadout.unit)

        func slot(_ id: String, _ view: NSView, width: Int = 32, required: Bool = false,
                  menuItem: (() -> NSMenuItem)? = nil) -> Slot {
            Slot(id: id, view: view, minWidth: width, required: required, menuItem: menuItem)
        }
        slots = [
            slot("play", playButton, width: 44), slot("previous", queuePreviousButton), slot("next", queueNextButton),
            slot("elapsed", elapsedLabel, width: 68, required: true),
            slot("timeline", scrubber, width: 56),
            slot("duration", trailingLabel, width: 68, required: true),
            slot("volume", muteButton),
            slot("speed", speedButton, width: 60) { [unowned self] in
                let item = NSMenuItem(title: "Playback Speed  " + speedButton.value, action: nil, keyEquivalent: "")
                item.submenu = speedMenu()
                item.isEnabled = speedButton.isEnabled
                return item
            },
            slot("fullscreen", fullscreenButton) { [unowned self] in buttonItem(fullscreenButton) },
            slot("overflow", moreButton),
        ]
        for slot in slots { panel.addSubview(slot.view) }
    }

    private func invalidateSlotLayout() {
        layoutWidth = nil
        needsLayout = true
    }

    private func layoutSlots() {
        let width = Int(panel.bounds.width.rounded(.down))
        if width > 0 && width != layoutWidth {
            layoutWidth = width
            layoutTransport()
        }
        if !abLoopBadge.isHidden { positionAbLoopBadge() }
        if !seekPreview.isHidden { positionSeekPreview() }
    }

    /// The session decides which secondary actions fit in each free band.
    /// Neither artwork nor a delayed title is ever used to place Play/Pause.
    private func placeActions(_ actions: [Slot], from start: CGFloat, to end: CGFloat, y: CGFloat) -> CGFloat {
        guard !actions.isEmpty else { return end }
        let measures = actions.map { OscSlotMeasure(id: $0.id, minWidth: $0.minWidth, required: $0.required) }
        let width = collapsesSlots ? max(0, Int(end - start)) : 1280
        let plan = queryLayout?(width, measures)
        let placements = plan?.placements ?? []
        var x = end - CGFloat(plan?.padEnd ?? 10)
        for slot in actions.reversed() {
            let placement = placements.first { $0.id == slot.id }
            let visible = placement?.visible ?? (slot.id == "overflow")
            if !visible && window?.firstResponder === slot.view { returnFocus() }
            slot.view.isHidden = !visible
            if visible {
                let width = CGFloat(placement?.width ?? slot.minWidth)
                x -= width
                slot.view.frame = NSRect(x: x, y: y - 17, width: width, height: 34)
                x -= CGFloat(plan?.spacing ?? 6)
            }
        }
        return x
    }

    private func layoutTransport() {
        let width = panel.bounds.width
        let mid = panel.bounds.midX
        let compact = width < 800
        let y: CGFloat = compact ? 24 : 39
        let size: CGFloat = compact ? 38 : 44
        let skipDistance: CGFloat = compact ? 45 : 52
        playButton.frame = NSRect(x: mid - size / 2, y: y - size / 2, width: size, height: size)
        queuePreviousButton.frame = NSRect(x: mid - skipDistance - 17, y: y - 17, width: 34, height: 34)
        queueNextButton.frame = queuePreviousButton.frame.offsetBy(dx: 2 * skipDistance, dy: 0)

        // Keep the scrub scale stable across a boundary like 59:59 → 1:00:00.
        let timeY: CGFloat = compact ? 57 : 84
        elapsedLabel.frame = NSRect(x: 12, y: timeY - 8, width: 70, height: 16)
        trailingLabel.frame = NSRect(x: width - 82, y: timeY - 12, width: 70, height: 24)
        let start = elapsedLabel.frame.maxX + 2
        scrubber.frame = NSRect(x: start, y: timeY - 12, width: max(0, width - 2 * start), height: 24)

        let actions = slots.filter { $0.menuItem != nil || $0.id == "overflow" }
        let leading: Set<String> = ["speed", "audio", "subtitles", "in_focus"]
        let left = compact ? actions.filter { leading.contains($0.id) } : actions
        let right = compact ? actions.filter { !leading.contains($0.id) } : []
        // At the window floor, leave a distinct gap around each panel
        // button so a row of plain icons does not read as a single group.
        let panelInset: CGFloat = width < 576 ? 60 : 42
        let titleEnd = placeActions(left, from: compact ? panelInset : 94, to: mid - 66, y: y)
        _ = placeActions(right, from: mid + 66, to: width - panelInset, y: y)
        collapsed = actions.filter { $0.view.isHidden }

        let labeled = width >= 1060
        let panelWidth: CGFloat = labeled ? 100 : 34
        for button in [chaptersButton, queueButton] {
            button.font = .systemFont(ofSize: 13, weight: .medium)
            button.title = labeled ? (button === chaptersButton ? "Chapters" : "Up Next") : ""
            button.imagePosition = labeled ? .imageLeading : .imageOnly
        }
        queueButton.frame = NSRect(x: width - panelWidth - (compact ? 8 : 16), y: y - 17,
                                   width: panelWidth, height: 34)
        chaptersButton.frame = NSRect(x: compact ? 8 : queueButton.frame.minX - panelWidth - 4,
                                      y: y - 17, width: panelWidth, height: 34)
        let panelsStart = chaptersButton.isHidden ? queueButton.frame.minX : chaptersButton.frame.minX
        divider.isHidden = compact
        divider.frame = NSRect(x: panelsStart - 10, y: y - 13, width: 1, height: 26)

        let soundY: CGFloat = compact ? 86 : y
        let soundEnd = compact ? width - 14 : divider.frame.minX - 12
        let soundStart = compact ? max(130, width * 0.48) : mid + 80
        let slider = max(65, min(178, soundEnd - soundStart - 92))
        let soundX = soundEnd - slider - 58
        muteButton.frame = NSRect(x: soundX - 34, y: soundY - 16, width: 32, height: 32)
        volumeCapsule.frame = NSRect(x: soundX, y: soundY - 16, width: slider + 58, height: 32)
        volumeSlider.frame = NSRect(x: 0, y: 1, width: slider, height: 30)
        // A borderless NSTextField draws at its top edge. Center the natural
        // line height on the knob rather than centering a taller box.
        let line = ceil(volumeReadout.intrinsicContentSize.height)
        let textY = volumeCapsule.bounds.midY - line / 2
        volumeReadout.frame = NSRect(x: slider, y: textY, width: 42, height: line)
        volumeReadout.unit.frame = NSRect(x: slider + 42, y: textY, width: 16, height: line)
        updateVolumeReadout()

        let textEnd = compact ? muteButton.frame.minX - 6 : titleEnd
        artwork.isHidden = textEnd < 210
        let leftInset: CGFloat = compact ? 14 : 22
        let artHeight: CGFloat = compact ? 30 : 41
        artwork.frame = NSRect(x: leftInset, y: soundY - artHeight / 2, width: artHeight * 16 / 9, height: artHeight)
        let x = artwork.isHidden ? leftInset : artwork.frame.maxX + 10
        let textWidth = max(0, textEnd - x)
        titleLabel.frame = NSRect(x: x + verificationTitleOffset, y: soundY, width: textWidth, height: 17)
        detailLabel.frame = NSRect(x: x, y: soundY - (compact ? 16 : 19), width: textWidth, height: 15)
    }

    private func positionSeekPreview() {
        guard let anchorX = hoverAnchorX else { return }
        let size = seekPreview.preferredSize()
        let width = Swift.max(size.width, 48)
        let height = Swift.max(size.height, 28)
        let maxX = Swift.max(8, bounds.width - width - 8)
        let left = Swift.min(Swift.max(8, anchorX - width / 2), maxX)
        let top = panel.frame.maxY + 10
        seekPreview.frame = NSRect(x: left.rounded(), y: top.rounded(), width: width.rounded(), height: height.rounded())
    }

    private func positionAbLoopBadge() {
        let size = abLoopBadge.preferredSize()
        let width = Swift.max(size.width, 64)
        let height = Swift.max(size.height, 24)
        let left = Swift.min(Swift.max(8, panel.frame.minX + 10), Swift.max(8, bounds.width - width - 8))
        let top = panel.frame.maxY + 10
        abLoopBadge.frame = NSRect(x: left.rounded(), y: top.rounded(), width: width.rounded(), height: height.rounded())
        abLoopBadge.layoutSubtreeIfNeeded()
    }

    private var capsuleRect: NSRect { volumeCapsule.convert(volumeCapsule.bounds, to: self) }

    private static func speakerSymbol(_ volume: VolumeView) -> String {
        if volume.muted { return "speaker.slash.fill" }
        if volume.level <= 0 { return "speaker.fill" }
        if volume.level < VolumeView.unityLevel / 3 { return "speaker.wave.1.fill" }
        if volume.level < VolumeView.unityLevel * 2 / 3 { return "speaker.wave.2.fill" }
        return "speaker.wave.3.fill"
    }

    private static func symbol(_ name: String, _ label: String) -> NSImage? {
        NSImage(systemSymbolName: name, accessibilityDescription: label)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(
                pointSize: name == "play.fill" || name == "pause.fill" ? 17 : 15, weight: .medium
            ))
    }

    /// A borderless button showing the SF Symbol `name` in the text colour.
    static func iconButton(_ name: String, _ label: String) -> NSButton {
        let button = TransportIconButton()
        button.title = ""
        button.isBordered = false
        button.refusesFirstResponder = true
        button.imagePosition = .imageOnly
        button.contentTintColor = PaletteRole.text.transport
        setSymbol(button, name, label)
        button.frame.size = NSSize(width: 34, height: 34)
        return button
    }

    private static func setSymbol(_ button: NSButton, _ name: String, _ label: String) {
        guard button.accessibilityLabel() != label else { return }
        button.image = symbol(name, label)
        if button.image == nil { button.title = label }
        button.toolTip = label
        button.setAccessibilityLabel(label)
    }
}

/// Draws the transport button's highlighted state and keyboard focus.
private final class TransportIconButton: NSButton {
    var primary = false
    var onFocusChange: ((Bool) -> Void)?

    init() {
        super.init(frame: .zero)
        focusRingType = .none
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override var intrinsicContentSize: NSSize { NSSize(width: 26, height: 26) }

    private var hoverArea: NSTrackingArea?
    private var hovered = false { didSet { needsDisplay = true } }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let hoverArea { removeTrackingArea(hoverArea) }
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        hoverArea = area
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        hovered = false
    }

    override func draw(_ dirtyRect: NSRect) {
        let radius = min(bounds.width, bounds.height) / 2
        let shape = NSBezierPath(roundedRect: bounds.insetBy(dx: 1, dy: 1), xRadius: radius, yRadius: radius)
        if primary {
            PaletteRole.accent.transport.withAlphaComponent(isEnabled ? 1 : 0.5).setFill()
            shape.fill()
        } else if state == .on {
            PaletteRole.selected.transport.setFill()
            shape.fill()
        }
        if isEnabled && (isHighlighted || hovered) {
            NSColor.labelColor.withAlphaComponent(isHighlighted ? 0.23 : 0.13).setFill()
            shape.fill()
        }
        super.draw(dirtyRect)
        if window?.isKeyWindow == true, window?.firstResponder === self {
            PaletteRole.focus.color.setStroke()
            shape.lineWidth = 2
            shape.stroke()
        }
    }

    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted { onFocusChange?(true) }
        needsDisplay = true
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned { onFocusChange?(false) }
        needsDisplay = true
        return resigned
    }
}
