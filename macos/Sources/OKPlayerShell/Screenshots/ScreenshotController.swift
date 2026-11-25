import AppKit

/// Thin AppKit presenter for clean/subtitled screenshots and clipboard frame copy.
/// All capture modes, naming, destination resolution, staging, validation, atomic
/// publication, and temp-file cleanup live in shared Rust (`okp-core` + `okp-session`).
final class ScreenshotController {
    let button = TransportOverlay.iconButton("camera", "Save frame (C)")
    var dispatch: ((Command) -> DispatchResult)?
    var onCaptureDispatched: (() -> Void)?
    var onSettingsChanged: (() -> Void)?
    var showToast: ((String) -> Void)?
    var showSavedToast: ((_ path: String, _ displayPath: String, _ thumbnail: NSImage?) -> Void)?
    var showClipboardToast: ((_ text: String, _ thumbnail: NSImage?) -> Void)?
    var writeImageToPasteboard: (Data, NSImage) -> Bool = ScreenshotController.defaultWriteToPasteboard
    /// Negative-control hook for `capture-clean-and-subtitled` (`screenshot_subtitles_omitted`).
    var forceCleanModeForVerification = false

    private(set) var lastSavedPath: String?
    private(set) var lastSavedDisplayPath: String?
    private(set) var lastSavedMode: ScreenshotMode?
    private(set) var lastSavedFormat: ScreenshotFormat?
    private(set) var lastEvent: ScreenshotEvent?
    private(set) var eventHistory: [ScreenshotEvent] = []

    init() {
        button.toolTip = "Screenshot (C)"
        button.target = self
        button.action = #selector(saveCleanAction)
        button.isEnabled = false
    }

    func sessionChanged(_ snapshot: SessionSnapshot) {
        button.isEnabled = snapshot.source != nil && snapshot.video != nil && snapshot.status != .ended
    }

    @objc func saveCleanAction() {
        saveClean()
    }

    func saveClean() {
        dispatchCapture(.saveClean)
    }

    func saveWithSubtitles() {
        dispatchCapture(forceCleanModeForVerification ? .saveClean : .saveWithSubtitles)
    }

    func copyFrame() {
        dispatchCapture(.copyFrame)
    }

    func handle(_ event: ScreenshotEvent) {
        lastEvent = event
        eventHistory.append(event)
        switch event {
        case .captureDispatched:
            onCaptureDispatched?()
        case .saved(_, let path, let displayPath, let mode, let format):
            lastSavedPath = path
            lastSavedDisplayPath = displayPath
            lastSavedMode = mode
            lastSavedFormat = format
            let thumbnail = NSImage(contentsOfFile: path)
            showSavedToast?(path, displayPath, thumbnail)
        case .clipboardReady(let requestId, let path):
            defer {
                _ = dispatch?(.screenshot(action: .consumeClipboard(requestId: requestId)))
            }
            guard let data = try? Data(contentsOf: URL(fileURLWithPath: path)),
                  let image = NSImage(data: data),
                  writeImageToPasteboard(data, image) else {
                showToast?("Couldn’t copy the frame")
                return
            }
            showClipboardToast?("Frame copied", image)
        case .canceled(_, let message), .failed(_, let message):
            showToast?(message)
        case .settingsChanged:
            onSettingsChanged?()
        }
    }

    private func dispatchCapture(_ action: ScreenshotAction) {
        guard let result = dispatch?(.screenshot(action: action)) else {
            showToast?("No playback session")
            return
        }
        switch result {
        case .screenshot(result: .unavailable(let message)):
            showToast?(message)
        case .rejected(_, let message), .failed(_, let message):
            showToast?(message)
        default:
            break
        }
    }

    static func defaultWriteToPasteboard(_ pngData: Data, _ image: NSImage) -> Bool {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        let wrotePng = pasteboard.setData(pngData, forType: .png)
        if let tiff = image.tiffRepresentation {
            _ = pasteboard.setData(tiff, forType: .tiff)
        }
        return wrotePng
    }
}
