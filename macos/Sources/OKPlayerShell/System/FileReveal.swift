import AppKit

/// Fixed, path-free rejection reasons for revealing a media file in Finder.
enum FileRevealError: Error, Equatable {
    case noActiveMedia
    case notLocalFile
    case invalidPath
    case missingOnDisk

    var userMessage: String {
        switch self {
        case .noActiveMedia: return "No media is open to reveal"
        case .notLocalFile: return "Only local files can be revealed in Finder"
        case .invalidPath: return "The current media path cannot be revealed"
        case .missingOnDisk: return "File no longer exists on disk"
        }
    }
}

/// Validates a local media path and reveals it in Finder via `NSWorkspace`.
final class FileReveal {
    private let fileExists: (String) -> Bool
    private let revealURLs: ([URL]) -> Void
    private(set) var revealedURLs: [URL] = []

    init(fileExists: @escaping (String) -> Bool = { FileManager.default.fileExists(atPath: $0) },
         revealURLs: @escaping ([URL]) -> Void = { NSWorkspace.shared.activateFileViewerSelecting($0) }) {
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
        guard fileExists(path) else {
            return .failure(.missingOnDisk)
        }
        let url = URL(fileURLWithPath: path)
        revealedURLs.append(url)
        revealURLs([url])
        return .success(url)
    }
}
