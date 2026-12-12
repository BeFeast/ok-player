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
    var querySeekDetails: (() -> SeekDetailsView?)?
    var querySeekPreview: ((Double) -> SeekPreviewView?)?
    var copyPreviewFrame: ((String) -> NSImage?)?
    var onClearAbLoop: (() -> Void)?
    var queryLayout: ((Int, [OscSlotMeasure]) -> OscBarLayout?)? {
        didSet { invalidateSlotLayout() }
    }
    /// Previous and next chapter. A button is enabled while its action is set and the
    /// active media has a chapter to step to (`chapterSteps`).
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
    let panel = PalettePanel(fill: NSColor.fromSRGB(0x101116).withAlphaComponent(0.58),
                             border: NSColor.white.withAlphaComponent(0.21), radius: 22)
    let scrubber = ScrubberView()
    let elapsedLabel = NSTextField(labelWithString: "--:--")
    let trailingLabel = NSButton(title: "--:--", target: nil, action: nil)
    let previousButton = TransportOverlay.iconButton("backward.end.fill", "Previous chapter")
    let playButton = TransportOverlay.iconButton("play.circle.fill", "Play")
    let nextButton = TransportOverlay.iconButton("forward.end.fill", "Next chapter")
    let speedButton = TransportTextButton(title: "1.00×", label: "Playback speed")
    let muteButton = TransportOverlay.iconButton("speaker.wave.2.fill", "Mute")
    let volumeSlider = VolumeSliderView()
    let volumeReadout = VolumeReadoutField()
    let volumeCapsule = PalettePanel(fill: NSColor.black.withAlphaComponent(0.46),
                                     border: NSColor.white.withAlphaComponent(0.20), radius: 20)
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
    private let volumeClose = MainQueueHideTimer()
    private var volumeSuppressed = false
    private var pointerInside = false
    private(set) var cursorHidden = false
    var onMenuOpen: ((NSMenu) -> Void)?
    var moreActions: (() -> [NSMenuItem])?
    var acceptsVolumeWheel = true
    /// Option-click on the speaker or the open volume capsule sets exactly 100 %
    /// (Linux Ctrl-click, #282); off only for the hosted negative control.
    var acceptsUnityReset = true
    var collapsesSlots = true

    /// The last transport view the session gave.
    private(set) var transport: TransportView?
    private var snapshot = SessionSnapshot()
    private var scrub = ScrubState()
    private var trailing = TrailingTime.remaining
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
        for view in [scrim, panel, volumeCapsule, abLoopBadge, seekPreview] { view.isHidden = true }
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
        let top = volumeCapsule.isHidden ? panel.frame.maxY : capsuleRect.maxY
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
            closeVolume()
            hideSeekPreview()
            volumeSuppressed = false
        }
        self.snapshot = snapshot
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
        playButton.isEnabled = snapshot.source != nil && !placeholder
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
        let previousSpeaker = transport.map { Self.speakerSymbol($0.volume) }
        transport = view
        elapsedLabel.stringValue = placeholder ? "--:--" : view.elapsed
        updateTrailingTitle(view)
        scrubber.isEnabled = view.seekable && !placeholder
        scrubber.progress = placeholder ? 0 : view.progress
        scrubber.buffered = placeholder ? 0 : view.buffered
        scrubber.ticks = placeholder ? [] : view.chapterTicks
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
        muteButton.contentTintColor = (warn ? PaletteRole.warning : PaletteRole.text).overVideo
        speedButton.value = view.speed
        let playing = snapshot.status == .playing
        Self.setSymbol(playButton, playing ? "pause.circle.fill" : "play.circle.fill", playing ? "Pause" : "Play")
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
        let ownsFocus = focused.isDescendant(of: self) || focused.isDescendant(of: volumeCapsule)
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
        guard surface?.hitTestable == true else { return nil }
        let hit = super.hitTest(point)
        return hit === self ? nil : hit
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
        let overSpeaker = overPanel && muteButton.frame.contains(inPanel)
        if !overSpeaker { volumeSuppressed = false }
        if overSpeaker && !volumeSuppressed {
            openVolume()
        } else if !volumeCapsule.isHidden {
            // The speaker sits below the clocks. Cross the clock on the way
            // to its popover without arming the dismissal timer.
            let speaker = muteButton.convert(muteButton.bounds, to: self)
            let onBridge = (speaker.minX...speaker.maxX).contains(local.x)
                && local.y >= speaker.midY && local.y <= capsuleRect.minY
            if onBridge || capsuleRect.insetBy(dx: 0, dy: -10).contains(local) {
                volumeClose.cancel()
            } else if !volumeSlider.isPressed && volumeReadout.currentEditor() == nil {
                scheduleVolumeClose()
            }
        }
    }

    private func pointerLeft() {
        pointerInside = false
        volumeSuppressed = false
        showCursor()
        hideSeekPreview()
        setPinned(false, by: .pointer)
        if !volumeSlider.isPressed && volumeReadout.currentEditor() == nil { scheduleVolumeClose() }
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        super.viewWillMove(toWindow: newWindow)
        for observer in windowObservers { NotificationCenter.default.removeObserver(observer) }
        windowObservers = []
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
        case .leftMouseDown, .rightMouseDown:
            if event.type == .leftMouseDown, event.modifierFlags.contains(.option), resetVolume(at: point) {
                return true
            }
            if takesScroll(at: point) { noteActivity() }
            if !volumeCapsule.isHidden {
                let local = convert(point, from: nil)
                if !capsuleRect.contains(local) &&
                    !muteButton.frame.contains(panel.convert(local, from: self)) {
                    closeVolume()
                }
            }
        default:
            break
        }
        return false
    }

    /// A scroll over video or the OSC adjusts the session's gain, even with the OSC hidden.
    private func scrolled(_ event: NSEvent, at point: NSPoint) -> Bool {
        guard surface?.mapped == true, takesScroll(at: point) else { return false }
        let input = ScrollInput(event: event)
        if input.deltaY != 0 && !input.momentum { noteActivity() }
        if acceptsVolumeWheel, let command = VolumeScrollAccumulator.command(steps: scrollSteps.steps(for: input)) {
            if event.modifierFlags.contains(.shift), case .nudgeVolume(let delta) = command {
                dispatch?(.nudgeVolume(delta: delta / 10))
            } else {
                dispatch?(command)
            }
        }
        return true
    }

    /// Whether a scroll at `point` (window coordinates) changes the volume: over the
    /// video or these controls, but not over a view laid over them, such as the Up
    /// Next panel, which scrolls its own list.
    func takesScroll(at point: NSPoint) -> Bool {
        guard bounds.contains(convert(point, from: nil)) else { return false }
        guard let root = window?.contentView else { return true }
        guard let hit = root.hitTest(root.superview?.convert(point, from: nil) ?? point) else { return true }
        return hit === focusReturn || hit.isDescendant(of: self) || hit.isDescendant(of: volumeCapsule)
    }

    /// Register an existing player action before Full Screen, in canonical order.
    func addTrailingControl(_ control: NSButton, id: String,
                            menuItem: (() -> NSMenuItem)? = nil) {
        let slot = Slot(id: id, view: control, minWidth: 36, required: false,
                        menuItem: menuItem ?? { [weak self, weak control] in
            guard let self, let control else { return NSMenuItem() }
            return self.buttonItem(control)
        })
        slots.insert(slot, at: slots.count - 2)
        panel.addSubview(control)
        invalidateSlotLayout()
    }

    // MARK: Controls

    @objc private func togglePause() { dispatch?(.togglePause) }
    @objc private func previousItem() { onPrevious?() }
    @objc private func nextItem() { onNext?() }

    private func updateStepButtons() {
        previousButton.isEnabled = onPrevious != nil && chapterSteps.previous
        nextButton.isEnabled = onNext != nil && chapterSteps.next
    }
    /// An Option-click on the speaker or the open volume capsule sets audible unity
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
        openVolume()
        return true
    }

    static func muteToolTip(_ label: String) -> String { "\(label) (M) · Option-click: 100%" }

    @objc private func toggleMute() {
        dispatch?(.toggleMute)
        if surface?.hitTestable == true { openVolume() }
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

    private func updateFullscreenButton() {
        let fullscreen = window?.styleMask.contains(.fullScreen) == true
        Self.setSymbol(fullscreenButton,
                       fullscreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                       fullscreen ? "Exit Full Screen" : "Enter Full Screen")
    }

    func openVolume() {
        guard surface?.hitTestable == true else { return }
        volumeClose.cancel()
        guard volumeCapsule.isHidden else { return }
        volumeCapsule.isHidden = false
        positionVolume()
        setPinned(true, by: .volume)
        updateSubtitleClearance()
    }

    private func scheduleVolumeClose() {
        guard !volumeCapsule.isHidden else { return }
        volumeClose.schedule(after: 0.22) { [weak self] in self?.closeVolume() }
    }

    @discardableResult
    func dismissVolume() -> Bool {
        guard !volumeCapsule.isHidden else { return false }
        volumeSuppressed = true
        closeVolume()
        return true
    }

    private func closeVolume() {
        volumeClose.cancel()
        if volumeReadout.currentEditor() != nil {
            window?.makeFirstResponder(focusReturn)
        } else if let focused = window?.firstResponder as? NSView, focused.isDescendant(of: volumeCapsule) {
            returnFocus()
        }
        volumeCapsule.isHidden = true
        volumeSlider.cancelPress()
        setPinned(false, by: .volume)
        updateSubtitleClearance()
    }

    // MARK: Layout

    private func buildPanel() {
        for view in [scrim, panel] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
        }
        // The capsule is positioned in its host by positionVolume(). A material
        // subview can trigger an Auto Layout pass before the next mouse event.
        for view in [volumeCapsule, abLoopBadge, seekPreview] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = true
            addSubview(view)
        }
        abLoopBadge.onClear = { [weak self] in self?.onClearAbLoop?() }
        for view in [panel, volumeCapsule] {
            view.appearance = NSAppearance(named: .darkAqua)
            view.installBackdrop(.hudWindow)
        }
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
            panel.heightAnchor.constraint(equalToConstant: 76),
            fill,
        ])
        elapsedLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        elapsedLabel.textColor = PaletteRole.text.overVideo
        elapsedLabel.alignment = .right
        trailingLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        trailingLabel.isBordered = false
        trailingLabel.alignment = .left
        trailingLabel.contentTintColor = .white.withAlphaComponent(0.82)
        trailingLabel.refusesFirstResponder = true
        trailingLabel.toolTip = trailing.toolTip
        for (button, action) in [(previousButton, #selector(previousItem)), (playButton, #selector(togglePause)),
                                 (nextButton, #selector(nextItem)), (muteButton, #selector(toggleMute)),
                                 (fullscreenButton, #selector(toggleFullscreen)), (moreButton, #selector(showMore)),
                                 (speedButton, #selector(showSpeedMenu)), (trailingLabel, #selector(toggleTrailing))] {
            button.target = self
            button.action = action
        }
        previousButton.isEnabled = false
        nextButton.isEnabled = false
        muteButton.toolTip = Self.muteToolTip("Mute")
        scrubber.onScrub = { [weak self] phase, fraction in self?.scrubbed(phase, fraction) }
        scrubber.onAccessibilityStep = { [weak self] command in self?.dispatch?(command) }
        volumeSlider.onFraction = { [weak self] fraction in self?.volumeDragged(to: fraction) }
        volumeSlider.onRelease = { [weak self] event in self?.pointerMoved(to: event.locationInWindow) }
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

        func slot(_ id: String, _ view: NSView, width: Int = 36, required: Bool = false,
                  menuItem: (() -> NSMenuItem)? = nil) -> Slot {
            Slot(id: id, view: view, minWidth: width, required: required, menuItem: menuItem)
        }
        slots = [
            slot("play", playButton, width: 42), slot("previous", previousButton), slot("next", nextButton),
            slot("elapsed", elapsedLabel, width: 68, required: true),
            slot("timeline", scrubber, width: 56),
            slot("duration", trailingLabel, width: 68, required: true),
            slot("volume", muteButton),
            slot("speed", speedButton, width: 68) { [unowned self] in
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
            // The timeline always owns the entire first row. Only the controls
            // below it compete for space in the session's overflow planner.
            let actions = slots.filter { $0.view !== elapsedLabel && $0.view !== scrubber && $0.view !== trailingLabel }
            let measures = actions.map { OscSlotMeasure(id: $0.id, minWidth: $0.minWidth, required: $0.required) }
            // Leave room either side of the central transport for the different
            // widths of the sound and display groups and their separation.
            let plannedWidth = collapsesSlots ? max(0, width - 88) : max(width, 1280)
            guard let plan = queryLayout?(plannedWidth, measures),
                  plan.placements.map(\.id) == actions.map(\.id) else { return }
            layoutWidth = width
            collapsed = []
            for (slot, placement) in zip(actions, plan.placements) {
                if !placement.visible && window?.firstResponder === slot.view { returnFocus() }
                slot.view.isHidden = !placement.visible
                if !placement.visible { collapsed.append(slot) }
            }
            layoutTimeRow()
            layoutActions(actions, plan: plan)
        }
        if !volumeCapsule.isHidden { positionVolume() }
        if !abLoopBadge.isHidden { positionAbLoopBadge() }
        if !seekPreview.isHidden { positionSeekPreview() }
    }

    private func layoutTimeRow() {
        let width = panel.bounds.width
        let y = panel.bounds.height - 16
        // Leave the same space for both clocks through e.g. 59:59 → 1:00:00.
        // A seek gesture must not change scale while its readout changes.
        let clock: CGFloat = 70
        elapsedLabel.frame = NSRect(x: 12, y: y - 8, width: clock, height: 16)
        trailingLabel.frame = NSRect(x: width - 12 - clock, y: y - 12, width: clock, height: 24)
        let start = elapsedLabel.frame.maxX + 2
        scrubber.frame = NSRect(x: start, y: y - 12, width: max(0, width - 2 * start), height: 24)
    }

    private func layoutActions(_ actions: [Slot], plan: OscBarLayout) {
        let mid = panel.bounds.midX
        let y: CGFloat = 26
        let skipDistance: CGFloat = panel.bounds.width < 540 ? 45 : 51
        playButton.frame = NSRect(x: mid - 21, y: y - 21, width: 42, height: 42)
        previousButton.frame = NSRect(x: mid - skipDistance - 18, y: y - 18, width: 36, height: 36)
        nextButton.frame = previousButton.frame.offsetBy(dx: 2 * skipDistance, dy: 0)

        let spacing = CGFloat(plan.spacing)
        var leading = CGFloat(plan.padStart) + 4
        var trailing = panel.bounds.width - CGFloat(plan.padEnd) - 4
        let visible = zip(actions, plan.placements).filter { $0.1.visible }
        let sound: Set<String> = ["volume", "speed", "audio"]
        let transport: Set<String> = ["previous", "play", "next"]
        // Sound and speed live at the leading edge. Keep subtitles, queue,
        // screenshot, full screen and the fixed overflow target at the other.
        for (slot, placement) in visible where sound.contains(slot.id) {
            let w = CGFloat(placement.width)
            slot.view.frame = NSRect(x: leading, y: y - 18, width: w, height: 36)
            leading += w + spacing
        }
        for (slot, placement) in visible.reversed()
            where !sound.contains(slot.id) && !transport.contains(slot.id) {
            let w = CGFloat(placement.width)
            trailing -= w
            slot.view.frame = NSRect(x: trailing, y: y - 18, width: w, height: 36)
            trailing -= spacing
        }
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

    /// The floating capsule may cover part of Up Next at the window floor.
    func installVolume(in root: NSView, above panel: NSView) {
        volumeCapsule.removeFromSuperview()
        root.addSubview(volumeCapsule, positioned: .above, relativeTo: panel)
    }

    private func positionVolume() {
        let width: CGFloat = 206
        let speaker = muteButton.convert(muteButton.bounds, to: self)
        let x = Swift.min(Swift.max(8, speaker.midX - width / 2), bounds.width - width - 8)
        let frame = NSRect(x: x, y: panel.frame.maxY + 10, width: width, height: 36)
        volumeCapsule.frame = convert(frame, to: volumeCapsule.superview)
        volumeSlider.frame = NSRect(x: 8, y: 3, width: 136, height: 30)
        // The number ends where the `%` starts, so the unit sits right beside it;
        // the two cells' text insets keep the gap. 42 points still fit `130.0`.
        volumeReadout.frame = NSRect(x: 144, y: 8, width: 42, height: 20)
        volumeReadout.unit.frame = NSRect(x: 186, y: 8, width: 16, height: 20)
    }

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
                pointSize: name == "play.circle.fill" || name == "pause.circle.fill" ? 33 : 15, weight: .medium
            ))
    }

    /// A borderless button showing the SF Symbol `name` in the text colour.
    static func iconButton(_ name: String, _ label: String) -> NSButton {
        let button = TransportIconButton()
        button.title = ""
        button.isBordered = false
        button.refusesFirstResponder = true
        button.imagePosition = .imageOnly
        button.contentTintColor = PaletteRole.text.overVideo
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
        needsDisplay = true
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        needsDisplay = true
        return resigned
    }
}
