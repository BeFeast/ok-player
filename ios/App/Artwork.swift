import ImageIO
import RemoteKit
import SwiftUI
import UIKit

/// Loads and shrinks pictures, a few at a time, and keeps them in memory.
@MainActor
final class ArtworkStore {
    private let cache = NSCache<NSString, UIImage>()
    private var waiting: [CheckedContinuation<Void, Never>] = []
    private var running = 0
    private static let parallel = 6
    private static let byteLimit = 8 * 1024 * 1024

    init() { cache.countLimit = 300 }

    func cached(_ value: String, player: String) -> UIImage? { cache.object(forKey: "\(player) \(value)" as NSString) }

    func load(_ value: String, link: PlayerLink) async -> UIImage? {
        guard let source = ArtworkSource(value), let player = link.player?.id else { return nil }
        if let known = cached(value, player: player) { return known }
        await enter()
        defer { leave() }
        guard !Task.isCancelled, let data = await bytes(source, link: link) else { return nil }
        let image = await Task.detached { Self.shrink(data) }.value
        if let image { cache.setObject(image, forKey: "\(player) \(value)" as NSString) }
        return image
    }

    private func bytes(_ source: ArtworkSource, link: PlayerLink) async -> Data? {
        switch source {
        case .player(let path): return try? await link.artwork(path: path)
        case .web(let url):
            guard let (data, response) = try? await URLSession.shared.data(from: url),
                  (response as? HTTPURLResponse)?.statusCode == 200, data.count <= Self.byteLimit else { return nil }
            return data
        }
    }

    private func enter() async {
        if running < Self.parallel { running += 1; return }
        await withCheckedContinuation { waiting.append($0) }
    }

    private func leave() {
        if waiting.isEmpty { running -= 1 } else { waiting.removeFirst().resume() }
    }

    private nonisolated static func shrink(_ data: Data) -> UIImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
        let options = [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceCreateThumbnailWithTransform: true,
                       kCGImageSourceShouldCacheImmediately: true, kCGImageSourceThumbnailMaxPixelSize: 1000] as CFDictionary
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
        guard let value, let player = model.link.player?.id else { image = nil; return }
        if let known = model.artwork.cached(value, player: player) { image = known; return }
        image = nil
        image = await model.artwork.load(value, link: model.link)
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
