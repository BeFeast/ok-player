import AVFoundation
import Foundation

/// Only the chosen local audio stream enters this composition. The movie's
/// metadata, video, artwork and file name never become part of the upload.
@MainActor
final class SubtitleAudio {
    struct Choice: Identifiable {
        let id: Int
        let label: String
        let asset: AVURLAsset
        let track: AVAssetTrack
    }

    struct Selection {
        let choice: Choice
        let start: Double
        let end: Double
    }

    struct Clip {
        let directory: URL
        var url: URL { directory.appendingPathComponent("audio.m4a") }
        func remove() { try? FileManager.default.removeItem(at: directory) }
    }

    enum Failure: Error { case unavailable, exportFailed }

    private var exporter: AVAssetExportSession?

    func choices(for media: String) async throws -> [Choice] {
        let asset = AVURLAsset(url: URL(fileURLWithPath: media), options: [
            AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue
        ])
        let tracks = try await asset.loadTracks(withMediaType: .audio)
        guard !tracks.isEmpty else { throw Failure.unavailable }
        var choices: [Choice] = []
        for (index, track) in tracks.enumerated() {
            let language = try? await track.load(.languageCode)
            let label = "Audio \(index + 1)" + (language.map { " · \($0)" } ?? "")
            choices.append(Choice(id: index, label: label, asset: asset, track: track))
        }
        return choices
    }

    func cancel() { exporter?.cancelExport() }

    func export(_ selection: Selection) async throws -> Clip {
        let start = CMTime(seconds: selection.start, preferredTimescale: 1000)
        let end = CMTime(seconds: selection.end, preferredTimescale: 1000)
        let range = CMTimeRange(start: start, end: end)
        let composition = AVMutableComposition()
        guard let track = composition.addMutableTrack(withMediaType: .audio,
                                                       preferredTrackID: kCMPersistentTrackID_Invalid) else {
            throw Failure.unavailable
        }
        try track.insertTimeRange(range, of: selection.choice.track, at: .zero)
        guard let session = AVAssetExportSession(asset: composition, presetName: AVAssetExportPresetAppleM4A),
              session.supportedFileTypes.contains(.m4a) else { throw Failure.unavailable }
        let clip = Clip(directory: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        try FileManager.default.createDirectory(at: clip.directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        session.outputURL = clip.url
        session.outputFileType = .m4a
        session.metadata = []
        exporter = session
        defer { exporter = nil }
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            session.exportAsynchronously { continuation.resume() }
        }
        guard session.status == .completed, !Task.isCancelled else {
            clip.remove()
            throw Failure.exportFailed
        }
        return clip
    }
}
