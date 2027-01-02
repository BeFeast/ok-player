import CryptoKit
import ImageIO
import RemoteKit
import SwiftUI
import UIKit

/// Loads and shrinks pictures, a few at a time, and keeps them in memory.
@MainActor
final class ArtworkStore {
    private let cache = NSCache<NSString, UIImage>()
    private let turns = Turns(6)
    private static let byteLimit = 8 * 1024 * 1024
    /// Pictures from before, for the first moment after a start.
    private let folder = URL.cachesDirectory.appending(path: "Pictures", directoryHint: .isDirectory)
    /// Nothing that is seen in a private session is kept.
    var keeps: () -> Bool = { true }

    init() { cache.countLimit = 300 }

    func cached(_ value: String, player: String) -> UIImage? { cache.object(forKey: "\(player) \(value)" as NSString) }

    /// `side`: the longest side that is worth keeping, in pixels.
    func load(_ value: String, link: PlayerLink, side: Int = 1000) async -> UIImage? {
        guard let source = ArtworkSource(value) else { return nil }
        // A public picture needs no player.
        let player = link.player?.id ?? ""
        if let known = cached(value, player: player) { return known }
        let file = file(value, player)
        var image = await Task.detached { (try? Data(contentsOf: file)).flatMap { Self.shrink($0, side) } }.value
        if image == nil {
            guard let data = await bytes(source, link: link), !Task.isCancelled else { return nil }
            image = await turns.take { await Task.detached { Self.shrink(data, side) }.value }
            if image != nil, keeps() { write(data, to: file) }
        }
        if let image { cache.setObject(image, forKey: "\(player) \(value)" as NSString) }
        return image
    }

    private func file(_ value: String, _ player: String) -> URL {
        folder.appending(path: SHA256.hash(data: Data("\(player) \(value)".utf8)).map { String(format: "%02x", $0) }.joined())
    }

    private func write(_ data: Data, to file: URL) {
        Task.detached { [folder] in
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            try? data.write(to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        }
    }

    /// Pictures that nobody has loaded for a week go, and then the oldest beyond 60 MB.
    func tidy() {
        Task.detached(priority: .background) { [folder] in
            let keys: Set<URLResourceKey> = [.contentModificationDateKey, .fileSizeKey]
            let files = (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: Array(keys))) ?? []
            let known = files.compactMap { file -> (URL, Date, Int)? in
                guard let values = try? file.resourceValues(forKeys: keys), let date = values.contentModificationDate else { return nil }
                return (file, date, values.fileSize ?? 0)
            }.sorted { $0.1 > $1.1 }
            var size = 0
            for (file, date, bytes) in known {
                size += bytes
                if size > 60_000_000 || date < .now - 7 * 86_400 { try? FileManager.default.removeItem(at: file) }
            }
        }
    }

    /// Somebody signed out, or a player was forgotten.
    func forgetAll() {
        cache.removeAllObjects()
        try? FileManager.default.removeItem(at: folder)
    }

    private func bytes(_ source: ArtworkSource, link: PlayerLink) async -> Data? {
        switch source {
        case .player(let path): return try? await link.artwork(path: path, turns: turns)
        case .web(let url):
            guard let (data, response) = try? await turns.take({ try await URLSession.shared.data(from: url) }),
                  (response as? HTTPURLResponse)?.statusCode == 200, data.count <= Self.byteLimit else { return nil }
            return data
        }
    }

    private nonisolated static func shrink(_ data: Data, _ side: Int) -> UIImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
        let options = [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceCreateThumbnailWithTransform: true,
                       kCGImageSourceShouldCacheImmediately: true, kCGImageSourceThumbnailMaxPixelSize: side] as CFDictionary
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options).map { UIImage(cgImage: $0) }
    }
}

/// A picture in a frame of a fixed shape. The frame stays when there is no picture.
struct ArtworkView: View {
    @Environment(AppModel.self) private var model
    var value: String?
    var ratio: CGFloat
    var icon = "film"
    var radius: CGFloat = 8
    @State private var image: UIImage?

    static let poster: CGFloat = 2 / 3
    static let wide: CGFloat = 16 / 9

    var body: some View {
        Color(.surfaceRaised)
            .aspectRatio(ratio, contentMode: .fit)
            .overlay {
                if let image {
                    Image(uiImage: image).resizable().scaledToFill()
                } else {
                    Image(systemName: icon).font(.title2).foregroundStyle(Color(.textMuted).opacity(0.6))
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: radius, style: .continuous))
            .accessibilityHidden(true)
            .task(id: Key(value: value, connections: model.link.connections)) { await load() }
    }

    /// A picture that failed while the player was away is asked for again after it is back.
    private struct Key: Equatable {
        var value: String?
        var connections: Int
    }

    private func load() async {
        guard let value else { image = nil; return }
        let player = model.link.player?.id ?? ""
        if let known = model.artwork.cached(value, player: player) { image = known; return }
        image = nil
        image = await model.artwork.load(value, link: model.link)
    }
}

/// The picture behind the large title of Home. The small one of the list is there first, and the server of the player
/// has one that is wide enough for the screen.
struct WidePicture: View {
    @Environment(AppModel.self) private var model
    var item: BrowseItem
    @State private var image: UIImage?

    var body: some View {
        Color(.surfaceRaised)
            .overlay(alignment: .top) {
                if let image { Image(uiImage: image).resizable().scaledToFill().transition(.opacity) }
            }
            .clipped()
            .accessibilityHidden(true)
            .task(id: Key(item: item.id, artwork: item.artwork, server: model.pictureServer, connections: model.link.connections)) { await load() }
    }

    private struct Key: Equatable {
        var item: String
        var artwork: String?
        var server: String?
        var connections: Int
    }

    private func load() async {
        let wide = WideArtwork.addresses(of: item, server: model.pictureServer)
        if let player = model.link.player?.id, let known = wide.lazy.compactMap({ model.artwork.cached($0, player: player) }).first {
            image = known
            return
        }
        let large = Task { () -> UIImage? in
            for address in wide {
                if let picture = await model.artwork.load(address, link: model.link, side: 1600) { return picture }
            }
            return nil
        }
        await withTaskCancellationHandler {
            if let small = item.artwork, let picture = await model.artwork.load(small, link: model.link), !Task.isCancelled { image = picture }
            if let picture = await large.value, !Task.isCancelled { withAnimation(.easeOut(duration: 0.2)) { image = picture } }
        } onCancel: { large.cancel() }
    }
}

/// The picture of what plays, in its own shape.
struct NowPlayingArtwork: View {
    @Environment(AppModel.self) private var model
    var value: String?
    @State private var image: UIImage?

    var body: some View {
        Group {
            if let image {
                Image(uiImage: image).resizable().scaledToFit()
                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .shadow(color: .black.opacity(0.25), radius: 18, y: 8)
            } else {
                RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Color(.surfaceRaised))
                    .aspectRatio(ArtworkView.wide, contentMode: .fit)
                    .overlay { Image(systemName: "film").font(.largeTitle).foregroundStyle(Color(.textMuted).opacity(0.6)) }
            }
        }
        .accessibilityHidden(true)
        .task(id: value) {
            guard let value else { image = nil; return }
            image = await model.artwork.load(value, link: model.link)
        }
    }
}
