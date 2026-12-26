import AppKit
import os

/// Fixed, path-free rejection reasons for revealing a media file in Finder.
enum FileRevealError: Error, Equatable {
    case noActiveMedia
    case notLocalFile
    case invalidPath
    case missingOnDisk
    case silentDisk

    var userMessage: String {
        switch self {
        case .noActiveMedia: return "No media is open to reveal"
        case .notLocalFile: return "Only local files can be revealed in Finder"
        case .invalidPath: return "The current media path cannot be revealed"
        case .missingOnDisk: return "File no longer exists on disk"
        case .silentDisk: return "The disk of this file does not answer"
        }
    }
}

/// The closest folder of a file that has moved, for the panel that asks where it is now.
enum ClosestFolder {
    /// `found` is called once, on the main thread, with nothing when the disk has not answered within `patience`.
    static func find(for file: URL, patience: TimeInterval = 1,
                     exists: @escaping @Sendable (String) -> Bool = { FileManager.default.fileExists(atPath: $0) },
                     found: @escaping (URL?) -> Void) {
        var answered = false // main thread only
        func answer(_ folder: URL?) {
            guard !answered else { return }
            answered = true
            found(folder)
        }
        DispatchQueue.global(qos: .userInitiated).async {
            var folder = file.deletingLastPathComponent()
            while folder.path != "/" && !exists(folder.path) { folder.deleteLastPathComponent() }
            let closest = folder
            DispatchQueue.main.async { answer(closest) }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + patience) { answer(nil) }
    }
}

/// Validates a local media path and reveals it in Finder via `NSWorkspace`.
final class FileReveal {
    private let fileExists: @Sendable (String) -> Bool
    private let patience: TimeInterval
    /// The volumes that a look is still out at.
    private let looking = OSAllocatedUnfairLock(initialState: Set<String>())
    private let revealURLs: ([URL]) -> Void
    private(set) var revealedURLs: [URL] = []

    init(patience: TimeInterval = 0.5,
         fileExists: @escaping @Sendable (String) -> Bool = { FileManager.default.fileExists(atPath: $0) },
         revealURLs: @escaping ([URL]) -> Void = { NSWorkspace.shared.activateFileViewerSelecting($0) }) {
        self.patience = patience
        self.fileExists = fileExists
        self.revealURLs = revealURLs
    }

    @discardableResult
    func reveal(source: MediaSource?) -> Result<URL, FileRevealError> {
        guard let source else { return .failure(.noActiveMedia) }
        guard source.kind == .local else { return .failure(.notLocalFile) }
        return reveal(path: source.location)
    }

    @discardableResult
    func reveal(fileURL: URL) -> Result<URL, FileRevealError> {
        guard fileURL.isFileURL else { return .failure(.notLocalFile) }
        return reveal(path: fileURL.path)
    }

    @discardableResult
    func reveal(path: String) -> Result<URL, FileRevealError> {
        guard !path.isEmpty, !path.contains("\0"), path.hasPrefix("/") else {
            return .failure(.invalidPath)
        }
        guard let exists = askDisk(path) else { return .failure(.silentDisk) }
        guard exists else { return .failure(.missingOnDisk) }
        let url = URL(fileURLWithPath: path)
        revealedURLs.append(url)
        revealURLs([url])
        return .success(url)
    }

    /// The window waits for this, so a disk that does not answer gets only a moment. While it
    /// is still silent, nothing more is asked of it.
    private func askDisk(_ path: String) -> Bool? {
        let volume = PosterDecodes.volume(of: path)
        guard looking.withLock({ $0.insert(volume).inserted }) else { return nil }
        let done = DispatchSemaphore(value: 0)
        let answer = OSAllocatedUnfairLock(initialState: false)
        DispatchQueue.global(qos: .userInitiated).async { [fileExists, looking] in
            let exists = fileExists(path)
            answer.withLock { $0 = exists }
            looking.withLock { _ = $0.remove(volume) }
            done.signal()
        }
        return done.wait(timeout: .now() + patience) == .success ? answer.withLock { $0 } : nil
    }
}
