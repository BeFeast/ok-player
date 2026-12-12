import AppKit
import COKPCore
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// One decoder and cache for both history surfaces. Disk and media access runs
/// serially off the main thread, with stale and private writes gated at commit.
final class HistoryPosters: @unchecked Sendable {
    private let queue: DispatchQueue
    private let images = NSCache<NSString, CGImage>()
    private let retryAfter = NSCache<NSString, NSDate>()
    private let lock = NSLock()
    private var isPrivate = false
    private var generation: UInt64 = 0
    private let directory: URL?
    /// The session's cache directory, under which the URL posters live.
    private let urlPosterRoot: URL?
    private let canDecode: Bool

    init(directory: URL? = nil, urlPosterRoot: URL? = nil, canDecode: Bool = true,
         queue: DispatchQueue = DispatchQueue(label: "uk.oklabs.ok-player.history-posters", qos: .utility)) {
        self.queue = queue
        self.directory = directory
        self.urlPosterRoot = urlPosterRoot
        self.canDecode = canDecode
        images.totalCostLimit = 24 * 1024 * 1024
        retryAfter.countLimit = 128
    }

    func setPrivate(_ value: Bool) {
        lock.withLock {
            guard value != isPrivate else { return }
            isPrivate = value
            generation &+= 1
        }
    }

    func evict(path: String) {
        guard let key = fingerprint(path) else { return }
        let identity = key as NSString
        lock.withLock {
            generation &+= 1
            images.removeObject(forKey: identity)
            retryAfter.removeObject(forKey: identity)
        }
        queue.async { [directory] in
            guard let url = directory?.appendingPathComponent(key).appendingPathExtension("png") else { return }
            try? FileManager.default.removeItem(at: url)
        }
    }

    func clear() {
        lock.withLock {
            generation &+= 1
            images.removeAllObjects()
            retryAfter.removeAllObjects()
        }
        queue.async { [directory] in
            guard let directory,
                  let items = try? FileManager.default.contentsOfDirectory(at: directory,
                                                                           includingPropertiesForKeys: nil) else {
                return
            }
            for item in items where item.pathExtension == "png" {
                try? FileManager.default.removeItem(at: item)
            }
        }
    }

    private func fingerprint(_ path: String) -> String? {
        var key = [CChar](repeating: 0, count: 17)
        let length = UInt(key.count)
        guard path.withCString({ okp_history_poster_key($0, &key, length) }) else { return nil }
        return String(cString: key)
    }

    func image(for entry: HistoryEntry, privateSession: Bool) async -> CGImage? {
        guard entry.isAvailable else { return nil }
        switch entry.source.kind {
        case .local:
            return await image(path: entry.source.location, duration: entry.duration, privateSession: privateSession)
        case .url:
            return await urlImage(entry.source.location)
        }
    }

    /// The poster the session cached for an online source (the page thumbnail, or a frame
    /// captured while it played). Lookup only: the shell never fetches it, and a miss is
    /// looked up again on the next render.
    func urlImage(_ url: String) async -> CGImage? {
        guard !Task.isCancelled, let root = urlPosterRoot,
              let relative = urlPosterPath(url) else { return nil }
        return await withCheckedContinuation { reply in
            queue.async {
                let identity = relative as NSString
                if let cached = self.images.object(forKey: identity) {
                    reply.resume(returning: cached)
                    return
                }
                let file = root.appendingPathComponent(relative)
                guard let source = CGImageSourceCreateWithURL(file as CFURL, nil),
                      let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
                    reply.resume(returning: nil)
                    return
                }
                self.images.setObject(image, forKey: identity, cost: image.bytesPerRow * image.height)
                reply.resume(returning: image)
            }
        }
    }

    /// Where the poster of `url` is cached, relative to the session's cache directory.
    func urlPosterPath(_ url: String) -> String? {
        var path = [CChar](repeating: 0, count: 99)
        let length = UInt(path.count)
        guard url.withCString({ okp_history_url_poster_path($0, &path, length) }) else { return nil }
        return String(cString: path)
    }

    /// The poster of a local video: the history shelf's entries and the Now Playing artwork
    /// of the open file share the decoder and the cache.
    func image(path: String, duration: Double, privateSession: Bool) async -> CGImage? {
        guard !Task.isCancelled else { return nil }
        let cancelled = PosterCancellation()
        let allowed = lock.withLock { isPrivate || privateSession || !canDecode ? nil : generation }
        return await withTaskCancellationHandler {
            await withCheckedContinuation { reply in
                queue.async {
                    let image = cancelled.isCancelled ? nil : self.resolve(
                        path: path, duration: duration, generation: allowed, cancelled: cancelled)
                    reply.resume(returning: image)
                }
            }
        } onCancel: {
            cancelled.cancel()
        }
    }

    private func resolve(path: String, duration: Double, generation: UInt64?,
                         cancelled: PosterCancellation) -> CGImage? {
        guard let key = fingerprint(path) else { return nil }
        let identity = key as NSString
        if let cached = images.object(forKey: identity) { return cached }
        let url = directory?.appendingPathComponent(key).appendingPathExtension("png")
        if let url, let source = CGImageSourceCreateWithURL(url as CFURL, nil),
           let cached = CGImageSourceCreateImageAtIndex(source, 0, nil) {
            images.setObject(cached, forKey: identity, cost: cached.bytesPerRow * cached.height)
            return cached
        }
        let retryDate = retryAfter.object(forKey: identity).map { $0 as Date } ?? .distantPast
        guard let generation, lock.withLock({ !isPrivate && generation == self.generation }),
              !cancelled.isCancelled, retryDate < Date() else {
            return nil
        }
        guard let decoded = decode(path: path, duration: duration) else {
            retryAfter.setObject(Date().addingTimeInterval(15) as NSDate, forKey: identity)
            return nil
        }
        guard fingerprint(path) == key, !cancelled.isCancelled else { return nil }
        let png = url == nil ? nil : pngData(decoded)
        return lock.withLock {
            guard !isPrivate, generation == self.generation, !cancelled.isCancelled else { return nil }
            if let directory, let url, let png {
                try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                try? png.write(to: url, options: .atomic)
            }
            images.setObject(decoded, forKey: identity, cost: decoded.bytesPerRow * decoded.height)
            return decoded
        }
    }

    private func decode(path: String, duration: Double) -> CGImage? {
        let width = 384
        let height = 216
        var pixels = Data(count: width * height * 4)
        let count = UInt(pixels.count)
        let decoded = path.withCString { path in
            pixels.withUnsafeMutableBytes { buffer in
                okp_history_poster_decode(path, duration, buffer.bindMemory(to: UInt8.self).baseAddress, count)
            }
        }
        guard decoded, let provider = CGDataProvider(data: pixels as CFData),
              let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        let format = CGBitmapInfo.byteOrder32Little.union(CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue))
        return CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32,
                       bytesPerRow: width * 4, space: colorSpace, bitmapInfo: format, provider: provider,
                       decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    }

    private func pngData(_ image: CGImage) -> Data? {
        let data = NSMutableData()
        guard let writer = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(writer, image, nil)
        return CGImageDestinationFinalize(writer) ? data as Data : nil
    }
}

private final class PosterCancellation: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false

    var isCancelled: Bool { lock.withLock { cancelled } }
    func cancel() { lock.withLock { cancelled = true } }
}

struct HistoryPoster: View {
    let entry: HistoryEntry
    let posters: HistoryPosters
    let privateSession: Bool
    let width: CGFloat
    let height: CGFloat
    var spotlight = false
    @State private var loaded: (key: Artwork, image: CGImage)?
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var scheme

    private struct Artwork: Equatable {
        let id: String
        let revision: Int64
        let available: Bool
    }

    private struct Request: Equatable {
        let artwork: Artwork
        let privateSession: Bool
    }

    var body: some View {
        // A privacy change cancels the old request but does not invalidate
        // the still already on screen. Never show it for a different entry.
        let artwork = Artwork(id: entry.id, revision: entry.updatedAtUnix, available: entry.isAvailable)
        let picture = loaded?.key == artwork ? loaded?.image : nil
        let mask = RoundedRectangle(cornerRadius: spotlight ? 16 : width > 85 ? 10 : 6, style: .continuous)
        Color.clear
            .frame(width: width, height: height)
            .overlay {
                if let picture {
                    Image(decorative: picture, scale: 1)
                        .resizable()
                        .scaledToFill()
                        .opacity(entry.state == .finished ? 0.68 : 1)
                        .historyBounds("poster:\(entry.id)")
                } else {
                    LinearGradient(colors: [Color.accentColor.opacity(0.17), Color.primary.opacity(0.06)],
                                   startPoint: .topLeading, endPoint: .bottomTrailing)
                    Image(systemName: entry.isAvailable ? (entry.hasKaraoke ? "music.mic" : "film") : "exclamationmark.triangle")
                        .font(.system(size: spotlight ? 40 : width >= 100 ? 22 : 12, weight: .light))
                        .foregroundStyle(.secondary)
                }
            }
            .overlay(alignment: .bottom) {
                if entry.state == .progress {
                    WatchedBar(fraction: entry.progress)
                        .historyBounds("progress:\(entry.id)")
                        .padding(.horizontal, spotlight ? 14 : 6)
                        .padding(.bottom, spotlight ? 7 : WatchedBar.inset)
                        .shadow(color: .black.opacity(0.3), radius: 1)
                }
            }
            .clipShape(mask)
            .overlay(mask.strokeBorder(.primary.opacity(0.09), lineWidth: 0.5))
            .background {
                // Diffuse light from the same decoded still. No extra media read,
                // no stored image and no crossfade from a previous session.
                if spotlight, !privateSession, !reduceTransparency, let picture {
                    Image(decorative: picture, scale: 1)
                        .resizable()
                        .saturation(1.6)
                        .blur(radius: 32)
                        .opacity(scheme == .dark ? 0.6 : 0.42)
                        .offset(y: 7)
                        .allowsHitTesting(false)
                }
            }
            .accessibilityHidden(true)
            .task(id: Request(artwork: artwork, privateSession: privateSession)) {
                let resolved = await posters.image(for: entry, privateSession: privateSession)
                guard !Task.isCancelled else { return }
                loaded = resolved.map { (key: artwork, image: $0) }
            }
    }
}
