import AppKit
import UniformTypeIdentifiers

extension FeedbackReport.Metadata {
    static func current(info: [String: Any], updates: ZipUpdateView) -> Self {
        #if arch(arm64)
        let architecture = "aarch64"
        #else
        let architecture = "x86_64"
        #endif
        let signedZip = updates.canConfigure && info["OKPPackageKind"] as? String == "ZIP preview"
            && info["OKPUpdateSigningMode"] as? String == "self-signed"
        return Self(version: info["CFBundleShortVersionString"] as? String ?? "unknown",
                    build: info["CFBundleVersion"] as? String ?? "unknown",
                    source: info["OKPSourceSHA"] as? String ?? "unknown",
                    os: "macOS", osVersion: ProcessInfo.processInfo.operatingSystemVersionString,
                    arch: architecture, channel: signedZip ? updates.preferences.channel.rawValue : "preview")
    }
}

private func markFeedbackSeen(_ items: [FeedbackProgress], service: any FeedbackService) {
    guard items.contains(where: { $0.state == .available }) else { return }
    DispatchQueue.global(qos: .utility).async { try? service.releasesSeen(items) }
}

@MainActor
extension PlayerApp {
    private var canShowFeedbackNotice: Bool {
        !closing && !shuttingDown && !smoke && verification == nil &&
        NSApp.isActive && window?.isKeyWindow == true && window?.attachedSheet == nil &&
        client?.store.privateSession == false && statusLayer.display.allowsToast &&
        statusLayer.toast.text == nil
    }

    func checkFeedbackReleases() {
        guard canShowFeedbackNotice else { return }
        let generation = feedbackGeneration
        let service = FeedbackClient(directory: SessionConfig.forApp().configDir)
        DispatchQueue.global(qos: .utility).async { [weak self] in
            guard let items = try? service.releaseNotices(), !items.isEmpty else { return }
            DispatchQueue.main.async {
                guard let self, self.canShowFeedbackNotice, self.feedbackGeneration == generation else { return }
                self.statusLayer.show(toast: "A fix is ready to test. Open Send Feedback → My Feedback.")
                markFeedbackSeen(items, service: service)
            }
        }
    }

    func showFeedback() {
        guard let window, window.attachedSheet == nil else { return }
        let port: UInt16
        let directory: String
        if verification?.scenarioID == "feedback-dialog" {
            guard let test = verification?.httpFixture, test.host == "127.0.0.1",
                  let rawPort = test.port, let loopbackPort = UInt16(exactly: rawPort), loopbackPort > 0,
                  let profile = verification?.profile else { return }
            port = loopbackPort
            directory = profile.path
        } else {
            port = 0
            directory = SessionConfig.forApp().configDir
        }
        let client = FeedbackClient(directory: directory, testPort: port)
        do {
            let panel = FeedbackPanel(app: self, client: client, form: try client.form())
            feedbackGeneration &+= 1
            feedback = panel
            window.beginSheet(panel.window) { [weak self] _ in self?.feedback = nil }
            panel.window.makeFirstResponder(panel.descriptionView)
            markFeedbackSeen(panel.history, service: client)
        } catch {
            let alert = NSAlert()
            alert.messageText = "Feedback is unavailable"
            alert.informativeText = error.localizedDescription
            alert.beginSheetModal(for: window)
        }
    }

    func feedbackScreenshot() -> (png: Data, omittedVideo: Bool)? {
        guard let window, let root = window.contentView else { return nil }
        root.layoutSubtreeIfNeeded()
        let bounds = root.bounds
        guard bounds.width > 0, bounds.height > 0 else { return nil }
        let scale = min(2, sqrt(1_500_000 / (bounds.width * bounds.height)))
        var frame: CGImage?
        let status = client?.store.snapshot.status
        let visibleVideo = video.flatMap { view in
            view.window === window && !view.isHiddenOrHasHiddenAncestor && !view.videoLayer.isHidden
                && view.alphaValue > 0 && !view.visibleRect.isEmpty ? view : nil
        }
        if let visibleVideo, status == .playing || status == .paused {
            let width = Int((visibleVideo.bounds.width * scale).rounded())
            let height = Int((visibleVideo.bounds.height * scale).rounded())
            if width > 0, height > 0 {
                frame = visibleVideo.videoLayer.verificationFrame(width: width, height: height)?.image
            }
        }
        // A separate video surface can be unavailable during a transition. Keep
        // the player UI, and disclose the missing plane before the user sends it.
        if let image = windowComposite(root: root, video: video, frame: frame, scale: scale),
           let png = FeedbackImage.png(image) {
            return (png, visibleVideo != nil && frame == nil)
        }

        // Capture only this content view. Never enumerate windows or use a desktop screenshot.
        guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil,
                                            pixelsWide: max(1, Int((bounds.width * scale).rounded())),
                                            pixelsHigh: max(1, Int((bounds.height * scale).rounded())),
                                            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else { return nil }
        bitmap.size = bounds.size
        root.effectiveAppearance.performAsCurrentDrawingAppearance { root.cacheDisplay(in: bounds, to: bitmap) }
        guard let image = bitmap.cgImage, let png = FeedbackImage.png(image) else { return nil }
        return (png, visibleVideo != nil)
    }
}

@MainActor
private final class FeedbackActionButton: NSButton {
    private let onClick: () -> Void

    init(title: String, accessibilityLabel: String, onClick: @escaping () -> Void) {
        self.onClick = onClick
        super.init(frame: .zero)
        self.title = title
        self.bezelStyle = .rounded
        self.controlSize = .small
        self.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        self.setAccessibilityLabel(accessibilityLabel)
        self.target = self
        self.action = #selector(trigger)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    @objc private func trigger() {
        onClick()
    }
}

@MainActor
final class FeedbackPanel: NSObject, NSWindowDelegate {
    let window = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 540, height: 460),
                         styleMask: [.titled], backing: .buffered, defer: false)
    let descriptionView = FeedbackDescriptionView()
    let captureButton = NSButton(title: "Capture Player Window", target: nil, action: nil)
    let videoButton = NSButton(title: "Attach private video…", target: nil, action: nil)
    private(set) var video: FeedbackVideo?
    let sendButton = NSButton(title: "Send", target: nil, action: nil)
    private(set) var screenshots: [Data] = []
    private var selected = 0
    private var replaceOnPaste = false
    var screenshot: Data? { screenshots.isEmpty ? nil : screenshots[selected] }
    let nextScreenshot = NSButton(title: "", target: nil, action: nil)
    let addCapture = NSButton(title: "Add", target: nil, action: nil)
    private(set) var issue: FeedbackIssue?
    private(set) var history: [FeedbackProgress]

    private static let changedMessage = "Feedback status changed. Refresh before answering."

    private let reportKind = NSPopUpButton(frame: .zero, pullsDown: false)
    private let name = NSTextField()
    private let includeDiagnostics = NSButton(checkboxWithTitle: "Include private diagnostics", target: nil, action: nil)
    private let remove = NSButton(title: "Remove Screenshot", target: nil, action: nil)
    private let thumbnail = NSImageView()
    private let attachmentSize = NSTextField(labelWithString: "")
    private let status = NSTextField(wrappingLabelWithString: "")
    private let historySection = NSStackView()
    private let historyList = NSStackView()
    private let discard = NSButton(title: "Discard Saved Report", target: nil, action: nil)
    private let cancel = NSButton(title: "Close", target: nil, action: nil)
    private var sending = false
    private var closed = false
    private var inFlight: [UInt64: UInt64] = [:]
    private var nextOp: UInt64 = 1
    private var token: String?
    private let service: any FeedbackService
    private unowned let app: PlayerApp
    private let metadata: FeedbackReport.Metadata
    private let diagnostics: FeedbackReport.Diagnostics

    convenience init(app: PlayerApp, client: FeedbackClient, form: FeedbackForm) {
        self.init(app: app, service: client, form: form)
    }

    init(app: PlayerApp, service: any FeedbackService, form: FeedbackForm) {
        self.app = app
        self.service = service
        self.history = form.history
        token = form.draft?.token
        metadata = form.draft?.report.meta ?? .current(
            info: Bundle.main.infoDictionary ?? [:], updates: app.settings.updates.view)
        let playback = app.client?.store.snapshot.status ?? .idle
        let size = app.window.contentView?.bounds.size ?? .zero
        diagnostics = form.draft?.report.diagnostics ?? .init(
            playback: playback == .opening ? "loading" : playback.rawValue,
            fullscreen: app.window.styleMask.contains(.fullScreen),
            width: Int(size.width), height: Int(size.height))
        super.init()

        window.title = "Send Feedback"
        window.appearance = app.window.effectiveAppearance
        window.delegate = self
        let root = PalettePanel(fill: SettingsStyle.canvas, border: .clear, radius: 0)
        window.contentView = root
        let heading = PlayerSheet.heading(NSTextField(labelWithString: window.title),
                                          symbol: "bubble.left.and.bubble.right", in: window)
        window.backgroundColor = SettingsStyle.canvas

        let scroll = NSScrollView()
        scroll.borderType = .noBorder
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.documentView = descriptionView
        descriptionView.isRichText = false
        descriptionView.toolTip = "Paste text or attach a screenshot with ⌘V."
        descriptionView.attach = { [weak self] png in
            guard let self, !self.sending, self.issue == nil else { return }
            guard let png else {
                self.status.stringValue = "Could not attach that image. Paste one PNG, JPEG or screenshot."
                return
            }
            guard self.attach(png, replacing: self.replaceOnPaste) else { return }
            self.status.stringValue = "Pasted screenshot attached. Review it before sending."
        }
        descriptionView.drawsBackground = false
        descriptionView.textContainerInset = NSSize(width: 0, height: 3)
        descriptionView.setAccessibilityLabel("Description")
        descriptionView.font = .systemFont(ofSize: NSFont.systemFontSize)
        descriptionView.isVerticallyResizable = true
        descriptionView.autoresizingMask = [.width]
        descriptionView.frame.size = NSSize(width: 490, height: 112)
        descriptionView.textContainer?.widthTracksTextView = true
        window.initialFirstResponder = descriptionView

        reportKind.addItems(withTitles: ["Bug report", "Feature request"])
        reportKind.setAccessibilityLabel("Feedback type")
        name.bezelStyle = .roundedBezel
        name.placeholderString = "Name or GitHub (optional)"
        name.setAccessibilityLabel("Name or GitHub (optional)")
        includeDiagnostics.state = form.draft.map { $0.report.diagnostics == nil ? .off : .on } ?? .on
        descriptionView.string = form.draft?.report.text ?? ""
        name.stringValue = form.draft?.report.reporterName ?? form.reporterName
        reportKind.selectItem(at: form.draft?.report.kind == .feature ? 1 : 0)

        thumbnail.imageScaling = .scaleProportionallyDown
        thumbnail.wantsLayer = true
        thumbnail.layer?.cornerRadius = 6
        thumbnail.layer?.masksToBounds = true
        thumbnail.setAccessibilityLabel("Attached screenshot")
        thumbnail.widthAnchor.constraint(equalToConstant: 96).isActive = true
        thumbnail.heightAnchor.constraint(equalToConstant: 54).isActive = true
        attachmentSize.font = .systemFont(ofSize: 12, weight: .medium)
        attachmentSize.textColor = .secondaryLabelColor
        if let report = form.draft?.report {
            screenshots = [report.screenshot].compactMap { $0 } + (report.extraScreenshots ?? [])
        }
        nextScreenshot.toolTip = "Review next screenshot"
        nextScreenshot.setAccessibilityLabel("Next screenshot")
        addCapture.toolTip = "Add another player capture, or paste an image with ⌘V"
        addCapture.setAccessibilityLabel("Add another player capture")
        video = form.draft?.report.video
        updateVideoButton()
        updatePreview()
        captureButton.image = NSImage(systemSymbolName: "camera", accessibilityDescription: nil)
        captureButton.imagePosition = .imageLeading
        remove.image = NSImage(systemSymbolName: "trash", accessibilityDescription: nil)
        remove.imagePosition = .imageOnly
        remove.toolTip = remove.title
        remove.setAccessibilityLabel(remove.title)
        let attachments = horizontal([thumbnail, nextScreenshot, attachmentSize, NSView(),
                                      captureButton, addCapture, remove])
        let editor = SettingsStyle.group()
        SettingsStyle.column([scroll, SettingsStyle.divider(), attachments], in: editor, inset: 12, spacing: 9)

        let privacy = NSTextField(wrappingLabelWithString: form.privacy)
        privacy.font = .systemFont(ofSize: 12)
        privacy.textColor = .secondaryLabelColor
        privacy.setContentCompressionResistancePriority(.required, for: .vertical)
        status.stringValue = form.draft?.message ?? ""
        if screenshots.count > FeedbackImage.maximumCount ||
            screenshots.contains(where: { FeedbackImage.preview($0) == nil }) {
            status.stringValue = "Cannot preview the saved screenshots. Copy your text before discarding this draft."
            sendButton.isEnabled = false
            captureButton.isEnabled = false
            addCapture.isEnabled = false
            remove.isEnabled = false
            descriptionView.attach = nil
            videoButton.isEnabled = false
        }
        status.font = .systemFont(ofSize: 12, weight: .medium)
        status.textColor = .secondaryLabelColor
        discard.hasDestructiveAction = true
        discard.isHidden = token == nil
        sendButton.title = token == nil ? "Send" : "Retry"
        cancel.keyEquivalent = "\u{1b}"
        sendButton.bezelStyle = .rounded
        sendButton.keyEquivalent = "\r"
        let historyDivider = SettingsStyle.divider()
        let historyTitle = NSTextField(labelWithString: "My Feedback")
        historyTitle.font = .systemFont(ofSize: 12, weight: .semibold)
        historyList.orientation = .vertical
        historyList.alignment = .leading
        historyList.spacing = 6
        historySection.orientation = .vertical
        historySection.alignment = .leading
        historySection.spacing = 6
        historySection.addArrangedSubview(historyDivider)
        historySection.addArrangedSubview(historyTitle)
        historySection.addArrangedSubview(historyList)

        let header = horizontal([heading, NSView(), reportKind])
        let buttons = horizontal([discard, NSView(), cancel, sendButton])
        let privateAttachments = horizontal([includeDiagnostics, NSView(), videoButton])
        let body = NSStackView(views: [header, editor, name, privateAttachments, privacy, status, historySection])
        body.orientation = .vertical
        body.alignment = .leading
        body.spacing = 12
        body.setCustomSpacing(5, after: privateAttachments)
        body.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(body)
        buttons.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(buttons)
        let separator = NSBox()
        separator.boxType = .separator
        separator.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(separator)
        NSLayoutConstraint.activate([
            body.topAnchor.constraint(equalTo: root.topAnchor, constant: 18),
            body.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            body.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            body.bottomAnchor.constraint(equalTo: separator.topAnchor, constant: -10),
            header.widthAnchor.constraint(equalTo: body.widthAnchor),
            buttons.leadingAnchor.constraint(equalTo: body.leadingAnchor),
            buttons.trailingAnchor.constraint(equalTo: body.trailingAnchor),
            buttons.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -14),
            separator.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            separator.bottomAnchor.constraint(equalTo: buttons.topAnchor, constant: -12),
            editor.widthAnchor.constraint(equalTo: body.widthAnchor),
            scroll.heightAnchor.constraint(greaterThanOrEqualToConstant: 64),
            name.widthAnchor.constraint(equalTo: body.widthAnchor),
            privateAttachments.widthAnchor.constraint(equalTo: body.widthAnchor),
            privacy.widthAnchor.constraint(equalTo: body.widthAnchor),
            status.widthAnchor.constraint(equalTo: body.widthAnchor),
            historySection.widthAnchor.constraint(equalTo: body.widthAnchor),
            historyDivider.widthAnchor.constraint(equalTo: historySection.widthAnchor),
            historyList.widthAnchor.constraint(equalTo: historySection.widthAnchor),
        ])
        for (button, action) in [
            (videoButton, #selector(toggleVideo)),
            (nextScreenshot, #selector(showNextScreenshot)), (addCapture, #selector(captureAdditional)),
            (captureButton, #selector(capture)), (remove, #selector(removeScreenshot)),
            (cancel, #selector(close)), (discard, #selector(discardDraft)), (sendButton, #selector(send)),
        ] {
            button.target = self
            button.action = action
        }
        rebuildHistory()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool { !sending }

    func windowWillClose(_ notification: Notification) {
        closed = true
        inFlight.removeAll()
    }

    static func formatProgress(_ item: FeedbackProgress) -> String {
        switch item.state {
        case .received:
            return "#\(item.issueNumber) · Received"
        case .inProgress:
            return "#\(item.issueNumber) · In progress"
        case .available:
            return item.version.map { "#\(item.issueNumber) · Available in \($0)" }
                ?? "#\(item.issueNumber) · Available"
        case .verified:
            return item.version.map { "#\(item.issueNumber) · Verified in \($0)" }
                ?? "#\(item.issueNumber) · Verified"
        case .returned:
            return item.version.map { "#\(item.issueNumber) · Returned for \($0)" }
                ?? "#\(item.issueNumber) · Returned"
        }
    }

    private func rebuildHistory() {
        for view in historyList.arrangedSubviews {
            historyList.removeArrangedSubview(view)
            view.removeFromSuperview()
        }
        historySection.isHidden = history.isEmpty
        for item in history {
            let issue = item.issueNumber
            let isBusy = inFlight[issue] != nil
            let summary = NSTextField(labelWithString: Self.formatProgress(item))
            summary.font = .systemFont(ofSize: 12)
            summary.lineBreakMode = .byTruncatingTail
            summary.setContentHuggingPriority(.defaultLow, for: .horizontal)

            let refreshButton = FeedbackActionButton(title: "Refresh",
                                                     accessibilityLabel: "Refresh #\(issue)") { [weak self] in
                self?.startRefresh(issue: issue)
            }
            refreshButton.isEnabled = !isBusy

            var rowViews: [NSView] = [summary, refreshButton]
            if item.state == .available {
                let yesButton = FeedbackActionButton(title: "Yes, fixed",
                                                     accessibilityLabel: "Yes, fixed #\(issue)") { [weak self] in
                    self?.startAnswer(shown: item, fixed: true)
                }
                yesButton.isEnabled = !isBusy
                let noButton = FeedbackActionButton(title: "Still broken",
                                                    accessibilityLabel: "Still broken #\(issue)") { [weak self] in
                    self?.startAnswer(shown: item, fixed: false)
                }
                noButton.isEnabled = !isBusy
                rowViews.append(contentsOf: [yesButton, noButton])
            }
            let removeButton = FeedbackActionButton(title: "Remove",
                                                    accessibilityLabel: "Remove #\(issue)") { [weak self] in
                self?.forgetReceipt(issue: issue)
            }
            rowViews.append(removeButton)

            let row = horizontal(rowViews)
            historyList.addArrangedSubview(row)
            row.widthAnchor.constraint(equalTo: historyList.widthAnchor).isActive = true
        }
    }

    private func beginHistoryRequest(issue: UInt64) -> UInt64? {
        guard !closed, inFlight[issue] == nil, history.contains(where: { $0.issueNumber == issue }) else {
            return nil
        }
        let opId = nextOp
        nextOp = nextOp &+ 1
        if nextOp == 0 { nextOp = 1 }
        inFlight[issue] = opId
        return opId
    }

    private func startRefresh(issue: UInt64) {
        guard let opId = beginHistoryRequest(issue: issue) else { return }
        status.stringValue = "Refreshing #\(issue)…"
        rebuildHistory()
        let service = self.service
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try service.refresh(issue: issue) }
            DispatchQueue.main.async {
                self?.finishHistoryRequest(issue: issue, opId: opId, result: result)
            }
        }
    }

    private func startAnswer(shown: FeedbackProgress, fixed: Bool) {
        let issue = shown.issueNumber
        guard let opId = beginHistoryRequest(issue: issue) else { return }
        status.stringValue = "Sending response for #\(issue)…"
        rebuildHistory()
        let service = self.service
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try service.answer(shown, fixed: fixed) }
            DispatchQueue.main.async {
                self?.finishHistoryRequest(issue: issue, opId: opId, result: result)
            }
        }
    }

    private func finishHistoryRequest(issue: UInt64, opId: UInt64, result: Result<FeedbackProgress, Error>) {
        guard !closed, inFlight[issue] == opId else { return }
        inFlight.removeValue(forKey: issue)
        guard let index = history.firstIndex(where: { $0.issueNumber == issue }) else { return }
        switch result {
        case .success(let updated):
            let current = history[index]
            if updated.revision < current.revision || (updated.revision == current.revision && updated != current) {
                status.stringValue = Self.changedMessage
            } else {
                history[index] = updated
                markFeedbackSeen([updated], service: service)
                status.stringValue = "Updated: \(Self.formatProgress(updated))"
            }
        case .failure(let error):
            status.stringValue = error.localizedDescription
        }
        rebuildHistory()
    }

    private func forgetReceipt(issue: UInt64) {
        do {
            try service.forget(issue: issue)
            let before = history.count
            history.removeAll { $0.issueNumber == issue }
            inFlight.removeValue(forKey: issue)
            if history.count != before {
                status.stringValue = "Removed #\(issue) from this device."
                rebuildHistory()
            }
        } catch {
            status.stringValue = error.localizedDescription
        }
    }

    private func horizontal(_ views: [NSView]) -> NSStackView {
        let stack = NSStackView(views: views)
        stack.orientation = .horizontal
        stack.alignment = .centerY
        stack.spacing = 8
        return stack
    }

    private func updatePreview() {
        replaceOnPaste = false
        thumbnail.image = screenshot.flatMap(FeedbackImage.preview)
        thumbnail.isHidden = screenshots.isEmpty
        attachmentSize.isHidden = screenshots.isEmpty
        attachmentSize.stringValue = screenshot.map {
            ByteCountFormatter.string(fromByteCount: Int64($0.count), countStyle: .file)
        } ?? ""
        nextScreenshot.isHidden = screenshots.count < 2
        nextScreenshot.title = "\(selected + 1) / \(screenshots.count) ›"
        captureButton.title = screenshots.isEmpty ? "Capture Player Window" : "Retake"
        captureButton.toolTip = screenshots.isEmpty ? "Capture Player Window" : "Replace the displayed screenshot"
        addCapture.isHidden = screenshots.isEmpty || screenshots.count >= FeedbackImage.maximumCount
        remove.isHidden = screenshots.isEmpty
    }

    private func updateVideoButton() {
        if let video {
            let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: video.size), countStyle: .file)
            videoButton.title = "Remove video · \(video.kind.uppercased()) · \(size)"
            videoButton.toolTip = "Remove the private video from this report and its saved draft"
        } else {
            videoButton.title = "Attach private video…"
            videoButton.toolTip = "One MP4, MOV or WebM recording up to 90 MB"
        }
        videoButton.setAccessibilityLabel(videoButton.title)
    }

    @objc private func toggleVideo() {
        guard !sending, issue == nil else { return }
        if video != nil {
            changeVideo(nil)
            return
        }
        let picker = NSOpenPanel()
        picker.title = "Attach a private video (up to 90 MB)"
        picker.allowedContentTypes = ["mp4", "mov", "webm"].compactMap { UTType(filenameExtension: $0) }
        picker.allowsMultipleSelection = false
        picker.canChooseDirectories = false
        picker.resolvesAliases = false
        picker.beginSheetModal(for: window) { [weak self] response in
            guard response == .OK, let url = picker.url else { return }
            self?.changeVideo(url)
        }
    }

    func changeVideo(_ url: URL?) {
        guard !closed, !sending, issue == nil, sendButton.isEnabled else { return }
        let previous = token
        let service = self.service
        sending = true
        setControls(enabled: false)
        status.stringValue = url == nil ? "Removing private video…" : "Checking private video…"
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let change = FeedbackVideoChange.perform(service: service, url: url, token: previous)
            DispatchQueue.main.async { [weak self] in self?.finishVideoChange(change) }
        }
    }

    private func finishVideoChange(_ change: FeedbackVideoChange) {
        guard !closed else { return }
        sending = false
        setControls(enabled: true)
        switch change {
        case .attached(let item):
            video = item
            status.stringValue = "Private video attached. A local copy is kept while delivery is pending."
        case .removed(let updated):
            video = nil
            token = updated
            status.stringValue = "Video removed from the draft. Your original is unchanged."
        case .failed(let message):
            status.stringValue = message
            return
        }
        updateVideoButton()
    }

    @objc private func showNextScreenshot() {
        guard !screenshots.isEmpty else { return }
        selected = (selected + 1) % screenshots.count
        updatePreview()
    }

    private func attach(_ png: Data, replacing: Bool) -> Bool {
        guard FeedbackImage.preview(png) != nil else {
            status.stringValue = "Cannot preview this PNG. Try a smaller screenshot."
            return false
        }
        if replacing && !screenshots.isEmpty {
            screenshots[selected] = png
        } else if screenshots.count < FeedbackImage.maximumCount {
            screenshots.append(png)
            selected = screenshots.count - 1
        } else {
            status.stringValue = "Up to four screenshots. Remove one before adding another."
            return false
        }
        updatePreview()
        return true
    }

    @objc private func capture() { captureWindow(replacing: !screenshots.isEmpty) }
    @objc private func captureAdditional() { captureWindow(replacing: false) }

    private func captureWindow(replacing: Bool) {
        guard let capture = app.feedbackScreenshot() else {
            replaceOnPaste = replacing
            status.stringValue = replacing
                ? "Cannot retake. Paste with ⌘V to replace the displayed screenshot."
                : "Could not capture the player. Paste a screenshot in Description with ⌘V."
            window.makeFirstResponder(descriptionView)
            return
        }
        guard attach(capture.png, replacing: replacing) else { return }
        replaceOnPaste = capture.omittedVideo
        status.stringValue = capture.omittedVideo
            ? "Player controls attached without video. Paste a screenshot with ⌘V to replace it."
            : "Player window screenshot attached."
        if capture.omittedVideo { window.makeFirstResponder(descriptionView) }
    }

    @objc private func removeScreenshot() {
        guard !screenshots.isEmpty else { return }
        screenshots.remove(at: selected)
        selected = max(0, min(selected, screenshots.count - 1))
        updatePreview()
        status.stringValue = "Screenshot removed."
    }

    @objc private func close() {
        guard !sending else { return }
        closed = true
        inFlight.removeAll()
        app.window.endSheet(window)
    }

    @objc private func discardDraft() {
        guard let token else { return }
        do {
            try service.discard(token)
            close()
        } catch {
            status.stringValue = error.localizedDescription
        }
    }

    @objc private func send() {
        guard !sending else { return }
        if let issue {
            NSWorkspace.shared.open(issue.issueUrl)
            return
        }
        let report = FeedbackReport(text: descriptionView.string,
                                    kind: reportKind.indexOfSelectedItem == 1 ? .feature : .bug,
                                    reporterName: name.stringValue, meta: metadata,
                                    diagnostics: includeDiagnostics.state == .on ? diagnostics : nil,
                                    screenshot: screenshots.first,
                                    extraScreenshots: screenshots.count > 1 ? Array(screenshots.dropFirst()) : nil,
                                    video: video)
        let service = self.service
        let previous = token
        sending = true
        setControls(enabled: false)
        status.stringValue = "Sending…"
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try service.submit(report, token: previous) }
            DispatchQueue.main.async {
                self?.finished(result)
            }
        }
    }

    private func finished(_ result: Result<FeedbackIssue, Error>) {
        sending = false
        cancel.isEnabled = true
        sendButton.isEnabled = true
        switch result {
        case .success(let issue):
            self.issue = issue
            status.stringValue = "Feedback sent. Issue #\(issue.issueNumber)."
            discard.isHidden = true
            sendButton.title = "Open Issue"
            sendButton.keyEquivalent = ""
            if let warning = issue.historyWarning {
                status.stringValue += " " + warning
            }
            do {
                history = try service.form().history
                rebuildHistory()
            } catch {
                // The submission succeeded. Keep the link and the last known history.
                status.stringValue += " Could not refresh My Feedback. Reopen Feedback to try again."
            }
        case .failure(let error):
            if let saved = (error as? FeedbackClient.Failure)?.retryToken {
                token = saved
            }
            setControls(enabled: true)
            discard.isHidden = token == nil
            sendButton.title = token == nil ? "Send" : "Retry"
            status.stringValue = error.localizedDescription
        }
    }

    private func setControls(enabled: Bool) {
        descriptionView.isEditable = enabled
        let controls: [NSControl] = [reportKind, name, includeDiagnostics, captureButton, addCapture,
                                     nextScreenshot, remove, videoButton, discard, cancel, sendButton]
        for control in controls { control.isEnabled = enabled }
    }
}
