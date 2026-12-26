import CryptoKit
import Darwin
import Foundation

/// A saved picture, or the mark that there is none, knows the path of its video, so that it
/// can be deleted when the video is gone or its volume away. Only a hash is kept.
enum PosterFile {
    private static let mark = "uk.oklabs.ok-player.video"

    static func name(_ video: String) -> Data { Data(SHA256.hash(data: Data(video.utf8)).prefix(16)) }

    static func setVideo(_ video: String, of file: URL) {
        let name = name(video)
        guard self.video(of: file) != name else { return }
        _ = name.withUnsafeBytes { setxattr(file.path, mark, $0.baseAddress, $0.count, 0, XATTR_NOFOLLOW) }
    }

    static func video(of file: URL) -> Data? {
        var name = Data(count: 16)
        let count = name.withUnsafeMutableBytes { getxattr(file.path, mark, $0.baseAddress, $0.count, 0, XATTR_NOFOLLOW) }
        return count == 16 ? name : nil
    }

    /// The date of the file tells when its picture was last taken from the disk to be shown.
    static func touch(_ file: URL) { _ = utimensat(AT_FDCWD, file.path, nil, AT_SYMLINK_NOFOLLOW) }
}
