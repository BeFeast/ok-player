import AppKit
import UniformTypeIdentifiers

/// A read-only ruler. The session owns time parsing and range validation.
private final class ClipRangeRuler: NSView {
    private var selection: ClosedRange<CGFloat>?

    func update(_ view: ClipExportView) {
        defer {
            setAccessibilityElement(selection != nil)
            needsDisplay = true
        }
        selection = nil
        setAccessibilityValue(nil)
        guard view.sourceEligible, let duration = view.sourceDuration, duration.isFinite, duration > 0 else {
            isHidden = true
            return
        }
        // Keep the time fields still while the user edits an incomplete value.
        isHidden = false
        let active = view.job.state.isActive
        guard active || view.rangeReady,
              let start = active ? view.job.requestedStartSeconds : view.evaluatedStartSeconds,
              let end = active ? view.job.requestedEndSeconds : view.evaluatedEndSeconds,
              start >= 0, start < end, end <= duration else { return }
        selection = CGFloat(start / duration)...CGFloat(end / duration)
        setAccessibilityRole(.image)
        setAccessibilityLabel("Selected clip range")
        setAccessibilityValue(String(format: "%.2f to %.2f of %.2f seconds", start, end, duration))
    }

    override func draw(_ dirtyRect: NSRect) {
        let track = bounds.insetBy(dx: 2, dy: 4)
        guard track.width > 0 else { return }
        NSColor.labelColor.withAlphaComponent(0.07).setFill()
        NSBezierPath(roundedRect: track, xRadius: 5, yRadius: 5).fill()
        if let selection {
            let left = track.minX + track.width * selection.lowerBound
            let right = track.minX + track.width * selection.upperBound
            NSColor.controlAccentColor.withAlphaComponent(0.30).setFill()
            NSRect(x: left, y: track.minY, width: right - left, height: track.height).fill()
            NSColor.controlAccentColor.setFill()
            for x in [left, right] {
                let marker = NSRect(x: x - 1.5, y: 0, width: 3, height: bounds.height)
                NSBezierPath(roundedRect: marker, xRadius: 1.5, yRadius: 1.5).fill()
            }
        }
        NSColor.labelColor.withAlphaComponent(0.3).setFill()
        for index in 1..<50 {
            let x = track.minX + track.width * CGFloat(index) / 50
            let height: CGFloat = index.isMultiple(of: 5) ? 12 : 5
            NSRect(x: x.rounded(), y: track.midY - height / 2, width: 1, height: height).fill()
        }
    }
}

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
        contentRect: NSRect(x: 0, y: 0, width: 448, height: 300),
        styleMask: [.titled],
        backing: .buffered,
        defer: false
    )
    let subtitleLabel = NSTextField(labelWithString: "")
    private let ruler = ClipRangeRuler()
    let startField = NSTextField()
    let endField = NSTextField()
    let useAbLoopButton = NSButton(title: "Use A–B Loop", target: nil, action: nil)
    let formatControl = NSSegmentedControl(labels: ["Video Clip (MP4)", "Animated GIF"],
                                           trackingMode: .selectOne, target: nil, action: nil)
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
        let startWithURL: (URL?) -> Void = { [weak self] url in
            guard let self, let url, url.isFileURL else { return }
            self.startExport(startSeconds: start, endSeconds: end, format: format, destination: url.path)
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
    func startExport(startSeconds: Double, endSeconds: Double, format: ClipExportFormat, destination: String) -> ClipExportActionResult {
        lastSubmittedError = nil
        let result = dispatchAction(.start(
            startSeconds: startSeconds,
            endSeconds: endSeconds,
            format: format,
            destination: destination
        ))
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

    func applyAbLoopRange() {
        guard let a = currentView.abLoopStart, let b = currentView.abLoopEnd else { return }
        if let refreshed = queryView(nil, nil, selectedFormat) {
            startField.stringValue = refreshed.defaultStartLabel
            endField.stringValue = refreshed.defaultEndLabel
            lastSubmittedError = nil
            apply(refreshed)
        } else {
            startField.stringValue = String(format: "%.1f", a)
            endField.stringValue = String(format: "%.1f", b)
            refreshFromSession()
        }
    }

    func selectFormat(_ format: ClipExportFormat) {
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
        lastSubmittedError = nil
        refreshFromSession()
    }

    @objc private func formatChanged() {
        selectedFormat = formatControl.selectedSegment == 1 ? .animatedGif : .videoClip
        lastSubmittedError = nil
        refreshFromSession()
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
        ruler.update(view)
        let controlsEnabled = effectiveEligible && !activeJob
        startField.isEnabled = controlsEnabled
        endField.isEnabled = controlsEnabled
        formatControl.isEnabled = controlsEnabled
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
            : (view.rangeReady && !activeJob)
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
        let startHeading = NSTextField(labelWithString: "Start")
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

        let startCol = NSStackView(views: [startHeading, startField])
        startCol.orientation = .vertical
        startCol.alignment = .leading
        startCol.spacing = 4

        let endHeading = NSTextField(labelWithString: "End")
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

        let endCol = NSStackView(views: [endHeading, endField])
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
        let selection = SettingsStyle.form([ruler, rangeRow], spacing: 10)

        // Format row
        let formatHeading = NSTextField(labelWithString: "Format")
        formatHeading.font = .systemFont(ofSize: 12, weight: .medium)
        formatHeading.textColor = .secondaryLabelColor

        formatControl.selectedSegment = selectedFormat == .animatedGif ? 1 : 0
        formatControl.target = self
        formatControl.action = #selector(formatChanged)
        formatControl.setAccessibilityLabel("Export format")

        let formatRow = SettingsStyle.row([formatHeading], control: formatControl)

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
