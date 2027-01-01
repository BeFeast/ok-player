import AppKit

/// The player window: the content view runs under a transparent title bar, and
/// the window handles F, Escape and Control-Command-F itself. Create it with
/// `PlayerWindowController`, which applies what the keys ask for.
class PlayerWindow: NSWindow {
    static let style: NSWindow.StyleMask = [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView]

    // The opening path may set the native title before a snapshot reaches the
    // controller. Keep a source address out of the Window menu during that gap.
    override var title: String {
        get { super.title }
        set {
            let suffix = " — OK Player"
            let name = newValue.hasSuffix(suffix) ? String(newValue.dropLast(suffix.count)) : newValue
            super.title = Self.isSourceAddress(name) ? "OK Player" : newValue
        }
    }

    fileprivate static func isSourceAddress(_ name: String) -> Bool {
        guard let separator = name.range(of: "://"), !name.contains(where: { $0.isWhitespace }) else { return false }
        let scheme = name[..<separator.lowerBound]
        return scheme.first?.isLetter == true && scheme.allSatisfy { $0.isLetter || $0.isNumber || "+-.".contains($0) }
    }

    /// Carries out a command from a key; returns whether it did anything.
    var onCommand: ((WindowCommand) -> Bool)?

    /// Called for every key press the window receives, before anything handles it:
    /// the transport controls count it as activity.
    var onKeyDown: (() -> Void)?
    /// A key that «Skip intro» waits for. It is reported only if something else takes it.
    var isQuietKey: ((NSEvent) -> Bool)?
    var onPlayerInput: ((NSEvent) -> Bool)?
    var onBackgroundInput: ((NSEvent) -> Bool)?
    var onPasteURL: (() -> Void)?
    /// Whether a drag on a picture or the video may move the window now.
    var canDragByContent: () -> Bool = { false }
    var inputRouter: PlayerInputRouter?
    private var dispatchingWindowEvent: NSEvent?

    /// The single-key shortcuts (`PlayerCommands.handle`), offered every key press
    /// no view took; returns whether it ran a command.
    var shortcutKeys: ((NSEvent) -> Bool)?

    /// The window is in native fullscreen. (Tests stand in a flagged window.)
    var isInFullscreen: Bool { styleMask.contains(.fullScreen) }
    var isMiniPlayer = false
    var isCompactMusic = false
    fileprivate(set) var isBrowsingLibrary = false
    var onFind: (() -> Void)?
    /// Command-K opens the search over everything from any page or mode.
    var onSearch: (() -> Void)?
    var onBrowserEscape: (() -> Void)?

    override var canBecomeKey: Bool { isMiniPlayer || super.canBecomeKey }
    override var canBecomeMain: Bool { isMiniPlayer || super.canBecomeMain }

    override func toggleFullScreen(_ sender: Any?) {
        if isMiniPlayer || isCompactMusic {
            _ = onCommand?(.toggleFullscreen)
            return
        }
        super.toggleFullScreen(sender)
    }

    override func sendEvent(_ event: NSEvent) {
        if event.type == .keyDown, attachedSheet == nil {
            if handleFind(event) { return }
            if isBrowsingLibrary && event.keyCode == 53 && !PlayerInputRouter.isTextInput(firstResponder),
               let onBrowserEscape { onBrowserEscape(); return }
        }
        // The library owns clicks, scrolling and typing, including single keys
        // which would otherwise reach the player before the field editor.
        if !isBrowsingLibrary {
            let quiet = event.type == .keyDown && isQuietKey?(event) == true
            if event.type == .keyDown {
                if !quiet { onKeyDown?() }
                if inputRouter?.handleKey(event, in: self) == true {
                    if quiet { onKeyDown?() } // the viewer's own shortcut
                    return
                }
                if inputRouter != nil, handleFullscreenEquivalent(event) { return }
            }
            if inputRouter?.handlePointer(event, in: self) == true || onPlayerInput?(event) == true { return }
            if quiet { onKeyDown?() }
        }
        if onBackgroundInput?(event) == true { return }
        let previous = dispatchingWindowEvent
        dispatchingWindowEvent = event
        defer { dispatchingWindowEvent = previous }
        super.sendEvent(event)
    }

    override func keyDown(with event: NSEvent) {
        guard !isBrowsingLibrary else { return super.keyDown(with: event) }
        if let inputRouter {
            // A key forwarded from a native transient (such as the track
            // popover) may enter the responder chain without sendEvent.
            if dispatchingWindowEvent !== event, inputRouter.handleKey(event, in: self) { return }
            super.keyDown(with: event)
            return
        }
        if shortcutKeys?(event) == true { return }
        if let command = WindowKeys.command(forKey: event.charactersIgnoringModifiers, keyCode: event.keyCode,
                                            modifiers: event.modifierFlags, isRepeat: event.isARepeat,
                                            isFullscreen: isInFullscreen),
           onCommand?(command) == true {
            return
        }
        super.keyDown(with: event)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        // AppKit offers Command-F to the focused editor before sendEvent.
        // Both delivery paths must ask the active page first.
        if handleFind(event) { return true }
        guard !isBrowsingLibrary else { return super.performKeyEquivalent(with: event) }
        if event.modifierFlags.contains(.command), inputRouter?.handleKey(event, in: self) == true { return true }
        if handleFullscreenEquivalent(event) { return true }
        return super.performKeyEquivalent(with: event)
    }

    private func handleFind(_ event: NSEvent) -> Bool {
        guard event.type == .keyDown, attachedSheet == nil,
              event.modifierFlags.intersection([.command, .option, .control, .shift]) == .command,
              let action = event.keyCode == 3 ? onFind : event.keyCode == 40 ? onSearch : nil else { return false }
        if !event.isARepeat { action() }
        return true
    }

    private func handleFullscreenEquivalent(_ event: NSEvent) -> Bool {
        guard attachedSheet == nil else { return false }
        if let command = WindowKeys.command(forKeyEquivalent: event.charactersIgnoringModifiers,
                                            modifiers: event.modifierFlags) {
            return event.isARepeat || onCommand?(command) == true
        }
        return false
    }

    /// Command-period still cancels the active surface or fullscreen. The router
    /// handles the customizable Escape binding before AppKit gets the event.
    override func cancelOperation(_ sender: Any?) {
        guard !isBrowsingLibrary else { return super.cancelOperation(sender) }
        if let inputRouter {
            if inputRouter.cancel(in: self) { return }
            guard let event = NSApp.currentEvent, let press = KeyPress(event: event),
                  press.key == "period", press.modifiers == ShortcutModifiers(cmd: true) else {
                super.cancelOperation(sender)
                return
            }
            if press.isRepeat { return }
        }
        _ = onCommand?(.exitFullscreen)
    }

    @objc func paste(_ sender: Any?) {
        guard !isBrowsingLibrary, attachedSheet == nil, !PlayerInputRouter.isTextInput(firstResponder) else { return }
        onPasteURL?()
    }

    override func validateUserInterfaceItem(_ item: any NSValidatedUserInterfaceItem) -> Bool {
        if item.action == #selector(NSText.paste(_:)) {
            guard !isBrowsingLibrary, attachedSheet == nil, !PlayerInputRouter.isTextInput(firstResponder),
                  onPasteURL != nil else {
                return false
            }
            return !(NSPasteboard.general.string(forType: .string)?
                .trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
        }
        return super.validateUserInterfaceItem(item)
    }
}

/// The player window's behaviour (#881): native fullscreen from F, Escape,
/// Control-Command-F and a double click on the video; the window fitted to the
/// video when a file opens; the video area's aspect kept while video shows; and
/// the transparent title bar whose traffic lights and title follow the OSC.
///
/// The fit, the fit each opened source is owed and the click rules are
/// okp-core's, asked through the session (`WindowRules`).
final class PlayerWindowController: NSObject, WindowChromeVisibility {
    let window: PlayerWindow
    let titleChrome = TitleChrome()
    private let resizeHighlight = WindowResizeHighlight()
    private(set) var isPinned = false
    private var idleFrame: CGRect?
    private var normalFrame: CGRect?
    private var frameDefaults: UserDefaults?
    private var idleFrameResizedInPrivate = false
    private var savedPlaybackResize = false
    private var browserReturnFrame: CGRect?
    private var previousKeyLoopSetting: Bool?
    private(set) var fullscreenTransition = false
    var onExitMiniPlayer: (() -> Void)?
    var onExitCompactMusic: (() -> Void)?
    var canEnterMiniPlayer: Bool { canChangePresentation && !window.isCompactMusic }
    var canChangePresentation: Bool {
        !fullscreenTransition && !window.isInFullscreen && !window.isBrowsingLibrary && window.attachedSheet == nil
    }
    /// The window has entered or left fullscreen, where the system owns the lights.
    var onLightsMoved: ((_ fullscreen: Bool) -> Void)?
    private var nativeLights: (origins: [CGFloat], height: CGFloat)?
    private var placingLights = false
    private weak var watchedClose: NSButton?
    /// The menu bar and the top row expose the same player window preference.
    var onPinChanged: ((Bool) -> Void)?
    var dismissTransient: (() -> Bool)?
    /// Optional work area supplied by hosted verification.
    var verificationWorkArea: CGRect?
    var applyInitialFit = true
    var allowVideoFullscreen = true
    var applyFloatingLevel = true
    /// A drag on the video or empty background moves the window (#1012). Hosted verification turns
    /// it off for its negative control.
    var allowWindowDrag = true
    /// A press may move the window in a normal window only. The
    /// Mini-Player moves itself, and a fullscreen window has nowhere to go.
    var canDragWindow: Bool {
        allowWindowDrag && !chrome.fullscreen && !fullscreenTransition && !window.isInFullscreen
            && !window.isMiniPlayer && !window.isCompactMusic && window.isMovable && window.attachedSheet == nil
    }
    private var workArea: CGRect? { verificationWorkArea ?? window.screen?.visibleFrame ?? NSScreen.main?.visibleFrame }
    /// Reassert the active presentation after AppKit has restored the content.
    var onRestoreContent: (() -> Void)?
    /// Called when the window has entered (true) or left (false) fullscreen.
    var onFullscreenChanged: ((Bool) -> Void)?
    /// Enters or leaves native fullscreen. Tests replace it, so they never move
    /// a window to a new Space.
    var toggleFullscreen: () -> Void
    /// The content frame the latest fit gave the window.
    private(set) var lastFit: CGRect?
    /// The aspect the video area keeps while video shows.
    private(set) var aspect: CGSize?

    private weak var rules: WindowRules?
    private weak var videoArea: NSView?
    private weak var dragRoot: NSView?
    private var backgroundDrag: WindowDrag?
    private var resizeDrag: (edges: WindowEdges, start: CGPoint, frame: CGRect)?
    private var showingResizeCursor = false
    weak var subtitleSession: SessionClient?
    private var dualSubtitleAspect: Double?
    private var subtitleTitleVisible = false
    private var chrome = WindowChromeState()
    /// Counts chrome changes, so a fade that finishes after a newer change
    /// leaves the newer one alone.
    private var chromeChanges = 0
    private var pendingFullscreenFit: VideoGeometry?
    private var playingSource: MediaSource?
    private var playingEdition: JellyfinLibrary.PlaybackEdition?
    private var smokeRoundTrip: ((String?) -> Void)?
    private var smokeVideoAreas: [CGSize] = []

    convenience init(contentRect: NSRect) {
        self.init(window: PlayerWindow(contentRect: contentRect, styleMask: PlayerWindow.style,
                                       backing: .buffered, defer: false))
    }

    init(window: PlayerWindow) {
        self.window = window
        toggleFullscreen = { [weak window] in window?.toggleFullScreen(nil) }
        super.init()
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        window.titlebarSeparatorStyle = .none
        titleChrome.trafficLights = { [weak self] in self?.trafficLights ?? [] }
        updatePin()
        window.collectionBehavior.insert(.fullScreenPrimary)
        window.onCommand = { [weak self] command in self?.perform(command) ?? false }
        window.canDragByContent = { [weak self] in self?.canDragWindow ?? false }
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(lightVariantChanged),
                           name: .okPlayerLightVariantChanged, object: nil)
        watchCloseButton()
        for name in [NSWindow.didResizeNotification, NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification] {
            center.addObserver(self, selector: #selector(placeTrafficLights), name: name, object: window)
        }
        center.addObserver(self, selector: #selector(willEnterFullScreen(_:)),
                           name: NSWindow.willEnterFullScreenNotification, object: window)
        center.addObserver(self, selector: #selector(didEnterFullScreen(_:)),
                           name: NSWindow.didEnterFullScreenNotification, object: window)
        center.addObserver(self, selector: #selector(willExitFullScreen(_:)),
                           name: NSWindow.willExitFullScreenNotification, object: window)
        center.addObserver(self, selector: #selector(didExitFullScreen(_:)),
                           name: NSWindow.didExitFullScreenNotification, object: window)
    }

    deinit { NotificationCenter.default.removeObserver(self) }

    // Changing between two Aqua palettes does not trigger an appearance change.
    // Redraw the existing views without rebuilding the player or losing focus.
    @objc private func lightVariantChanged() {
        func invalidate(_ view: NSView) {
            view.needsDisplay = true
            view.subviews.forEach(invalidate)
        }
        if let content = window.contentView { invalidate(content) }
    }

    /// Put the title over the full-window content and connect playback clicks.
    func install(in root: NSView, videoArea: NSView) {
        self.videoArea = videoArea
        dragRoot = root
        window.onBackgroundInput = { [weak self] in self?.handleBackgroundDrag($0) ?? false }
        titleChrome.onLayout = { [weak self] in self?.updateSecondarySubtitleClearance() }
        titleChrome.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(titleChrome)
        resizeHighlight.install(in: root)
        NSLayoutConstraint.activate([
            titleChrome.topAnchor.constraint(equalTo: root.topAnchor),
            titleChrome.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            titleChrome.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            titleChrome.trailingAnchor.constraint(equalTo: root.trailingAnchor),
        ])
        if let video = videoArea as? VideoView {
            video.onClick = { [weak self] clickCount in
                self?.releaseVideoClick(count: clickCount)
            }
            video.canDragWindow = { [weak self] in self?.canDragWindow ?? false }
            video.onWindowDragBegan = { [weak self] in self?.cancelVideoClick() }
        }
        applyChrome(animated: false)
    }

    /// Test the press once. A drag across a button still belongs to the
    /// background, and one that started on a control stays with that control.
    func isDraggableBackground(at point: NSPoint) -> Bool {
        guard let root = dragRoot, let host = root.superview,
              !isOnTrafficLight(point),
              root.bounds.insetBy(dx: WindowEdges.grab, dy: WindowEdges.grab).contains(root.convert(point, from: nil)),
              let hit = root.hitTest(host.convert(point, from: nil)) else { return false }
        // The top row reaches into AppKit's title bar. Its free space drags the
        // window; every other view there leaves the press to AppKit.
        if hit is WindowDragBackground.Surface { return true }
        guard window.contentLayoutRect.contains(point) else { return false }
        if hit === root || (hit === videoArea && !(hit is VideoView)) { return true }
        return WelcomeFirstRun.isPassiveBackground(hit)
    }

    private func isOnTrafficLight(_ point: NSPoint) -> Bool {
        trafficLights.contains { button in
            !button.isHiddenOrHasHiddenAncestor && button.window === window
                && button.bounds.contains(button.convert(point, from: nil))
        }
    }

    private func resizeEdges(at point: CGPoint) -> WindowEdges {
        guard isStandardWindow, window.styleMask.contains(.resizable), !window.inLiveResize,
              let root = dragRoot, let host = root.superview else { return [] }
        let edges = WindowEdges.at(point, in: CGRect(origin: .zero, size: window.frame.size))
        guard !edges.isEmpty else { return [] }
        if isOnTrafficLight(point) { return [] }
        var hit = root.hitTest(host.convert(point, from: nil))
        while let view = hit, view !== root {
            if view is NSControl { return [] }
            hit = view.superview
        }
        return edges
    }

    private func handleBackgroundDrag(_ event: NSEvent) -> Bool {
        switch event.type {
        case .mouseMoved:
            let point = window.convertPoint(fromScreen: WindowDrag.screenPoint(of: event, in: window))
            let edges = resizeEdges(at: point)
            if !edges.isEmpty { edges.cursor.set() }
            else if showingResizeCursor { NSCursor.arrow.set() }
            showingResizeCursor = !edges.isEmpty
            return false
        case .leftMouseDown:
            backgroundDrag = nil
            resizeDrag = nil
            guard !event.modifierFlags.contains(.control) else { return false }
            let start = WindowDrag.screenPoint(of: event, in: window)
            let point = window.convertPoint(fromScreen: start)
            let edges = resizeEdges(at: point)
            if !edges.isEmpty {
                window.makeKey()
                cancelVideoClick()
                resizeDrag = (edges, start, window.frame)
                return true
            }
            guard canDragWindow, isDraggableBackground(at: point) else { return false }
            if event.clickCount == 2, point.y > window.frame.height - BrowserToolbar.height {
                titleBarDoubleClick()
                return true
            }
            window.makeKey()
            // The press ends here, so AppKit does not raise the window itself.
            if window.isVisible { window.orderFront(nil) }
            backgroundDrag = WindowDrag(start: start, frame: window.frame)
        case .leftMouseDragged:
            if let drag = resizeDrag {
                guard isStandardWindow else { resizeDrag = nil; return true }
                let point = WindowDrag.screenPoint(of: event, in: window)
                let delta = CGPoint(x: point.x - drag.start.x, y: point.y - drag.start.y)
                var proposal = drag.edges.proposal(from: drag.frame, delta: delta)
                proposal.width = min(window.maxSize.width, max(window.minSize.width, proposal.width))
                proposal.height = min(window.maxSize.height, max(window.minSize.height, proposal.height))
                let size = windowWillResize(to: proposal, from: drag.frame.size)
                let frame = drag.edges.anchored(size, to: drag.frame)
                restore(frame)
                return true
            }
            guard var drag = backgroundDrag else { return false }
            guard canDragWindow else { backgroundDrag = nil; return true }
            drag.move(window: window, to: WindowDrag.screenPoint(of: event, in: window), allowed: true) {
                cancelVideoClick()
            }
            backgroundDrag = drag
        case .leftMouseUp:
            if let drag = resizeDrag {
                resizeDrag = nil
                if window.frame != drag.frame {
                    // setFrame does not generate the native end-of-resize callback.
                    window.delegate?.windowDidEndLiveResize?(Notification(name: NSWindow.didEndLiveResizeNotification,
                                                                          object: window))
                }
                return true
            }
            guard backgroundDrag != nil else { return false }
            backgroundDrag = nil
        default:
            return false
        }
        return true
    }

    func connect(_ rules: WindowRules) {
        self.rules = rules
    }

    private func releaseVideoClick(count: Int) {
        guard rules?.releaseVideoClick(count: count) == true else { return }
        if window.isMiniPlayer {
            onExitMiniPlayer?()
        } else if allowVideoFullscreen {
            perform(.toggleFullscreen)
        }
    }

    func presentationChanged() {
        cancelVideoClick()
        applyChrome(animated: false)
    }

    private var browserTitle = "Jellyfin Library"
    func setLibraryVisible(_ visible: Bool, title: String = "Jellyfin Library") {
        browserTitle = title
        if visible && !window.isBrowsingLibrary {
            // Browser pages resize freely. Keep the video frame across page
            // switches, even when the browser no longer has the video aspect.
            browserReturnFrame = playingSource != nil && aspect != nil ? (normalFrame ?? window.frame) : nil
        } else if !visible && window.isBrowsingLibrary, let frame = browserReturnFrame {
            if isStandardWindow {
                restore(frame)
            } else if normalFrame != nil {
                normalFrame = frame
            }
        }
        // SwiftUI inserts the username and password fields after Quick Connect
        // is already in the window. Keep AppKit's Tab order current as it does.
        if visible && previousKeyLoopSetting == nil {
            previousKeyLoopSetting = window.autorecalculatesKeyViewLoop
            window.autorecalculatesKeyViewLoop = true
        } else if !visible, let previousKeyLoopSetting {
            window.autorecalculatesKeyViewLoop = previousKeyLoopSetting
            self.previousKeyLoopSetting = nil
        }
        window.isBrowsingLibrary = visible
        // Keep the semantic window title for the Window menu and VoiceOver.
        // The shared source selector already names the visible destination.
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        updateWindowTitle()
        presentationChanged()
    }

    private func updateWindowTitle() {
        let title = window.isBrowsingLibrary ? browserTitle : titleChrome.title
        let name = title == "OK Player" ? title : "\(title) — OK Player"
        if window.title != name { window.title = name }
    }

    func cancelVideoClick() { _ = rules?.releaseVideoClick(count: 0) }

    func compactVideoClick(count: Int) { releaseVideoClick(count: count) }

    /// The session reported a batch; `snapshot` is the state after it.
    func sessionChanged(_ snapshot: SessionSnapshot, standardFrame: CGRect? = nil,
                        edition: JellyfinLibrary.PlaybackEdition? = nil) {
        let dualAspect = snapshot.tracks.filter { $0.kind == .subtitle && $0.selected }.count > 1
            ? snapshot.video?.displayAspect : nil
        if dualSubtitleAspect != dualAspect {
            dualSubtitleAspect = dualAspect
            updateSecondarySubtitleClearance()
        }
        if playingSource != snapshot.source {
            if edition == nil || edition != playingEdition { browserReturnFrame = nil }
            playingEdition = edition
        }
        if playingSource != snapshot.source || snapshot.video == nil { pendingFullscreenFit = nil }
        playingSource = snapshot.source
        if let source = snapshot.source {
            if !chrome.hasMedia && !chrome.fullscreen { idleFrame = standardFrame ?? window.frame }
            let title = snapshot.title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            if source.isYouTubeVideoPage {
                titleChrome.title = source.playbackTitle(title)
            } else if source.kind == .url {
                let unnamed = title.isEmpty || title == "Untitled media" || title == source.location
                    || PlayerWindow.isSourceAddress(title)
                titleChrome.title = unnamed ? "OK Player" : title
            } else {
                titleChrome.title = title.isEmpty ? OpenNotice.displayName(for: source) : title
            }
        } else if chrome.hasMedia {
            titleChrome.title = "OK Player"
        }
        let overVideo = snapshot.video != nil
        if titleChrome.overVideo != overVideo {
            titleChrome.overVideo = overVideo
        }
        let hasMedia = snapshot.source != nil
        if chrome.hasMedia != hasMedia {
            chrome.hasMedia = hasMedia
            if !hasMedia { lastFit = nil }
            applyChrome(animated: false)
        }
        updateWindowTitle()
        aspect = VideoAreaAspect.lock(for: snapshot.video)
        if !hasMedia { restoreIdleFrame() }
        // The session owns which source is owed a fit.
        if snapshot.video != nil && !window.isCompactMusic && !window.isBrowsingLibrary { takeInitialFit() }
    }

    private func restoreIdleFrame() {
        guard !chrome.hasMedia, !chrome.fullscreen, !fullscreenTransition, let frame = idleFrame else { return }
        idleFrame = nil
        restore(frame)
    }

    private func restore(_ frame: CGRect) {
        let safe = workArea.map { frame.fitted(inside: $0) } ?? frame
        if window.frame != safe { window.setFrame(safe, display: canDisplayFrameChange) }
    }

    /// The defaults domain belongs to this app bundle. Verification and smoke
    /// windows pass nil so they neither read nor replace a user's placement.
    func placeWindow(using defaults: UserDefaults?) {
        frameDefaults = defaults
        guard let defaults, let area = workArea else { window.center(); return }
        let areas = verificationWorkArea.map { [$0] } ?? NSScreen.screens.map(\.visibleFrame)
        let saved = PlayerWindowFrame.restore(from: defaults, minimum: window.minSize, maximum: window.maxSize,
                                              areas: areas, fallback: area)
        let frame = PlayerWindowFrame.launch(saved: saved, defaults: defaults, areas: areas, fallback: area)
        window.setFrame(frame, display: false)
    }

    private var isStandardWindow: Bool {
        !chrome.fullscreen && !fullscreenTransition && !window.isInFullscreen && !window.isMiniPlayer
            && !window.isCompactMusic && !window.isMiniaturized && window.attachedSheet == nil
    }

    /// Capture moves of the idle window. While playing, automatic media fits
    /// must not overwrite the last size the user chose by dragging an edge.
    func saveIdleWindowFrame(privateSession: Bool) {
        guard !chrome.hasMedia, idleFrame == nil, isStandardWindow, !privateSession,
              !idleFrameResizedInPrivate, !savedPlaybackResize, let frameDefaults else { return }
        PlayerWindowFrame.save(window.frame, to: frameDefaults)
    }

    var canTogglePin: Bool {
        !chrome.fullscreen && !fullscreenTransition && !window.isInFullscreen && !window.isMiniPlayer
    }

    @objc func togglePin() {
        guard canTogglePin else { return }
        isPinned.toggle()
        updatePin()
        onPinChanged?(isPinned)
    }

    private func updatePin() {
        let level: NSWindow.Level = window.isMiniPlayer || (isPinned && canTogglePin) ? .floating : .normal
        if applyFloatingLevel, window.level != level { window.level = level }
    }

    /// The frame size a resize towards `frameSize` settles on: while video
    /// shows, the video area keeps the video's aspect. Called from the window
    /// delegate's `windowWillResize(_:to:)`.
    func windowWillResize(to frameSize: NSSize) -> NSSize {
        windowWillResize(to: frameSize, from: window.frame.size)
    }

    private func windowWillResize(to frameSize: NSSize, from start: NSSize) -> NSSize {
        guard !chrome.fullscreen, !window.isInFullscreen, !fullscreenTransition,
              !window.isMiniPlayer, !window.isCompactMusic, !window.isBrowsingLibrary else {
            return frameSize
        }
        let proposed = contentSize(forFrameSize: frameSize)
        let minimum = contentSize(forFrameSize: window.minSize)
        let maximum = workArea.map { contentSize(forFrameSize: $0.size) }
        let size: CGSize
        if let aspect {
            size = VideoAreaAspect.constrain(proposed: proposed, current: contentSize(forFrameSize: start),
                                             video: aspect, chrome: videoChrome, minimum: minimum, maximum: maximum)
        } else if let maximum {
            size = CGSize(width: min(proposed.width, maximum.width), height: min(proposed.height, maximum.height))
        } else {
            size = proposed
        }
        return window.frameRect(forContentRect: NSRect(origin: .zero, size: size)).size
    }

    /// AppKit chooses the frame origin from the edge being dragged. After the
    /// gesture, keep the resulting title and controls on the active display.
    func windowDidEndLiveResize(privateSession: Bool = false) {
        guard isStandardWindow else { return }
        restore(window.frame)
        // Turning Private off does not change the idle frame. A movie can
        // borrow it and restore it later, even after a regular video resize.
        if idleFrame == nil { idleFrameResizedInPrivate = privateSession }
        guard !privateSession else { return }
        if window.isBrowsingLibrary, idleFrame != nil {
            idleFrame = window.frame
            idleFrameResizedInPrivate = false
        }
        // Closing a video restores the older Home frame. Saving that frame
        // at shutdown would undo the user's most recent playback resize.
        savedPlaybackResize = chrome.hasMedia && !window.isBrowsingLibrary
        if let frameDefaults { PlayerWindowFrame.save(window.frame, to: frameDefaults) }
    }

    /// Carry out a window command; returns whether it did anything.
    @discardableResult
    func perform(_ command: WindowCommand) -> Bool {
        if command == .exitFullscreen, dismissTransient?() == true { return true }
        if window.isMiniPlayer {
            onExitMiniPlayer?()
            if command == .exitFullscreen { return !window.isMiniPlayer }
        }
        if window.isCompactMusic, command == .toggleFullscreen { onExitCompactMusic?() }
        guard !window.isMiniPlayer, !window.isCompactMusic, !fullscreenTransition,
              command.togglesFullscreen(isFullscreen: window.isInFullscreen) else { return false }
        // Capture the standard frame after leaving the compact presentation
        // and before AppKit starts resizing the window for its new Space.
        if !window.isInFullscreen { normalFrame = window.frame }
        toggleFullscreen()
        return true
    }

    func oscVisibilityChanged(_ visible: Bool, animated: Bool) {
        guard chrome.oscVisible != visible else { return }
        chrome.oscVisible = visible
        applyChrome(animated: animated)
    }

    /// The room the window's own controls take outside the video area: the
    /// content's size less the video area's, as laid out now.
    var videoChrome: CGSize {
        guard let videoArea, let content = window.contentView else { return .zero }
        content.layoutSubtreeIfNeeded()
        let area = videoArea.convert(videoArea.bounds, to: content).size
        return CGSize(width: max(0, content.bounds.width - area.width),
                      height: max(0, content.bounds.height - area.height))
    }

    private func contentSize(forFrameSize size: NSSize) -> CGSize {
        window.contentRect(forFrameRect: NSRect(origin: .zero, size: size)).size
    }

    /// Take the fit the current source is owed, if the session has one. In
    /// fullscreen the fit is spent without resizing: like core's initial fit, it
    /// never leaves a window state the user chose.
    private func takeInitialFit() {
        guard let rules, let area = workArea, let screen = window.screen ?? NSScreen.main,
              !fullscreenTransition else { return }
        // Reopening the corner video from a browser row gives the same file a
        // new one-shot fit. Consume it without resizing. Expanding the corner
        // alone owes no fit and must not suppress a future independent open.
        defer { browserReturnFrame = nil }
        guard let content = rules.initialWindowFit(backingScale: screen.backingScaleFactor,
                                                    visibleFrame: area,
                                                    minSize: contentSize(forFrameSize: window.minSize),
                                                    chrome: videoChrome),
              !window.isInFullscreen, !window.isMiniPlayer, applyInitialFit, browserReturnFrame == nil else { return }
        applyFit(content, in: area)
    }

    func fitWindow(to video: VideoGeometry) {
        guard !fullscreenTransition, !window.isMiniPlayer, !window.isCompactMusic else { return }
        if window.isInFullscreen {
            pendingFullscreenFit = video
            perform(.exitFullscreen)
            return
        }
        guard let rules, let area = workArea, let screen = window.screen ?? NSScreen.main,
              let content = rules.windowFit(video: video, backingScale: screen.backingScaleFactor, visibleFrame: area,
                                            minSize: contentSize(forFrameSize: window.minSize),
                                            chrome: videoChrome) else { return }
        aspect = VideoAreaAspect.lock(for: video)
        applyFit(content, in: area)
    }

    // Playback can discover its geometry before the app is brought forward.
    // Keep the frame ready without asking AppKit to display the hidden window.
    private var canDisplayFrameChange: Bool {
        window.isVisible && NSApp.isActive && !NSApp.isHidden
    }

    private func applyFit(_ content: CGRect, in area: CGRect) {
        var target = aspectFittedFrame(content: content, in: area)
        window.setFrame(target, display: canDisplayFrameChange)
        if target.size != window.frame.size {
            // AppKit may enlarge a narrow frame for its native title controls.
            target = aspectFittedFrame(content: window.contentRect(forFrameRect: window.frame), in: area)
            window.setFrame(target, display: canDisplayFrameChange)
        }
        lastFit = window.contentRect(forFrameRect: target)
    }

    private func aspectFittedFrame(content: CGRect, in area: CGRect) -> CGRect {
        let size = aspect.map { video in
            // The core reserves desktop space in the initial fit. A narrow
            // title-safe window can use that reserve to avoid pillarboxing.
            VideoAreaAspect.constrain(proposed: content.size, current: content.size, video: video,
                                      chrome: videoChrome, minimum: contentSize(forFrameSize: window.minSize),
                                      maximum: contentSize(forFrameSize: area.size))
        } ?? content.size
        let centered = CGRect(x: (content.midX - size.width / 2).rounded(),
                              y: (content.midY - size.height / 2).rounded(), width: size.width, height: size.height)
        return window.frameRect(forContentRect: centered).fitted(inside: area)
    }

    var trafficLights: [NSButton] {
        [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton]
            .compactMap { window.standardWindowButton($0) }
    }

    /// Centre the lights in the top row. AppKit lays them out for its own
    /// 28-point title bar and does so again on a resize, a title change or a
    /// new key window, so this also runs whenever the close button moves.
    @objc private func placeTrafficLights() {
        watchCloseButton()
        let lights = trafficLights
        guard !placingLights, lights.count == 3, let bar = lights[0].superview, let container = bar.superview,
              let frame = container.superview else { return }
        placingLights = true
        defer { placingLights = false }
        let standard = !chrome.fullscreen && !fullscreenTransition && !window.isInFullscreen
            && !window.isMiniPlayer && !window.isCompactMusic
        if nativeLights == nil {
            guard standard else { return }
            nativeLights = (lights.map(\.frame.minX), container.frame.height)
        }
        guard let native = nativeLights, !chrome.fullscreen, !fullscreenTransition, !window.isInFullscreen else { return }
        let height = standard ? BrowserToolbar.height : native.height
        let target = NSRect(x: 0, y: frame.isFlipped ? 0 : frame.bounds.height - height, width: frame.bounds.width, height: height)
        if container.frame != target { container.frame = target }
        if bar.frame != container.bounds { bar.frame = container.bounds }
        for (button, x) in zip(lights, native.origins) {
            let origin = NSPoint(x: x + (standard ? 20 - native.origins[0] : 0),
                                 y: ((bar.bounds.height - button.frame.height) / 2).rounded())
            if button.frame.origin != origin { button.setFrameOrigin(origin) }
        }
        titleChrome.needsLayout = true
    }

    /// A change of the title, or of a light's opacity or visibility, makes AppKit
    /// lay out its title bar again. It ignores a move of the button it is placing
    /// at that moment, so the lights return to the row on the next turn.
    @objc private func closeButtonMoved() {
        guard !placingLights else { return }
        placeTrafficLights()
        DispatchQueue.main.async { [weak self] in self?.placeTrafficLights() }
    }

    /// AppKit may replace the buttons when the window changes its style.
    private func watchCloseButton() {
        let close = window.standardWindowButton(.closeButton)
        guard close !== watchedClose else { return }
        let center = NotificationCenter.default
        if let watchedClose { center.removeObserver(self, name: NSView.frameDidChangeNotification, object: watchedClose) }
        watchedClose = close
        guard let close else { return }
        close.postsFrameChangedNotifications = true
        center.addObserver(self, selector: #selector(closeButtonMoved), name: NSView.frameDidChangeNotification, object: close)
    }

    /// The free space of the top row stands in for the title bar.
    private func titleBarDoubleClick() {
        switch UserDefaults.standard.string(forKey: "AppleActionOnDoubleClick") {
        case "Minimize": window.performMiniaturize(nil)
        case "None": break
        default: window.performZoom(nil)
        }
    }

    /// The full-width band occupied by the floating title row, in video coordinates.
    func titleBand(in video: NSView) -> CGRect {
        let controls = trafficLights
        let bottom = controls.filter { !$0.bounds.isEmpty }
            .map { $0.convert($0.bounds, to: video).minY }.min() ?? video.bounds.maxY
        let nativeBottom = video.convert(window.contentLayoutRect, from: nil).maxY
        let edge = max(video.bounds.minY, min(bottom, nativeBottom, video.bounds.maxY))
        return CGRect(x: video.bounds.minX, y: edge, width: video.bounds.width, height: video.bounds.maxY - edge)
    }

    private func updateSecondarySubtitleClearance() {
        guard let subtitleSession, let video = videoArea else { return }
        guard subtitleTitleVisible, let aspect = dualSubtitleAspect, aspect.isFinite, aspect > 0 else {
            subtitleSession.setSecondarySubtitleClearance(referenceHeight: 0, obscuredTop: 0)
            return
        }
        let height = min(video.bounds.height, video.bounds.width / CGFloat(aspect))
        let obscured = titleBand(in: video).height
        subtitleSession.setSecondarySubtitleClearance(referenceHeight: height, obscuredTop: obscured + 4)
    }

    private func setSubtitleTitleVisible(_ visible: Bool) {
        subtitleTitleVisible = visible
        updateSecondarySubtitleClearance()
    }

    /// Show or hide the traffic lights and title. Hidden ones are
    /// `isHidden`, not only transparent: a transparent button still takes clicks.
    private func applyChrome(animated: Bool) {
        chromeChanges += 1
        let change = chromeChanges
        let hideChrome = chrome.fullscreen || window.isMiniPlayer || window.isCompactMusic
        if hideChrome { resizeHighlight.clear() }
        updatePin()
        let showLights = window.isBrowsingLibrary || window.isCompactMusic || chrome.trafficLightsVisible
        let showTitle = !hideChrome && (window.isBrowsingLibrary || chrome.titleChromeVisible)
        let lights = trafficLights
        titleChrome.needsLayout = true
        let views: [(NSView, Bool)] = lights.map { ($0 as NSView, showLights) }
            + [(titleChrome, showTitle)]
        placeTrafficLights()
        onLightsMoved?(chrome.fullscreen)
        for (view, show) in views where show { view.isHidden = false }
        guard animated, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else {
            for (view, show) in views {
                view.alphaValue = show ? 1 : 0
                view.isHidden = !show
            }
            placeTrafficLights()
            setSubtitleTitleVisible(showTitle)
            return
        }
        placeTrafficLights()
        if showTitle { setSubtitleTitleVisible(true) }
        NSAnimationContext.runAnimationGroup({ context in
            context.duration = 0.18
            for (view, show) in views { view.animator().alphaValue = show ? 1 : 0 }
        }, completionHandler: { [weak self] in
            guard let self, self.chromeChanges == change else { return }
            for (view, show) in views where !show { view.isHidden = true }
            self.placeTrafficLights()
            if !showTitle { self.setSubtitleTitleVisible(false) }
        })
    }

    @objc private func willEnterFullScreen(_ notification: Notification) {
        // The native title-bar action can enter without going through perform.
        if normalFrame == nil { normalFrame = window.frame }
        fullscreenTransition = true
        chrome.fullscreen = true
        applyChrome(animated: false)
    }

    @objc private func didEnterFullScreen(_ notification: Notification) {
        fullscreenTransition = false
        onFullscreenChanged?(true)
        // The smoke leaves again with Escape, once the new Space has settled.
        guard smokeRoundTrip != nil else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
            self?.smokeSendKey("\u{1b}", keyCode: WindowKeys.escapeKeyCode)
        }
    }

    @objc private func willExitFullScreen(_ notification: Notification) {
        fullscreenTransition = true
    }

    @objc private func didExitFullScreen(_ notification: Notification) {
        // AppKit can still apply its own frame as it unwinds this notification.
        // Restore the standard frame on the next main queue turn.
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.window.isInFullscreen else { return }
            self.finishExitingFullscreen()
        }
    }

    private func finishExitingFullscreen() {
        fullscreenTransition = false
        chrome.fullscreen = false
        applyChrome(animated: false)
        if let frame = normalFrame { restore(frame) }
        normalFrame = nil
        restoreIdleFrame()
        if let fit = pendingFullscreenFit {
            pendingFullscreenFit = nil
            fitWindow(to: fit)
        }
        onRestoreContent?()
        onFullscreenChanged?(false)
        finishSmokeRoundTrip(nil)
    }

    func fullscreenFailed() {
        fullscreenTransition = false
        chrome.fullscreen = window.isInFullscreen
        if !chrome.fullscreen { normalFrame = nil }
        applyChrome(animated: false)
        restoreIdleFrame()
        onRestoreContent?()
        finishSmokeRoundTrip("AppKit could not change fullscreen state")
    }
}

// The smoke's checks (`--smoke-test`, run by the macOS workflows).
extension PlayerWindowController {
    /// What is wrong with the window after a file with `video` opened, or nil
    /// when the fit sized it, the video view has the video's aspect, a resize
    /// keeps that aspect, and the video reaches every edge of the content.
    /// Leaves the window at the resized size.
    func smokeFitFailure(video: VideoGeometry?) -> String? {
        guard let video else { return "The session reported no video size" }
        guard let fit = lastFit else { return "The window was not fitted to the \(video.width)x\(video.height) video" }
        let content = contentSize(forFrameSize: window.frame.size)
        guard content == fit.size else { return "The window content is \(content), not the fitted \(fit.size)" }
        let expected = CGSize(width: CGFloat(video.width), height: CGFloat(video.height))
        if let failure = smokeVideoAreaFailure(expected, after: "the fit") { return failure }
        // Grow the window the way a drag on its corner proposes, through the
        // same rule the window delegate applies.
        let proposed = NSSize(width: window.frame.width + 160, height: window.frame.height + 20)
        window.setFrame(NSRect(origin: window.frame.origin, size: windowWillResize(to: proposed)), display: true)
        if let failure = smokeVideoAreaFailure(expected, after: "a resize") { return failure }
        guard videoChrome == .zero else { return "The video does not fill the window content" }
        return nil
    }

    private func smokeVideoAreaFailure(_ video: CGSize, after step: String) -> String? {
        guard let videoArea, let content = window.contentView else { return "The window has no video view" }
        content.layoutSubtreeIfNeeded()
        let area = videoArea.bounds.size
        smokeVideoAreas.append(area)
        guard area.width > 0, area.height > 0, abs(area.width - area.height * video.width / video.height) <= 1 else {
            return "After \(step) the video view is \(Int(area.width))x\(Int(area.height)), "
                + "not at the video's \(Int(video.width)):\(Int(video.height)) aspect"
        }
        return nil
    }

    /// `fit=WxH video_area=WxH,WxH aspect=W:H` for the smoke line:
    /// the fitted content, the video view after the fit and after a resize.
    var smokeFitSummary: String {
        let fit = lastFit.map { "\(Int($0.width))x\(Int($0.height))" } ?? "none"
        let areas = smokeVideoAreas.map { "\(Int($0.width))x\(Int($0.height))" }.joined(separator: ",")
        let lock = aspect.map { "\(Int($0.width)):\(Int($0.height))" } ?? "none"
        return "fit=\(fit) video_area=\(areas.isEmpty ? "none" : areas) aspect=\(lock)"
    }

    /// Press F on the video view to enter fullscreen and Escape to leave it,
    /// as key events through the window. Calls `completion` once the window is
    /// back, or with what went wrong.
    func smokeFullscreenRoundTrip(timeout: TimeInterval, completion: @escaping (String?) -> Void) {
        smokeRoundTrip = completion
        DispatchQueue.main.asyncAfter(deadline: .now() + timeout) { [weak self] in
            guard let self else { return }
            self.finishSmokeRoundTrip("F and Escape did not enter and leave fullscreen within \(Int(timeout)) s "
                                      + "(fullscreen now: \(self.window.isInFullscreen))")
        }
        guard let videoArea, window.makeFirstResponder(videoArea) else {
            finishSmokeRoundTrip("The video view does not take key presses")
            return
        }
        smokeSendKey("f", keyCode: 3)
    }

    /// A key press delivered the way AppKit delivers one to this window: to its
    /// first responder, then up the responder chain.
    private func smokeSendKey(_ characters: String, keyCode: UInt16) {
        guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                                           timestamp: ProcessInfo.processInfo.systemUptime,
                                           windowNumber: window.windowNumber, context: nil,
                                           characters: characters, charactersIgnoringModifiers: characters,
                                           isARepeat: false, keyCode: keyCode) else {
            finishSmokeRoundTrip("Could not make a key event for \(characters)")
            return
        }
        window.sendEvent(event)
    }

    private func finishSmokeRoundTrip(_ failure: String?) {
        guard let completion = smokeRoundTrip else { return }
        smokeRoundTrip = nil
        // Not inside AppKit's fullscreen notification: the smoke closes the window next.
        DispatchQueue.main.async { completion(failure) }
    }
}
