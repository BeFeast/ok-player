import AppKit
import COKPCore
import OpenGL
import OpenGL.GL3
import QuartzCore

/// The CGL pixel format and context the video layer draws with: one of each for
/// the life of the layer, whatever happens to the window's size or screen.
final class GLSurface {
    /// What Core Animation has done with the context so far: how often
    /// `copyCGLContext` handed it out, how many of those came back through
    /// `releaseCGLContext`, and every context it drew into. The smoke checks that
    /// resizing the window leaves exactly one context held and drawn into.
    struct ContextUse {
        var copies = 0
        var releases = 0
        var drawnInto: Set<CGLContextObj> = []
        /// Contexts Core Animation holds now.
        var held: Int { copies - releases }
    }

    let pixelFormat: CGLPixelFormatObj
    let context: CGLContextObj
    /// The colour buffer has floating-point components (16 bits each), so EDR
    /// output later is a layer flag, not a new renderer.
    let floatColor: Bool

    private let useLock = NSLock()
    private var use = ContextUse()

    private init(pixelFormat: CGLPixelFormatObj, context: CGLContextObj, floatColor: Bool) {
        self.pixelFormat = pixelFormat
        self.context = context
        self.floatColor = floatColor
    }

    deinit {
        CGLReleaseContext(context)
        CGLReleasePixelFormat(pixelFormat)
    }

    /// A 3.2 core profile surface, float-capable when the renderer offers it.
    static func make() -> GLSurface? {
        let profile: [CGLPixelFormatAttribute] = [
            kCGLPFAOpenGLProfile, CGLPixelFormatAttribute(rawValue: kCGLOGLPVersion_3_2_Core.rawValue),
            kCGLPFADoubleBuffer, kCGLPFAAllowOfflineRenderers,
        ]
        let float: [CGLPixelFormatAttribute] = [
            kCGLPFAColorFloat, kCGLPFAColorSize, CGLPixelFormatAttribute(rawValue: 64),
        ]
        let attempts: [([CGLPixelFormatAttribute], Bool)] = [
            (profile + [kCGLPFAAccelerated] + float, true),
            (profile + float, true),
            (profile + [kCGLPFAAccelerated], false),
            (profile, false),
        ]
        for (attributes, floatColor) in attempts {
            var pixelFormat: CGLPixelFormatObj?
            var count: GLint = 0
            guard CGLChoosePixelFormat(attributes + [CGLPixelFormatAttribute(rawValue: 0)], &pixelFormat, &count) == kCGLNoError,
                  let pixelFormat else { continue }
            var context: CGLContextObj?
            guard CGLCreateContext(pixelFormat, nil, &context) == kCGLNoError, let context else {
                CGLReleasePixelFormat(pixelFormat)
                continue
            }
            return GLSurface(pixelFormat: pixelFormat, context: context, floatColor: floatColor)
        }
        return nil
    }

    /// Core Animation's context use; read from any thread.
    var contextUse: ContextUse {
        useLock.lock()
        defer { useLock.unlock() }
        return use
    }

    fileprivate func noteContextUse(_ change: (inout ContextUse) -> Void) {
        useLock.lock()
        change(&use)
        useLock.unlock()
    }

    /// Run `body` with the context locked and current on this thread, as every
    /// `okp_session_render_*` call needs.
    func withCurrentContext<Value>(_ body: () -> Value) -> Value {
        CGLLockContext(context)
        CGLSetCurrentContext(context)
        defer {
            CGLSetCurrentContext(nil)
            CGLUnlockContext(context)
        }
        return body()
    }
}

/// The video layer: libmpv's OpenGL render API in a `CAOpenGLLayer` with its own
/// context and its own serial render queue.
///
/// libmpv's update callback schedules an update on the render queue; when the
/// update says a frame is due, the display link is started, and its next tick
/// draws the frame on the render queue: `display()`, `CATransaction.flush()`, then
/// `okp_session_render_report_swap`. Nothing is drawn without a due frame (or a
/// redraw the view asks for after a resize), and nothing on the way from libmpv's
/// callback to the swap runs on the main thread: the display link ticks on a
/// thread of its own (`DisplayLinkThread`).
final class VideoLayer: CAOpenGLLayer {
    private static let renderQueueKey = DispatchSpecificKey<Bool>()

    let surface: GLSurface
    let pacer = FramePacer()
    let renderQueue = DispatchQueue(label: "uk.oklabs.ok-player.render", qos: .userInteractive)
    /// Starts the display link; called on the render queue. Set once, before the
    /// render context is created.
    var startLink: (() -> Void)?
    /// Reports a renderer failure on the main queue, and whether it may pass: later
    /// frames may render after one that did not, while a renderer that could not be
    /// created never draws.
    var onError: ((_ message: String, _ transient: Bool) -> Void)?

    // Render-queue state.
    private var session: OpaquePointer?
    /// Draws the frame that is due, or the current one again, at this size in pixels.
    private var render: ((GLint, GLint) -> Bool)?
    /// No frame stays in the layer: libmpv draws as ever, and what it drew is wiped at once. So a hidden
    /// layer never holds the last frame of a film that was closed.
    private var concealed = true
    /// This draw only wipes, and takes no frame from libmpv.
    private var wiping = false
    /// Waits for the first frame that stays in the layer, whichever draw brings it.
    private var revealed: (() -> Void)?
    /// Waits until the old frame is really gone from the layer.
    private var wiped: (() -> Void)?
    /// How often a `conceal` asks for another draw by itself, when nothing was drawn.
    private var tries = 0
    private var cleared = false
    private var drawing = false
    private var drewFrame = false
    private var renderFailed = false
    private var errorReported = false

    private let countersLock = NSLock()
    /// PROBE: `display()` calls for a wipe and for a picture, `draw` calls of Core Animation with and without a
    /// size, and pictures asked for with `reveal`; with the time of the last change of each.
    private var probe: [String: (count: Int, at: TimeInterval)] = [:]
    private func note(_ name: String) {
        countersLock.lock()
        probe[name] = ((probe[name]?.count ?? 0) + 1, ProcessInfo.processInfo.systemUptime)
        countersLock.unlock()
    }
    /// PROBE: how long the last ones took, the newest last.
    private var probeTimes: [String: [Int]] = [:]
    private func timed<Value>(_ name: String, _ body: () -> Value) -> Value {
        let start = ProcessInfo.processInfo.systemUptime
        note(name + "Begins")
        let value = body()
        let ms = Int((ProcessInfo.processInfo.systemUptime - start) * 1000)
        note(name + "Ends")
        countersLock.lock()
        probeTimes[name] = Array(((probeTimes[name] ?? []) + [ms]).suffix(12))
        countersLock.unlock()
        return value
    }
    var probeState: String {
        countersLock.lock()
        defer { countersLock.unlock() }
        let now = ProcessInfo.processInfo.systemUptime
        return probe.sorted { $0.key < $1.key }
            .map { "\($0.key)=\($0.value.count)@-\(Int((now - $0.value.at) * 1000))ms" }.joined(separator: " ")
            + " ms: \(probeTimes.sorted { $0.key < $1.key }.map { "\($0.key)\($0.value)" }.joined(separator: " "))"
    }
    private var renders = 0
    private var swaps = 0

    init(surface: GLSurface) {
        self.surface = surface
        super.init()
        renderQueue.setSpecific(key: VideoLayer.renderQueueKey, value: true)
        isAsynchronous = false
        needsDisplayOnBoundsChange = false
        colorspace = VideoLayer.contentColorSpace
    }

    /// What libmpv's frames are encoded in. libmpv writes gamma-encoded BT.709
    /// values (sRGB primaries). Without a colorspace, Core Animation takes a float
    /// buffer as linear light and encodes it a second time, so 128 grey shows as
    /// 188 and the picture looks washed out. Naming sRGB also color-matches the
    /// frame to a wide-gamut display instead of stretching it to that gamut.
    static let contentColorSpace = CGColorSpace(name: CGColorSpace.sRGB)

    /// Core Animation's copy for presentation. It shares the surface and never draws.
    override init(layer: Any) {
        guard let original = layer as? VideoLayer else { fatalError("init(layer:) needs a VideoLayer") }
        surface = original.surface
        super.init(layer: layer)
    }

    required init?(coder: NSCoder) { fatalError("Use init(surface:)") }

    /// Frames drawn and presented, also those that a hidden layer does not keep,
    /// counted here, and the swaps the session says
    /// reached libmpv, as `okp_session_render_report_swap` returned last; read
    /// from any thread. Each presented frame reports one swap, so the two match.
    var counts: (renders: Int, swaps: Int) {
        countersLock.lock()
        defer { countersLock.unlock() }
        return (renders, swaps)
    }

    func verificationFrame(width: Int, height: Int) -> VideoEvidence? {
        renderQueue.sync {
            guard let session else { return nil }
            return surface.verificationFrame(session: session, width: GLsizei(width), height: GLsizei(height))
        }
    }

    /// Create the session's render context on the render queue. `session` must
    /// stay alive until `detach()` has returned.
    func attach(session: OpaquePointer) {
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        renderQueue.async { [self] in
            var error = [CChar](repeating: 0, count: 1024)
            let created = surface.withCurrentContext {
                okp_session_render_create(session, videoLayerUpdate, ctx, &error, numericCast(error.count))
            }
            if created {
                self.session = session
                render = { okp_session_render(session, $0, $1) }
            } else {
                reportError("Could not create the video renderer: \(String(cString: error))", transient: false)
            }
        }
    }

    /// Destroy the render context and wait until it is gone. After this, libmpv
    /// never calls the update callback again and nothing more is drawn.
    func detach() {
        renderQueue.sync {
            guard let session else { return }
            surface.withCurrentContext { okp_session_render_destroy(session) }
            self.session = nil
            render = nil
        }
    }

    /// Draw with `render` in the place of a session, for a check without one.
    func attach(render: @escaping (GLint, GLint) -> Bool) {
        renderQueue.sync { self.render = render }
    }

    /// From libmpv's update callback, on one of its threads.
    fileprivate func updateRequested() {
        if pacer.with({ $0.updateRequested() }) {
            renderQueue.async { [self] in serveUpdate() }
        }
    }

    /// From a display-link tick that returned `.draw`.
    func scheduleDraw() {
        renderQueue.async { [self] in drawFrame() }
    }

    /// Ask libmpv's render context to service any pending VOCTRL (such as an async
    /// screenshot taken while paused) on the render queue.
    func renderForScreenshot() {
        updateRequested()
    }

    private func serveUpdate() {
        pacer.with { $0.updateStarted() }
        guard let session else { return }
        let due = surface.withCurrentContext { okp_session_render_update(session) }
        if pacer.with({ $0.updateFinished(frameDue: due) }) { startLink?() }
    }

    /// Wipe the frame that the layer holds, and keep it empty until `reveal`. `wiped` runs on the main queue.
    func conceal(_ wiped: @escaping () -> Void) {
        renderQueue.async { [self] in
            concealed = true
            revealed = nil
            self.wiped = wiped
            tries = 3
            wipe()
        }
    }

    private func wipe() {
        (drawing, wiping, cleared) = (true, true, false)
        note("wipeDisplay")
        display()
        CATransaction.flush()
        (drawing, wiping) = (false, false)
        guard cleared, let wiped else { drawAgain(); return }
        self.wiped = nil
        DispatchQueue.main.async(execute: wiped)
    }

    /// Core Animation drew nothing, as with a layer that has no size or a view that is hidden. A film that
    /// is to be shown asks with every tick, for as long as that takes. AppKit stops the ticks of a view
    /// that is hidden or in no window.
    private func drawAgain() {
        guard revealed != nil || tries > 0 else { return }
        if revealed == nil { tries -= 1 }
        if pacer.with({ $0.redrawRequested() }) { startLink?() }
    }

    /// Draw the frame that libmpv shows now. `drawn` runs on the main queue once a frame is in the
    /// layer: after this draw, or after a later one when the layer has no size yet or a draw fails.
    func reveal(_ drawn: @escaping () -> Void) {
        renderQueue.async { [self] in
            concealed = false
            wiped = nil
            revealed = drawn
            note("reveal")
            present()
        }
    }

    private func drawFrame() {
        defer { pacer.with { $0.drawFinished() } }
        if wiped != nil { wipe() }
        present()
    }

    private func present() {
        guard render != nil else { return }
        drawing = true
        drewFrame = false
        renderFailed = false
        note(concealed ? "concealedDisplay" : revealed != nil ? "revealDisplay" : "shownDisplay")
        timed("display") { display() }
        timed("flush") { CATransaction.flush() }
        drawing = false
        if renderFailed { reportError("Video rendering failed", transient: true) }
        guard drewFrame else {
            if revealed != nil { drawAgain() }
            return
        }
        if let revealed {
            self.revealed = nil
            DispatchQueue.main.async(execute: revealed)
        }
        // libmpv times the next frame by this, so it hears of a frame that was wiped as well.
        let reported = session.map { session in surface.withCurrentContext { okp_session_render_report_swap(session) } }
        countersLock.lock()
        renders += 1
        if let reported { swaps = Int(reported) }
        countersLock.unlock()
    }

    private func reportError(_ message: String, transient: Bool) {
        guard !errorReported else { return }
        errorReported = true
        DispatchQueue.main.async { [weak self] in self?.onError?(message, transient) }
    }

    override func copyCGLPixelFormat(forDisplayMask mask: UInt32) -> CGLPixelFormatObj {
        // Core Animation releases what it is given.
        CGLRetainPixelFormat(surface.pixelFormat)
    }

    override func copyCGLContext(forPixelFormat pf: CGLPixelFormatObj) -> CGLContextObj {
        // Core Animation hands the context back through `releaseCGLContext`.
        surface.noteContextUse { $0.copies += 1 }
        return CGLRetainContext(surface.context)
    }

    override func releaseCGLContext(_ c: CGLContextObj) {
        surface.noteContextUse { $0.releases += 1 }
        // The default implementation releases the context.
        super.releaseCGLContext(c)
    }

    override func canDraw(inCGLContext ctx: CGLContextObj, pixelFormat pf: CGLPixelFormatObj,
                          forLayerTime t: CFTimeInterval, displayTime ts: UnsafePointer<CVTimeStamp>?) -> Bool {
        // Only the render queue draws. A display Core Animation or AppKit starts on
        // another thread keeps the last frame.
        DispatchQueue.getSpecific(key: VideoLayer.renderQueueKey) == true && drawing
    }

    override func draw(inCGLContext ctx: CGLContextObj, pixelFormat pf: CGLPixelFormatObj,
                       forLayerTime t: CFTimeInterval, displayTime ts: UnsafePointer<CVTimeStamp>?) {
        surface.noteContextUse { _ = $0.drawnInto.insert(ctx) }
        // Core Animation sets the viewport to the layer's size in pixels.
        var viewport = [GLint](repeating: 0, count: 4)
        glGetIntegerv(GLenum(GL_VIEWPORT), &viewport)
        note(viewport[2] > 0 && viewport[3] > 0 ? "draw" : "drawNoSize")
        if !wiping, let render, viewport[2] > 0, viewport[3] > 0 {
            if timed("mpvRender", { render(viewport[2], viewport[3]) }) {
                drewFrame = true
            } else {
                renderFailed = true
            }
        }
        if concealed {
            glDisable(GLenum(GL_SCISSOR_TEST))
            glClearColor(0, 0, 0, 0)
            glClear(GLbitfield(GL_COLOR_BUFFER_BIT))
            cleared = true
        }
        // The default implementation flushes the context.
        super.draw(inCGLContext: ctx, pixelFormat: pf, forLayerTime: t, displayTime: ts)
    }
}

/// libmpv's render update callback. It runs on a libmpv thread and only schedules
/// work on the render queue.
private func videoLayerUpdate(_ ctx: UnsafeMutableRawPointer?) {
    guard let ctx else { return }
    Unmanaged<VideoLayer>.fromOpaque(ctx).takeUnretainedValue().updateRequested()
}

/// The thread whose run loop drives the video's display link.
///
/// libmpv counts a frame as dropped when the swap of its predecessor comes after
/// the frame's end time, so at 59.94 fps a tick that waits more than about 30 ms
/// costs a frame. On the main run loop every busy stretch of the main thread
/// delayed the ticks: Media information › Statistics reads libmpv synchronously
/// twice a second, and each read waits for libmpv's core thread (#1000). Here
/// nothing but the link and the blocks `perform` posts runs on the loop, and the
/// link and its pausing are touched only on this thread, in the order posted.
final class DisplayLinkThread {
    private let runLoop: CFRunLoop
    /// The link, once `attach` has run; read and changed only on this thread.
    private var link: CADisplayLink?

    init() {
        var loop: CFRunLoop?
        let ready = DispatchSemaphore(value: 0)
        let thread = Thread {
            loop = CFRunLoopGetCurrent()
            // A port keeps the run loop running before the link is added.
            RunLoop.current.add(NSMachPort(), forMode: .default)
            ready.signal()
            CFRunLoopRun()
        }
        thread.name = "uk.oklabs.ok-player.display-link"
        thread.qualityOfService = .userInteractive
        thread.start()
        ready.wait()
        runLoop = loop!
    }

    /// Run `body` on the link thread after every block posted before it.
    func perform(_ body: @escaping () -> Void) {
        CFRunLoopPerformBlock(runLoop, CFRunLoopMode.defaultMode.rawValue, body)
        CFRunLoopWakeUp(runLoop)
    }

    /// Add a paused link to this thread's run loop.
    func attach(_ newLink: CADisplayLink) {
        newLink.isPaused = true
        perform { [self] in
            link = newLink
            newLink.add(to: .current, forMode: .default)
        }
    }

    /// Let the link tick again; from any thread.
    func resume() {
        perform { [self] in link?.isPaused = false }
    }

    /// Invalidate the link and end the thread.
    func stop() {
        perform { [self] in
            link?.invalidate()
            link = nil
            CFRunLoopStop(CFRunLoopGetCurrent())
        }
    }
}

/// The display link's target, called on `DisplayLinkThread`. The link retains it;
/// it only holds the layer weakly.
private final class FrameLinkTarget: NSObject {
    weak var layer: VideoLayer?

    init(layer: VideoLayer) {
        self.layer = layer
    }

    @objc func fire(_ link: CADisplayLink) {
        guard let layer else { link.isPaused = true; return }
        switch layer.pacer.with({ $0.tick() }) {
        case .draw: layer.scheduleDraw()
        case .wait: break
        case .pauseLink: link.isPaused = true
        }
    }
}

extension SessionSnapshot {
    /// Whether the video surface shows this source's frames. While a source
    /// opens, the layer still holds the last frame of the one before it.
    var presentsVideoFrame: Bool {
        source != nil && video != nil && presented && status != .ended && status != .opening
    }

    /// Whether the layer is seen. One that shows this same source goes on through the next round of
    /// Repeat. One that is hidden waits for the first frame.
    func showsVideoLayer(shownNow: Bool) -> Bool {
        if presentsVideoFrame { return true }
        return shownNow && pictureKept && source != nil && [.opening, .playing, .paused].contains(status)
    }
}

/// The video surface: a layer-hosting view over a `VideoLayer`, with the display
/// link that paces its drawing.
final class VideoView: NSView {
    let videoLayer: VideoLayer
    /// A primary-button release on the video, with AppKit's click count.
    var onClick: ((Int) -> Void)?
    /// The layer can retain a presented frame after libmpv stops producing
    /// frames. Hide it when there is no video, leaving the view available for
    /// layout and keyboard focus.
    var hasVideo = false {
        didSet {
            guard hasVideo != oldValue else { reconcileVideoVisibility(); return }
            frameIsDrawn = false
            isWiped = false
            reveals += 1
            reconcileVideoVisibility()
            guard !tornDown else { return }
            guard hasVideo else {
                videoLayer.conceal { [weak self, turn = reveals] in
                    guard let self, turn == reveals else { return }
                    isWiped = true
                    reconcileVideoVisibility()
                }
                return
            }
            // What the layer holds is from before. It is shown once this source is drawn into it.
            videoLayer.reveal { [weak self, turn = reveals] in
                guard let self, turn == reveals else { return }
                frameIsDrawn = true
                reconcileVideoVisibility()
            }
        }
    }
    private var frameIsDrawn = false
    /// Nothing is in the layer, so it can be taken out of the picture as a whole.
    private var isWiped = true
    var showsFrame: Bool { hasVideo && frameIsDrawn }
    /// The layer can be seen. It is also there, but transparent, while it is drawn for the first time or wiped.
    var isSeen: Bool { !videoLayer.isHidden && videoLayer.opacity > 0.5 }
    /// PROBE: `OKP_PROBE_OPACITY=0.002` lets the window server take the frames of a layer that nobody sees.
    private static let unseen = ProcessInfo.processInfo.environment["OKP_PROBE_OPACITY"].flatMap(Float.init) ?? 0
    /// Counts the changes of `hasVideo`. Only the last `reveal` shows the layer.
    private var reveals = 0
    var hidesInactiveVideo = true {
        didSet { reconcileVideoVisibility() }
    }

    /// The layer hosts the last GL frame even after playback has stopped.
    /// Reconcile it after AppKit reveals a previously hidden ancestor.
    func reconcileVideoVisibility() {
        let seen = !hidesInactiveVideo || showsFrame
        // Core Animation need not draw a hidden layer, so one that is to be drawn or wiped is only
        // transparent. At once: a fade would show the old frame for its length.
        let hidden = !seen && !hasVideo && isWiped
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        if videoLayer.opacity != (seen ? 1 : Self.unseen) { videoLayer.opacity = seen ? 1 : Self.unseen }
        if videoLayer.isHidden != hidden { videoLayer.isHidden = hidden }
        CATransaction.commit()
    }

    override func viewDidUnhide() {
        super.viewDidUnhide()
        reconcileVideoVisibility()
        redraw() // what could not be drawn before
    }
    private let linkThread = DisplayLinkThread()
    private var linkAttached = false
    private var tornDown = false

    init(surface: GLSurface) {
        videoLayer = VideoLayer(surface: surface)
        super.init(frame: .zero)
        videoLayer.isHidden = true
        videoLayer.opacity = 0
        // Layer-hosting: the layer is set before `wantsLayer`, and AppKit never
        // asks it to draw.
        layer = videoLayer
        wantsLayer = true
        videoLayer.startLink = { [linkThread] in linkThread.resume() }
    }

    required init?(coder: NSCoder) { fatalError("Use init(surface:)") }

    deinit {
        linkThread.stop()
    }

    // Key presses go on to the window, whose shortcut table handles Space and the
    // other single keys.
    override var acceptsFirstResponder: Bool { true }

    // The browser sits behind the GL surface. A dormant renderer keeps its
    // geometry and keyboard focus but must not cover the browser's buttons.
    override func hitTest(_ point: NSPoint) -> NSView? {
        hasVideo ? super.hitTest(point) : nil
    }

    /// Whether a press on the video may move the window now (#1012). The window
    /// controller answers: never in fullscreen or the Mini-Player, which moves
    /// itself.
    var canDragWindow: () -> Bool = { false }
    /// A drag cancels any pending double-click, even in fullscreen.
    var onWindowDragBegan: (() -> Void)?
    private var drag: WindowDrag?

    // Taking the press keeps the drags and the release coming back to this view.
    override func mouseDown(with event: NSEvent) {
        drag = nil
        guard let window else { return }
        drag = WindowDrag(start: WindowDrag.screenPoint(of: event, in: window), frame: window.frame)
    }

    override func mouseDragged(with event: NSEvent) {
        guard var current = drag, let window else { return }
        current.move(window: window, to: WindowDrag.screenPoint(of: event, in: window), allowed: canDragWindow()) {
            onWindowDragBegan?()
        }
        drag = current
    }

    override func mouseUp(with event: NSEvent) {
        let moved = drag?.moved ?? false
        drag = nil
        if !moved { onClick?(event.clickCount) }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        guard let window, !tornDown else { return }
        videoLayer.contentsScale = window.backingScaleFactor
        guard !linkAttached else { return }
        linkAttached = true
        linkThread.attach(displayLink(target: FrameLinkTarget(layer: videoLayer),
                                      selector: #selector(FrameLinkTarget.fire(_:))))
        linkThread.resume() // for what was asked before there was a link; without work it pauses again
        redraw()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        videoLayer.contentsScale = window?.backingScaleFactor ?? 1
        redraw()
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        redraw()
    }

    /// Draw the current frame again on the next tick, if there is video or an old frame to be wiped.
    func redraw() {
        guard hasVideo || !isWiped, !tornDown else { return }
        if videoLayer.pacer.with({ $0.redrawRequested() }) {
            linkThread.resume()
        }
    }

    /// Nudge libmpv's render context and schedule a redraw so async screenshots complete promptly even while paused.
    func renderForScreenshot() {
        guard hasVideo, !tornDown else { return }
        videoLayer.renderForScreenshot()
        redraw()
    }

    /// Stop the display link and destroy the render context. Call it before the
    /// session is freed.
    func shutdown() {
        tornDown = true
        linkThread.stop()
        videoLayer.detach()
    }
}
