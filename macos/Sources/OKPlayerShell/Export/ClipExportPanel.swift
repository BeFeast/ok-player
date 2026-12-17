import AppKit
import UniformTypeIdentifiers

/// Native modal sheet for File > Export clip/GIF…
///
/// Eligibility, timecode parsing, duration limits, suggested output naming, FFmpeg
/// execution, process-group cancellation, partial cleanup, and actual-duration
/// verification all run in the shared Rust session (`Query.clipExport`,
/// `Command.clipExport`). This panel presents state, runs `NSSavePanel`, and
/// displays progress, completion, cancellation, and errors.
@MainActor
final class ClipExportPanel: NSObject, NSWindowDelegate, NSTextFieldDelegate {
    let window = NSPanel(
        contentRect: NSRect(x: 0, y: 0, width: 532, height: 340),
        styleMask: [.titled],
        backing: .buffered,
        defer: false
    )
    let subtitleLabel = NSTextField(labelWithString: "")
    let ruler = ClipRangeRuler()
    private let rulerHint = NSTextField(labelWithString: "Drag to select · Drag A or B to trim · Drag the middle to move")
    let startField = NSTextField()
    let endField = NSTextField()
    let editor = ClipExportEditor()
    let startStep = NSSegmentedControl(labels: ["−1f", "+1f"], trackingMode: .momentary, target: nil, action: nil)
    let endStep = NSSegmentedControl(labels: ["−1f", "+1f"], trackingMode: .momentary, target: nil, action: nil)
    private let frameHint = NSTextField(labelWithString: "")
    private let initialGeneration: UInt64?
    private var comparisonJob: UInt64?
    let useAbLoopButton = NSButton(title: "Use A–B Loop", target: nil, action: nil)
    let formatControl = NSSegmentedControl(labels: ["Video Clip (MP4)", "Animated GIF"],
                                           trackingMode: .selectOne, target: nil, action: nil)
    let audioRow = NSStackView()
    let audioControl = NSSegmentedControl(labels: ["Original audio", "Muted"],
                                          trackingMode: .selectOne, target: nil, action: nil)
    private let audioHintLabel = NSTextField(labelWithString: "First track in file")
    let rangeHintLabel = NSTextField(wrappingLabelWithString: "")

    let bannerContainer = PalettePanel(
        fill: PaletteRole.danger.color.withAlphaComponent(0.10),
        border: NSColor.clear,
        radius: 7
    )
    let bannerIcon = NSImageView()
    let bannerTitleLabel = NSTextField(wrappingLabelWithString: "")
    let bannerDetailLabel = NSTextField(wrappingLabelWithString: "")

    let progressContainer = NSView()
    let progressBar = NSProgressIndicator()
    let progressLabel = NSTextField(labelWithString: "")
    let revealButton = NSButton(title: "Reveal in Finder", target: nil, action: nil)

    let closeButton = NSButton(title: "Close", target: nil, action: nil)
    let cancelExportButton = NSButton(title: "Cancel Export", target: nil, action: nil)
    let exportButton: AccentButton

    /// Injectable save picker hook for unit tests and hosted verification.
    var chooseDestination: ((String, ClipExportFormat, @escaping (URL?) -> Void) -> Void)?
    /// Injectable reveal hook so tests can observe reveal without launching Finder.
    var revealFile: ((URL) -> Void)?
    /// Negative control hook used only by hosted verification.
    var ignoreStreamGuardForVerification = false {
        didSet {
            if oldValue != ignoreStreamGuardForVerification {
                apply(currentView)
            }
        }
    }

    private let queryView: (String?, String?, ClipExportFormat?) -> ClipExportView?
    private let dispatchAction: (ClipExportAction) -> ClipExportActionResult
    private let onDismiss: () -> Void
    private weak var hostWindow: NSWindow?
    private(set) var currentView: ClipExportView
    private var selectedFormat: ClipExportFormat
    private var lastSubmittedError: String?

    init(
        initialView: ClipExportView,
        hostWindow: NSWindow? = nil,
        queryView: @escaping (String?, String?, ClipExportFormat?) -> ClipExportView?,
        dispatchAction: @escaping (ClipExportAction) -> ClipExportActionResult,
        onDismiss: @escaping () -> Void = {}
    ) {
        self.initialGeneration = initialView.sourceGeneration
        self.currentView = initialView
        self.selectedFormat = initialView.format
        self.hostWindow = hostWindow
        self.queryView = queryView
        self.dispatchAction = dispatchAction
        self.onDismiss = onDismiss
        self.exportButton = AccentButton(label: "Export…", target: nil, action: nil)
        super.init()
        buildUI()
        startField.stringValue = initialView.defaultStartLabel
        endField.stringValue = initialView.defaultEndLabel
        apply(initialView)
    }

    var bannerText: String? {
        bannerContainer.isHidden ? nil : bannerTitleLabel.stringValue
    }

    var bannerDetailText: String? {
        (bannerContainer.isHidden || bannerDetailLabel.isHidden) ? nil : bannerDetailLabel.stringValue
    }

    func present(on parent: NSWindow, completion: @escaping () -> Void = {}) {
        hostWindow = parent
        window.appearance = parent.effectiveAppearance
        parent.beginSheet(window) { _ in completion() }
        if currentView.sourceEligible {
            window.makeFirstResponder(startField)
        }
    }

    func refreshFromSession() {
        let start = startField.stringValue
        let end = endField.stringValue
        let updated = queryView(start, end, selectedFormat) ?? currentView
        apply(updated)
    }

    /// Build a configured native `NSSavePanel` matching the active Rust suggestion and format.
    static func makeSavePanel(suggestedFilename: String, format: ClipExportFormat) -> NSSavePanel {
        let panel = NSSavePanel()
        panel.title = "Export Clip"
        panel.prompt = "Export"
        panel.nameFieldStringValue = suggestedFilename
        panel.canCreateDirectories = true
        panel.isExtensionHidden = false
        switch format {
        case .videoClip:
            panel.allowedContentTypes = [.mpeg4Movie]
        case .animatedGif:
            panel.allowedContentTypes = [.gif]
        }
        return panel
    }

    @discardableResult
    func beginExportFlow() -> Bool {
        lastSubmittedError = nil
        refreshFromSession()
        guard currentView.rangeReady,
              let start = currentView.evaluatedStartSeconds,
              let end = currentView.evaluatedEndSeconds else {
            return false
        }
        let suggested = currentView.suggestedFilename
        let format = selectedFormat
        let audio: ClipExportAudio? = format == .videoClip
            ? (audioControl.selectedSegment == 1 ? .muted : .original)
            : nil
        let edits = format == .videoClip ? editor.edits : nil
        let generation = currentView.sourceGeneration
        guard !sourceChanged, edits == nil || (generation != nil && editor.ready) else { return false }
        let startWithURL: (URL?) -> Void = { [weak self] url in
            guard let self, let url, url.isFileURL else { return }
            if let edits, let generation, let audio {
                self.submit(.render(sourceGeneration: generation, startSeconds: start, endSeconds: end,
                                    edits: edits, output: .file(destination: url.path, audio: audio)))
            } else if let generation {
                self.submit(.startForSource(sourceGeneration: generation, startSeconds: start, endSeconds: end,
                                            format: format, destination: url.path, audio: audio ?? .muted))
            } else {
                self.startExport(startSeconds: start, endSeconds: end, format: format, destination: url.path, audio: audio)
            }
        }
        if let chooseDestination {
            chooseDestination(suggested, format, startWithURL)
            return true
        }
        let savePanel = Self.makeSavePanel(suggestedFilename: suggested, format: format)
        savePanel.beginSheetModal(for: window) { response in
            startWithURL(response == .OK ? savePanel.url : nil)
        }
        return true
    }

    @discardableResult
    func startExport(
        startSeconds: Double, endSeconds: Double, format: ClipExportFormat,
        destination: String, audio: ClipExportAudio? = nil
    ) -> ClipExportActionResult {
        lastSubmittedError = nil
        let action: ClipExportAction
        if let audio {
            action = .startWithAudio(startSeconds: startSeconds, endSeconds: endSeconds,
                                     format: format, destination: destination, audio: audio)
        } else {
            action = .start(startSeconds: startSeconds, endSeconds: endSeconds,
                            format: format, destination: destination)
        }
        return submit(action)
    }

    @discardableResult
    private func submit(_ action: ClipExportAction) -> ClipExportActionResult {
        lastSubmittedError = nil
        comparisonJob = nil
        let result = dispatchAction(action)
        if case .previewStarted(let job) = result { comparisonJob = job }
        if case .rejected(let reason) = result {
            lastSubmittedError = reason
        }
        refreshFromSession()
        return result
    }

    @discardableResult
    func cancelExport() -> ClipExportActionResult {
        let result = dispatchAction(.cancel)
        refreshFromSession()
        return result
    }

    func closeSheet() {
        if currentView.job.state.isActive {
            _ = dispatchAction(.cancel)
            refreshFromSession()
            return
        }
        if currentView.job.state != .idle {
            _ = dispatchAction(.dismiss)
        }
        dismissWindow()
        onDismiss()
    }

    private var sourceChanged: Bool {
        initialGeneration != nil && currentView.sourceGeneration != initialGeneration
    }

    @objc private func compareClicked() {
        refreshFromSession()
        guard !sourceChanged, selectedFormat == .videoClip, currentView.rangeReady,
              let generation = currentView.sourceGeneration, let edits = editor.edits, editor.ready,
              let start = currentView.evaluatedStartSeconds, let end = currentView.evaluatedEndSeconds else { return }
        submit(.render(sourceGeneration: generation, startSeconds: start, endSeconds: end,
                       edits: edits, output: .preview))
    }

    @objc private func stepClicked(_ sender: NSSegmentedControl) {
        guard sender.selectedSegment >= 0 else { return }
        stepBoundary(start: sender === startStep, forward: sender.selectedSegment == 1)
    }

    @discardableResult
    func stepBoundary(start: Bool, forward: Bool) -> Bool {
        guard !sourceChanged, !currentView.job.state.isActive, let steps = currentView.frameSteps else { return false }
        let target = start
            ? (forward ? steps.nextStart : steps.previousStart)
            : (forward ? steps.nextEnd : steps.previousEnd)
        guard let target else { return false }
        (start ? startField : endField).stringValue = target
        comparisonJob = nil
        lastSubmittedError = nil
        refreshFromSession()
        return true
    }

    func selectRange(_ start: Double, _ end: Double) {
        guard !sourceChanged, !currentView.job.state.isActive else { return }
        let a = String(format: "%.6f", start)
        let b = String(format: "%.6f", end)
        guard let view = queryView(a, b, selectedFormat) else { return }
        if !view.job.state.isActive, view.sourceGeneration == currentView.sourceGeneration {
            startField.stringValue = view.evaluatedStartLabel ?? a
            endField.stringValue = view.evaluatedEndLabel ?? b
            comparisonJob = nil
            lastSubmittedError = nil
        }
        apply(view)
    }

    func applyAbLoopRange() {
        comparisonJob = nil
        guard let a = currentView.abLoopStart, let b = currentView.abLoopEnd else { return }
        if let refreshed = queryView(nil, nil, selectedFormat) {
            startField.stringValue = refreshed.defaultStartLabel
            endField.stringValue = refreshed.defaultEndLabel
            lastSubmittedError = nil
            apply(refreshed)
        } else {
            startField.stringValue = String(format: "%.6f", a)
            endField.stringValue = String(format: "%.6f", b)
            refreshFromSession()
        }
    }

    func selectFormat(_ format: ClipExportFormat) {
        comparisonJob = nil
        selectedFormat = format
        formatControl.selectedSegment = format == .videoClip ? 0 : 1
        lastSubmittedError = nil
        refreshFromSession()
    }

    private func dismissWindow() {
        if let hostWindow, hostWindow.attachedSheet === window {
            hostWindow.endSheet(window)
        } else {
            window.orderOut(nil)
        }
    }

    func controlTextDidChange(_ obj: Notification) {
        comparisonJob = nil
        lastSubmittedError = nil
        refreshFromSession()
    }

    @objc private func formatChanged() {
        selectFormat(formatControl.selectedSegment == 1 ? .animatedGif : .videoClip)
    }

    @objc private func audioChanged() {
        lastSubmittedError = nil
        apply(currentView)
    }

    @objc private func useAbLoopClicked() {
        applyAbLoopRange()
    }

    @objc private func exportClicked() {
        _ = beginExportFlow()
    }

    @objc private func cancelExportClicked() {
        _ = cancelExport()
    }

    @objc private func closeClicked() {
        closeSheet()
    }

    @objc private func revealClicked() {
        guard let path = currentView.job.destination else { return }
        let url = URL(fileURLWithPath: path)
        if let revealFile {
            revealFile(url)
        } else {
            NSWorkspace.shared.activateFileViewerSelecting([url])
        }
    }

    private func apply(_ view: ClipExportView) {
        currentView = view
        let effectiveEligible = view.sourceEligible || ignoreStreamGuardForVerification
        let activeJob = view.job.state.isActive

        let title = view.sourceTitle ?? "No media"
        if let duration = view.sourceDuration, let total = Int(exactly: duration.rounded(.down)), total > 0 {
            let minutes = total / 60
            let seconds = total % 60
            subtitleLabel.stringValue = String(format: "%@ · %02d:%02d", title, minutes, seconds)
        } else {
            subtitleLabel.stringValue = title
        }

        subtitleLabel.toolTip = subtitleLabel.stringValue
        let controlsEnabled = effectiveEligible && !activeJob && !sourceChanged
        ruler.update(view, editable: controlsEnabled)
        rulerHint.isHidden = ruler.isHidden || !controlsEnabled
        let steps = view.frameSteps
        ruler.onStep = steps == nil ? nil : { [weak self] start, forward in
            self?.stepBoundary(start: start, forward: forward) ?? false
        }
        frameHint.isHidden = steps == nil
        frameHint.stringValue = steps.map { String(format: "±1 frame at %.3f fps · Nominal rate for variable frame rate video", $0.fps) } ?? ""
        startStep.isHidden = steps == nil
        endStep.isHidden = steps == nil
        startStep.setEnabled(controlsEnabled && steps?.previousStart != nil, forSegment: 0)
        startStep.setEnabled(controlsEnabled && steps?.nextStart != nil, forSegment: 1)
        endStep.setEnabled(controlsEnabled && steps?.previousEnd != nil, forSegment: 0)
        endStep.setEnabled(controlsEnabled && steps?.nextEnd != nil, forSegment: 1)
        let video = selectedFormat == .videoClip
        editor.stack.isHidden = !video || view.sourceGeneration == nil || !effectiveEligible
        editor.apply(enabled: controlsEnabled && video, rangeReady: view.rangeReady)
        let previewMatches = !sourceChanged && video && comparisonJob != nil && comparisonJob == view.job.jobId
        editor.showComparison(previewMatches ? view.previewPath : nil)
        cancelExportButton.title = activeJob && view.job.destination == nil ? "Cancel Preview" : "Cancel Export"
        startField.isEnabled = controlsEnabled
        endField.isEnabled = controlsEnabled
        formatControl.isEnabled = controlsEnabled
        audioRow.isHidden = selectedFormat != .videoClip
        audioControl.isEnabled = controlsEnabled && selectedFormat == .videoClip
        audioHintLabel.isHidden = audioControl.selectedSegment == 1
        useAbLoopButton.isHidden = !(effectiveEligible && view.abLoopStart != nil && view.abLoopEnd != nil)
        useAbLoopButton.isEnabled = controlsEnabled

        if let durLabel = view.requestedDurationLabel, effectiveEligible {
            rangeHintLabel.stringValue = "Clip duration: \(durLabel) · \(view.suggestedFilename)"
            rangeHintLabel.textColor = .secondaryLabelColor
        } else if effectiveEligible {
            rangeHintLabel.stringValue = view.rangeReason
            rangeHintLabel.textColor = PaletteRole.danger.color
        } else {
            rangeHintLabel.stringValue = ""
        }

        // Progress area
        progressContainer.isHidden = !activeJob
        if activeJob {
            progressLabel.stringValue = view.job.statusLabel
            if let fraction = view.job.progressFraction {
                progressBar.isIndeterminate = false
                progressBar.doubleValue = fraction * 100.0
            } else {
                progressBar.isIndeterminate = true
                progressBar.startAnimation(nil)
            }
        } else {
            progressBar.stopAnimation(nil)
        }

        // Banner area
        revealButton.isHidden = true
        if !effectiveEligible, let reason = view.sourceReason {
            configureBanner(
                kind: .danger,
                symbol: "exclamationmark.triangle.fill",
                title: "Clip export unavailable",
                detail: reason
            )
        } else if sourceChanged && !activeJob {
            configureBanner(kind: .warning, symbol: "exclamationmark.triangle.fill",
                            title: "Media changed", detail: "Reopen Export Clip to use the new source.")
        } else if let submittedError = lastSubmittedError {
            configureBanner(
                kind: .danger,
                symbol: "exclamationmark.circle.fill",
                title: "Could not start export",
                detail: submittedError
            )
        } else {
            switch view.job.state {
            case .idle, .running, .cancelling:
                bannerContainer.isHidden = true
            case .completed where view.previewPath != nil:
                bannerContainer.isHidden = true
            case .completed:
                let detail = view.job.detailMessage ?? ""
                configureBanner(
                    kind: .accent,
                    symbol: "checkmark.circle.fill",
                    title: view.job.statusLabel,
                    detail: detail
                )
                revealButton.isHidden = view.job.destination == nil
            case .cancelled:
                configureBanner(
                    kind: .warning,
                    symbol: "xmark.circle.fill",
                    title: view.job.statusLabel,
                    detail: view.job.detailMessage ?? ""
                )
            case .failed:
                configureBanner(
                    kind: .danger,
                    symbol: "exclamationmark.circle.fill",
                    title: view.job.statusLabel,
                    detail: view.job.detailMessage ?? "Export failed."
                )
            }
        }

        cancelExportButton.isHidden = !activeJob
        cancelExportButton.isEnabled = view.job.canCancel
        exportButton.isHidden = activeJob
        exportButton.isEnabled = ignoreStreamGuardForVerification
            ? !activeJob
            : (view.rangeReady && controlsEnabled && (!video || editor.ready))
        exportButton.alphaValue = exportButton.isEnabled ? 1.0 : 0.45
        closeButton.isEnabled = !activeJob

        relayoutSheetHeight()
    }

    private enum BannerKind { case danger, warning, accent }

    private func configureBanner(kind: BannerKind, symbol: String, title: String, detail: String) {
        let tint: NSColor = switch kind {
        case .danger: PaletteRole.danger.color
        case .warning: PaletteRole.warning.color
        case .accent: PaletteRole.accent.color
        }
        bannerContainer.fill = tint.withAlphaComponent(0.11)
        bannerContainer.border = tint.withAlphaComponent(0.35)
        bannerIcon.image = NSImage(systemSymbolName: symbol, accessibilityDescription: title)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 13, weight: .semibold))
        bannerIcon.contentTintColor = tint
        bannerTitleLabel.stringValue = title
        bannerTitleLabel.textColor = .labelColor
        bannerDetailLabel.stringValue = detail
        bannerDetailLabel.isHidden = detail.isEmpty
        bannerDetailLabel.textColor = .secondaryLabelColor
        bannerContainer.isHidden = false
    }

    private func relayoutSheetHeight() {
        guard let content = window.contentView else { return }
        content.layoutSubtreeIfNeeded()
        let fitting = content.fittingSize
        let targetHeight = max(210, ceil(fitting.height))
        if abs(content.frame.height - targetHeight) > 1 {
            window.setContentSize(NSSize(width: content.frame.width, height: targetHeight))
        }
    }

    private func buildUI() {
        window.title = "Export Clip"
        window.delegate = self
        if let hostWindow {
            window.appearance = hostWindow.effectiveAppearance
        }
        window.isReleasedWhenClosed = false

        let root = PalettePanel(fill: SettingsStyle.canvas, border: .clear, radius: 0)
        window.contentView = root

        let titleLabel = NSTextField(labelWithString: "Export Clip")
        let header = PlayerSheet.heading(titleLabel, symbol: "scissors", in: window)
        window.backgroundColor = SettingsStyle.canvas

        subtitleLabel.font = .systemFont(ofSize: 12)
        subtitleLabel.textColor = .secondaryLabelColor
        subtitleLabel.lineBreakMode = .byTruncatingMiddle

        // Range row
        let startHeading = NSTextField(labelWithString: "A · Start")
        startStep.target = self
        startStep.action = #selector(stepClicked(_:))
        startStep.controlSize = .small
        startStep.setAccessibilityLabel("Step clip start by one frame")
        startHeading.font = .systemFont(ofSize: 12, weight: .medium)
        startHeading.textColor = .secondaryLabelColor

        startField.font = NSFont.monospacedDigitSystemFont(ofSize: 15, weight: .medium)
        startField.alignment = .center
        startField.bezelStyle = .roundedBezel
        startField.usesSingleLineMode = true
        startField.controlSize = .large
        startField.placeholderString = "00:00"
        startField.delegate = self
        startField.setAccessibilityLabel("Clip start time")

        let startCol = NSStackView(views: [NSStackView(views: [startHeading, startStep]), startField])
        startCol.orientation = .vertical
        startCol.alignment = .leading
        startCol.spacing = 4

        let endHeading = NSTextField(labelWithString: "B · End")
        endStep.target = self
        endStep.action = #selector(stepClicked(_:))
        endStep.controlSize = .small
        endStep.setAccessibilityLabel("Step clip end by one frame")
        endHeading.font = .systemFont(ofSize: 12, weight: .medium)
        endHeading.textColor = .secondaryLabelColor

        endField.font = NSFont.monospacedDigitSystemFont(ofSize: 15, weight: .medium)
        endField.alignment = .center
        endField.bezelStyle = .roundedBezel
        endField.usesSingleLineMode = true
        endField.controlSize = .large
        endField.placeholderString = "00:10"
        endField.delegate = self
        endField.setAccessibilityLabel("Clip end time")

        let endCol = NSStackView(views: [NSStackView(views: [endHeading, endStep]), endField])
        endCol.orientation = .vertical
        endCol.alignment = .leading
        endCol.spacing = 4

        useAbLoopButton.bezelStyle = .rounded
        useAbLoopButton.target = self
        useAbLoopButton.action = #selector(useAbLoopClicked)

        let rangeRow = NSStackView(views: [startCol, endCol, useAbLoopButton])
        rangeRow.orientation = .horizontal
        rangeRow.distribution = .fill
        rangeRow.alignment = .bottom
        rangeRow.spacing = 12
        useAbLoopButton.setContentHuggingPriority(.required, for: .horizontal)
        frameHint.font = .systemFont(ofSize: 11)
        frameHint.textColor = .secondaryLabelColor
        ruler.onChange = { [weak self] a, b in self?.selectRange(a, b) }
        rulerHint.font = .systemFont(ofSize: 11)
        rulerHint.textColor = .secondaryLabelColor
        let selection = SettingsStyle.form([ruler, rulerHint, rangeRow, frameHint], spacing: 8)

        editor.compare.target = self
        editor.compare.action = #selector(compareClicked)
        editor.onChange = { [weak self] in
            guard let self else { return }
            self.lastSubmittedError = nil
            self.comparisonJob = nil
            self.apply(self.currentView)
        }

        // Format row
        let formatHeading = NSTextField(labelWithString: "Format")
        formatHeading.font = .systemFont(ofSize: 12, weight: .medium)
        formatHeading.textColor = .secondaryLabelColor

        formatControl.selectedSegment = selectedFormat == .animatedGif ? 1 : 0
        formatControl.target = self
        formatControl.action = #selector(formatChanged)
        formatControl.setAccessibilityLabel("Export format")

        let formatRow = SettingsStyle.row([formatHeading], control: formatControl)

        let audioHeading = NSTextField(labelWithString: "Audio")
        audioHeading.font = formatHeading.font
        audioHeading.textColor = formatHeading.textColor
        audioHeading.widthAnchor.constraint(equalToConstant: formatHeading.intrinsicContentSize.width).isActive = true

        audioControl.selectedSegment = 0
        audioControl.target = self
        audioControl.action = #selector(audioChanged)
        audioControl.setAccessibilityLabel("Clip audio")
        let audioHelp = "Original audio uses the first audio track in the file, if present. Muted removes all audio."
        audioControl.setAccessibilityHelp(audioHelp)
        audioControl.toolTip = audioHelp
        audioHintLabel.font = .systemFont(ofSize: 11.5)
        audioHintLabel.textColor = .secondaryLabelColor

        audioRow.orientation = .horizontal
        audioRow.alignment = .centerY
        audioRow.spacing = 12
        audioRow.addArrangedSubview(audioHeading)
        audioRow.addArrangedSubview(audioControl)
        audioRow.addArrangedSubview(audioHintLabel)

        rangeHintLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .regular)
        rangeHintLabel.textColor = .secondaryLabelColor
        rangeHintLabel.preferredMaxLayoutWidth = 408

        buildBanner()
        buildProgress()

        revealButton.bezelStyle = .rounded
        revealButton.target = self
        revealButton.action = #selector(revealClicked)
        revealButton.isHidden = true

        closeButton.bezelStyle = .rounded
        closeButton.keyEquivalent = "\u{1b}"
        closeButton.target = self
        closeButton.action = #selector(closeClicked)

        cancelExportButton.bezelStyle = .rounded
        cancelExportButton.target = self
        cancelExportButton.action = #selector(cancelExportClicked)
        cancelExportButton.isHidden = true

        exportButton.keyEquivalent = "\r"
        exportButton.target = self
        exportButton.action = #selector(exportClicked)

        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let actions = NSStackView(views: [revealButton, spacer, closeButton, cancelExportButton, exportButton])
        actions.orientation = .horizontal
        actions.alignment = .centerY
        actions.spacing = 8

        let stack = NSStackView(views: [
            header,
            subtitleLabel,
            bannerContainer,
            selection,
            formatRow,
            audioRow,
            editor.stack,
            rangeHintLabel,
            progressContainer,
            actions,
        ])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.setCustomSpacing(5, after: header)
        stack.setCustomSpacing(14, after: progressContainer)
        stack.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(stack)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: root.topAnchor, constant: 18),
            stack.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            stack.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -18),
            subtitleLabel.widthAnchor.constraint(equalTo: stack.widthAnchor),
            selection.widthAnchor.constraint(equalTo: stack.widthAnchor),
            ruler.heightAnchor.constraint(equalToConstant: 30),
            startCol.widthAnchor.constraint(equalTo: endCol.widthAnchor),
            startField.widthAnchor.constraint(equalTo: startCol.widthAnchor),
            endField.widthAnchor.constraint(equalTo: endCol.widthAnchor),
            formatRow.widthAnchor.constraint(equalTo: stack.widthAnchor),
            editor.stack.widthAnchor.constraint(equalTo: stack.widthAnchor),
            rangeHintLabel.widthAnchor.constraint(equalTo: stack.widthAnchor),
            bannerContainer.widthAnchor.constraint(equalTo: stack.widthAnchor),
            progressContainer.widthAnchor.constraint(equalTo: stack.widthAnchor),
            actions.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
    }

    private func buildBanner() {
        bannerContainer.isHidden = true
        bannerIcon.setContentHuggingPriority(.required, for: .horizontal)

        bannerTitleLabel.font = .systemFont(ofSize: 12.5, weight: .semibold)
        bannerTitleLabel.preferredMaxLayoutWidth = 360

        bannerDetailLabel.font = .systemFont(ofSize: 12)
        bannerDetailLabel.preferredMaxLayoutWidth = 360

        let textStack = NSStackView(views: [bannerTitleLabel, bannerDetailLabel])
        textStack.orientation = .vertical
        textStack.alignment = .leading
        textStack.spacing = 2

        let row = NSStackView(views: [bannerIcon, textStack])
        row.orientation = .horizontal
        row.alignment = .top
        row.spacing = 8
        row.translatesAutoresizingMaskIntoConstraints = false
        bannerContainer.addSubview(row)

        NSLayoutConstraint.activate([
            row.topAnchor.constraint(equalTo: bannerContainer.topAnchor, constant: 9),
            row.bottomAnchor.constraint(equalTo: bannerContainer.bottomAnchor, constant: -9),
            row.leadingAnchor.constraint(equalTo: bannerContainer.leadingAnchor, constant: 11),
            row.trailingAnchor.constraint(equalTo: bannerContainer.trailingAnchor, constant: -11),
        ])
    }

    private func buildProgress() {
        progressContainer.isHidden = true
        progressBar.style = .bar
        progressBar.minValue = 0
        progressBar.maxValue = 100
        progressBar.isIndeterminate = false
        progressBar.controlSize = .regular

        progressLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        progressLabel.textColor = .secondaryLabelColor

        let stack = NSStackView(views: [progressBar, progressLabel])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 5
        stack.translatesAutoresizingMaskIntoConstraints = false
        progressContainer.addSubview(stack)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: progressContainer.topAnchor),
            stack.bottomAnchor.constraint(equalTo: progressContainer.bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: progressContainer.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: progressContainer.trailingAnchor),
            progressBar.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
    }
}
