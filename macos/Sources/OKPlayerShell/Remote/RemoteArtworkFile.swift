import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// The picture the player already shows for what plays. `id` tells one from the next
/// without comparing pixels.
struct RemoteArtworkImage {
    var id: ObjectIdentifier
    var image: () -> CGImage?
}

/// The server reads pictures from files. This keeps the current one in the app's cache,
/// under a new name each time so that a phone does not keep showing the previous one.
final class RemoteArtworkFile {
    private static let queue = DispatchQueue(label: "OKPlayer.RemoteArtwork", qos: .utility)
    private let directory: URL
    private let onReady: () -> Void
    private var shown: ObjectIdentifier?
    private var file: URL?
    private var generation = 0

    init(directory: URL, onReady: @escaping () -> Void) {
        self.directory = directory
        self.onReady = onReady
        // What an earlier run left behind.
        try? FileManager.default.removeItem(at: directory)
    }

    /// The file of `artwork`, or `nil` until it is written; `onReady` follows then.
    func path(for artwork: RemoteArtworkImage?) -> String? {
        guard artwork?.id != shown else { return file?.path }
        clear()
        guard let artwork, let image = artwork.image() else { return nil }
        shown = artwork.id
        let target = directory.appendingPathComponent("\(UUID().uuidString).jpg")
        Self.queue.async { [weak self, directory, generation] in
            let written = Self.write(image, to: target, in: directory)
            DispatchQueue.main.async {
                guard let self, self.generation == generation, written else {
                    try? FileManager.default.removeItem(at: target)
                    return
                }
                self.file = target
                self.onReady()
            }
        }
        return nil
    }

    func clear() {
        generation += 1
        shown = nil
        if let file { try? FileManager.default.removeItem(at: file) }
        file = nil
    }

    private static func write(_ image: CGImage, to file: URL, in directory: URL) -> Bool {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                 attributes: [.posixPermissions: 0o700])
        guard let output = CGImageDestinationCreateWithURL(file as CFURL, UTType.jpeg.identifier as CFString, 1, nil)
        else { return false }
        CGImageDestinationAddImage(output, image, [
            kCGImageDestinationLossyCompressionQuality: 0.85, kCGImageDestinationImageMaxPixelSize: 1280,
        ] as CFDictionary)
        return CGImageDestinationFinalize(output)
    }
}
