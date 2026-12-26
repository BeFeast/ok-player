import AVFoundation
import Darwin
import os

/// Older releases saved the picture of a turned `.mov` or `.mp4` on its side (#1639). A
/// picture known to be upright carries a mark, so an old one is looked into only once. The
/// mark is an attribute of the file: its date still tells which pictures are the oldest.
enum UprightPicture {
    private static let mark = "uk.oklabs.ok-player.upright"

    static func isUnchecked(_ picture: URL, of video: String) -> Bool {
        // From the name alone: a file URL would ask the disk of the video whether it is a folder.
        ["mov", "mp4", "m4v"].contains((video as NSString).pathExtension.lowercased())
            && getxattr(picture.path, mark, nil, 0, 0, XATTR_NOFOLLOW) == -1 && errno == ENOATTR
    }

    static func markChecked(_ picture: URL) { _ = setxattr(picture.path, mark, "1", 1, 0, XATTR_NOFOLLOW) }

    /// Whether the container turns its video; nil when that could not be read. Blocks the
    /// thread that makes pictures, never the one that looks saved ones up.
    @Sendable static func isTurned(_ video: String) -> Bool? {
        let done = DispatchSemaphore(value: 0)
        let answer = OSAllocatedUnfairLock<Bool?>(initialState: nil)
        Task.detached {
            defer { done.signal() }
            let asset = AVURLAsset(url: URL(fileURLWithPath: video), options: [
                AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue])
            guard let tracks = try? await asset.loadTracks(withMediaType: .video) else { return }
            guard let track = tracks.first else { answer.withLock { $0 = false }; return }
            guard let turn = try? await track.load(.preferredTransform) else { return }
            answer.withLock { $0 = turn.b != 0 || turn.a < 0 }
        }
        return done.wait(timeout: .now() + 6) == .success ? answer.withLock { $0 } : nil
    }
}
