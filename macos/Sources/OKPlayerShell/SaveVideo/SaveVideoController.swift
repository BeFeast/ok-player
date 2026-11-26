import AppKit
import UniformTypeIdentifiers

/// Outcome returned by the native destination chooser (`NSSavePanel` or test stub).
enum SavePanelOutcome: Equatable {
    case selected(URL)
    case cancelled
    case failed(String)
}

/// Thin AppKit presenter for Save Video (`File > Save Video…` and History row actions).
/// All download, staging, atomic no-clobber publication, original URL identity,
/// and Private Session suppression live in shared Rust (`okp-core` + `okp-session`).
final class SaveVideoController {
    var dispatch: ((Command) -> DispatchResult)?
    var hostWindow: (() -> NSWindow?)?
    var showToast: ((String) -> Void)?
    var showSavedToast: ((_ path: String, _ displayPath: String) -> Void)?
    var presentSavePanel: (
        _ suggestedFilename: String,
        _ requiredExtension: String,
        _ host: NSWindow?,
        _ completion: @escaping (SavePanelOutcome) -> Void
    ) -> Void = SaveVideoController.defaultPresentSavePanel

    /// Negative-control hook for `save-online-video` (`save_video_prepared_exposed_as_completed`).
    var exposePreparedAsCompletedForVerification = false

    private(set) var progressPanel: SaveProgressPanel?
    private(set) var activeJobId: UInt64?
    private(set) var lastSavedPath: String?
    private(set) var lastSavedDisplayPath: String?
    private(set) var lastSavedExtension: String?
    private(set) var lastRecordedMapping: Bool?
    private(set) var eventHistory: [SaveVideoEvent] = []

    func saveCurrentVideo() {
        prepare(sourceUrl: nil, title: nil)
    }

    func saveVideo(url: String, title: String?) {
        prepare(sourceUrl: url, title: title)
    }

    func cancelActive() {
        guard let jobId = activeJobId else { return }
        _ = dispatch?(.saveVideo(action: .cancel(jobId: jobId)))
    }

    func shutdown() {
        progressPanel?.dismiss()
        progressPanel = nil
        activeJobId = nil
    }

    func handle(_ event: SaveVideoEvent) {
        eventHistory.append(event)
        switch event {
        case .progress(
            let jobId,
            let phase,
            let title,
            let targetPath,
            let stageLabel,
            let progressFraction,
            _,
            _,
            _,
            let canCancel
        ):
            activeJobId = jobId
            let panel = progressPanel ?? SaveProgressPanel(hostWindow: hostWindow?()) { [weak self] in
                self?.cancelActive()
            }
            progressPanel = panel
            panel.update(
                jobId: jobId,
                phase: phase,
                title: title,
                targetPath: targetPath,
                stage: stageLabel,
                fraction: progressFraction,
                canCancel: canCancel,
                host: hostWindow?()
            )
        case .chooseAgain(let jobId, let message, let suggestedFilename, let requiredExtension):
            progressPanel?.dismiss()
            activeJobId = jobId
            showToast?(message)
            openDestinationChooser(
                jobId: jobId,
                suggestedFilename: suggestedFilename,
                requiredExtension: requiredExtension
            )
        case .saved(_, _, let path, let displayPath, let ext, _, let recordedMapping, _):
            progressPanel?.dismiss()
            activeJobId = nil
            lastSavedPath = path
            lastSavedDisplayPath = displayPath
            lastSavedExtension = ext
            lastRecordedMapping = recordedMapping
            showSavedToast?(path, displayPath)
        case .canceled(_, let message):
            progressPanel?.dismiss()
            activeJobId = nil
            showToast?(message)
        case .dismissed:
            progressPanel?.dismiss()
            activeJobId = nil
        case .failed(_, let message):
            progressPanel?.dismiss()
            activeJobId = nil
            showToast?(message)
        }
    }

    private func prepare(sourceUrl: String?, title: String?) {
        guard let result = dispatch?(.saveVideo(action: .prepare(sourceUrl: sourceUrl, title: title))) else {
            showToast?("No playback session")
            return
        }
        switch result {
        case .saveVideo(result: .prepared(
            let jobId,
            _,
            _,
            let suggestedFilename,
            let requiredExtension,
            _
        )):
            activeJobId = jobId
            if exposePreparedAsCompletedForVerification {
                lastSavedPath = suggestedFilename
                showSavedToast?(suggestedFilename, suggestedFilename)
            }
            openDestinationChooser(
                jobId: jobId,
                suggestedFilename: suggestedFilename,
                requiredExtension: requiredExtension
            )
        case .saveVideo(result: .unavailable(let message)):
            showToast?(message)
        case .rejected(_, let message), .failed(_, let message):
            showToast?(message)
        default:
            break
        }
    }

    private func openDestinationChooser(
        jobId: UInt64,
        suggestedFilename: String,
        requiredExtension: String
    ) {
        presentSavePanel(suggestedFilename, requiredExtension, hostWindow?()) { [weak self] outcome in
            guard let self else { return }
            self.handlePickerOutcome(jobId: jobId, outcome: outcome)
        }
    }

    private func handlePickerOutcome(jobId: UInt64, outcome: SavePanelOutcome) {
        switch outcome {
        case .cancelled:
            _ = dispatch?(.saveVideo(action: .dismissPicker(jobId: jobId, error: nil)))
            activeJobId = nil
        case .failed(let message):
            _ = dispatch?(.saveVideo(action: .dismissPicker(jobId: jobId, error: message)))
            activeJobId = nil
        case .selected(let url):
            guard url.isFileURL else {
                _ = dispatch?(.saveVideo(action: .dismissPicker(
                    jobId: jobId,
                    error: "Destination selection is not a local filesystem path"
                )))
                activeJobId = nil
                return
            }
            guard let result = dispatch?(.saveVideo(action: .confirmDestination(
                jobId: jobId,
                path: url.path
            ))) else {
                showToast?("No playback session")
                activeJobId = nil
                return
            }
            switch result {
            case .saveVideo(result: .started):
                break
            case .saveVideo(result: .chooseAgain(
                let retryJobId,
                let message,
                let suggestedFilename,
                let requiredExtension
            )):
                showToast?(message)
                openDestinationChooser(
                    jobId: retryJobId,
                    suggestedFilename: suggestedFilename,
                    requiredExtension: requiredExtension
                )
            case .saveVideo(result: .unavailable(let message)):
                activeJobId = nil
                showToast?(message)
            case .rejected(_, let message), .failed(_, let message):
                activeJobId = nil
                showToast?(message)
            default:
                break
            }
        }
    }

    static func defaultPresentSavePanel(
        suggestedFilename: String,
        requiredExtension: String,
        host: NSWindow?,
        completion: @escaping (SavePanelOutcome) -> Void
    ) {
        let panel = NSSavePanel()
        panel.title = "Save Video"
        panel.prompt = "Save"
        panel.nameFieldStringValue = suggestedFilename
        panel.canCreateDirectories = true
        panel.isExtensionHidden = false
        if let utType = UTType(filenameExtension: requiredExtension) {
            panel.allowedContentTypes = [utType]
        }
        if let host, host.isVisible, host.attachedSheet == nil {
            panel.beginSheetModal(for: host) { response in
                if response == .OK, let url = panel.url {
                    completion(.selected(url))
                } else {
                    completion(.cancelled)
                }
            }
        } else {
            let response = panel.runModal()
            if response == .OK, let url = panel.url {
                completion(.selected(url))
            } else {
                completion(.cancelled)
            }
        }
    }
}
