import AppKit

/// The status states over the video and the toast, wired to the session. After
/// each drained batch, and after the shell opens a source, it asks the session for
/// the status surface (`query`) and shows it; it toasts the batch's notices and the
/// errors no card shows. The session decides when playback is waiting or failed.
final class StatusLayer {
    let overlay = StatusOverlay()
    let toastView = ToastView()
    let toast: Toast
    /// The session's status surface; `nil` without a session.
    var query: (() -> StatusSurface?)?
    /// Retry: open the card's source again.
    var onRetry: ((MediaSource) -> Void)?
    /// Open another: let the user choose a source.
    var onOpenAnother: (() -> Void)?
    var onCancelUrlOpen: ((UInt64) -> Void)?
    /// "Sign in to YouTube" on a card YouTube's bot wall left: sign in, then retry `source`.
    var onSignInToYouTube: ((MediaSource) -> Void)?
    /// Copy details: put the card's detail on the pasteboard.
    var copyFailureDetails = true
    var copy: (String) -> Void = { text in
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
    /// Called with every toast line that shows.
    var onToast: ((String) -> Void)?
    /// Called when the user clicks a saved-screenshot toast's Finder reveal link.
    var onRevealSavedScreenshot: ((String) -> Void)?

    private(set) var surface = StatusSurface.clear
    private(set) var shellFailure: String?
    /// Whether the next accepted open clears `shellFailure`.
    private(set) var shellFailureClearsOnOpen = false
    /// A notice of the start that has not been up for its full time.
    private var startNotice: String?
    private var elapsedTimer: Timer?
    private var bufferingTimer: Timer?
    var display: StatusDisplay { overlay.display }

    init(timer: HideTimer = MainQueueHideTimer()) {
        toast = Toast(timer: timer)
        toast.onChange = { [weak self] text in
            if let text { self?.onToast?(text) } else { self?.startNotice = nil }
        }
        toast.onContentChange = { [weak self] content in
            self?.toastView.showContent(self?.display.allowsToast == true ? content : nil)
        }
        toastView.onReveal = { [weak self] path in self?.onRevealSavedScreenshot?(path) }
        overlay.onAction = { [weak self] action, card in self?.perform(action, card) }
        // The session can advance before its next event batch refreshes the card.
        overlay.isCurrentFailure = { [weak self] card in self?.query?() == .failed(card: card) }
        overlay.onCancelUrlOpen = { [weak self] requestId in self?.onCancelUrlOpen?(requestId) }
    }

    deinit {
        elapsedTimer?.invalidate()
        bufferingTimer?.invalidate()
    }

    /// Put the overlay above the playback surface and the toast above everything, near
    /// the top of the window under the title bar.
    func install(in root: NSView, below strip: NSView? = nil, above playback: NSView, belowNavigation tabs: NSView? = nil) {
        overlay.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(overlay, positioned: .above, relativeTo: playback)
        toastView.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(toastView)
        NSLayoutConstraint.activate([
            overlay.topAnchor.constraint(equalTo: strip?.bottomAnchor ?? root.topAnchor),
            overlay.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            overlay.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            overlay.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            toastView.topAnchor.constraint(equalTo: tabs?.bottomAnchor ?? strip?.bottomAnchor ?? root.safeAreaLayoutGuide.topAnchor, constant: 8),
            toastView.centerXAnchor.constraint(equalTo: root.centerXAnchor),
            toastView.leadingAnchor.constraint(greaterThanOrEqualTo: root.leadingAnchor, constant: 16),
        ])
    }

    /// The session reported a batch.
    func sessionChanged(_ batch: EventBatch) {
        if bufferingTimer != nil, case .snapshotChanged(let changes)? = batch.events.first,
           changes.contains(where: { if case .source = $0 { return true }; return false }) {
            cancelBufferingDelay()
        }
        refresh()
        for text in StatusRules.toasts(in: batch) { toast.show(text) }
    }

    /// Ask the session for the surface again and show it.
    func refresh() {
        refresh(afterBufferingDelay: false)
    }

    private func refresh(afterBufferingDelay: Bool) {
        if let current = query?() {
            surface = current
        } else {
            // An unavailable session cannot confirm an old wait. Keep recovery
            // actions on an existing failure card until a real reply replaces it.
            if case .failed = surface { return }
            surface = .clear
        }
        // A fast seek should never flash a spinner. Keep an existing loading
        // panel up through the first refill, and never defer a clear or a failure.
        if case .buffering = surface, display.isClear, !afterBufferingDelay {
            guard bufferingTimer == nil else { return }
            let timer = Timer(fire: Date(timeIntervalSinceNow: 0.18), interval: 0, repeats: false) { [weak self] timer in
                guard let self, self.bufferingTimer === timer else { return }
                // A seek can finish without another batch reaching AppKit yet.
                self.refresh(afterBufferingDelay: true)
            }
            bufferingTimer = timer
            RunLoop.main.add(timer, forMode: .common)
            return
        }
        showStatus(StatusRules.display(surface, shellFailure: shellFailure))
    }

    private func cancelBufferingDelay() {
        bufferingTimer?.invalidate()
        bufferingTimer = nil
    }

    private func showStatus(_ next: StatusDisplay) {
        cancelBufferingDelay()
        if !next.allowsToast { interruptToast() }
        overlay.show(next)
        resumeStartNotice()
        if case .urlOpening = next {
            if elapsedTimer == nil {
                let timer = Timer(timeInterval: 1, repeats: true) { [weak self] _ in
                    self?.refresh()
                }
                elapsedTimer = timer
                RunLoop.main.add(timer, forMode: .common)
            }
        } else {
            elapsedTimer?.invalidate()
            elapsedTimer = nil
        }
    }

    /// The shell itself failed. A failure that `clearsOnOpen` (a frame that did not
    /// render, after which later frames may) stays until the next accepted open.
    /// Any other (no renderer, no session, the engine quit) stays for good: nothing
    /// replaces it, since nothing can be retried. Returns whether the card shows
    /// `message`.
    @discardableResult
    func showShellFailure(_ message: String, clearsOnOpen: Bool = false) -> Bool {
        if shellFailure != nil, !shellFailureClearsOnOpen { return false }
        shellFailure = message
        shellFailureClearsOnOpen = clearsOnOpen
        showStatus(StatusRules.display(surface, shellFailure: message))
        return true
    }

    /// The shell asked the session to open a source and got `result`. A rejection
    /// shows as a toast; any other answer clears a shell failure that the next open
    /// clears, so the session's surface for the new source shows.
    func opened(_ result: DispatchResult) {
        if case .rejected(_, let message) = result {
            refresh()
            toast.show(message)
        } else {
            cancelBufferingDelay()
            interruptToast()
            if shellFailureClearsOnOpen {
                shellFailure = nil
                shellFailureClearsOnOpen = false
            }
            refresh()
            resumeStartNotice()
        }
    }

    /// Show what the viewer has to know about this start. The file that the player was
    /// started with opens right after it and takes toasts away; this one comes back.
    func show(startNotice text: String) {
        toast.show(text)
        startNotice = text
    }

    private func interruptToast() {
        let kept = startNotice
        toast.dismiss()
        startNotice = kept
    }

    private func resumeStartNotice() {
        guard let startNotice, toast.text == nil, display.allowsToast else { return }
        toast.show(startNotice)
    }

    /// Show a short notice. The one way for any part of the shell to toast.
    func show(toast text: String, thumbnail: NSImage? = nil, dwell: TimeInterval = Toast.dwell) {
        toast.show(text, thumbnail: thumbnail, dwell: dwell)
    }

    /// Show an interactive saved-screenshot toast with a mini-thumbnail and clickable Finder reveal path.
    func showSavedScreenshotToast(path: String, displayPath: String, thumbnail: NSImage?) {
        toast.showSavedScreenshot(path: path, displayPath: displayPath, thumbnail: thumbnail)
    }

    /// Show an interactive saved-video toast with a clickable Finder reveal path.
    func showSavedVideoToast(path: String, displayPath: String) {
        toast.showSavedVideo(path: path, displayPath: displayPath)
    }

    private func perform(_ action: FailureAction, _ card: FailureCard) {
        switch action {
        case .retry: onRetry?(card.source)
        case .openAnother: onOpenAnother?()
        case .signInToYoutube: onSignInToYouTube?(card.source)
        case .copyDetails:
            if copyFailureDetails {
                copy(card.detail)
                overlay.button(for: .copyDetails)?.title = "Copied"
            }
        }
    }
}
