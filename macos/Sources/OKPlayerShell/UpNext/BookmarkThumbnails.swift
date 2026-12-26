import AppKit
import COKPCore
import ImageIO
import UniformTypeIdentifiers

/// Headless off-main-thread thumbnail decoder and cache for persistent bookmark markers.
/// Disk writes are gated off while Private Session is active, and stale decodes from a
/// previous source are dropped on completion.
final class BookmarkThumbnails: @unchecked Sendable {
    static let pixelWidth = 160
    static let pixelHeight = 90

    private let queue = DispatchQueue(label: "uk.oklabs.ok-player.bookmark-thumbnails", qos: .utility)
    private let images = NSCache<NSString, NSImage>()
    private let lock = NSLock()
    private var directory: URL?
    private var isPrivate = false
    private var allowPersistence = true
    private var activeSource: String?
    private var generation: UInt64 = 0

    private let isOnNetwork: @Sendable (String) -> Bool

    init(directory: URL? = nil, isOnNetwork: @escaping @Sendable (String) -> Bool = PosterDecodes.isOnNetwork) {
        self.directory = directory
        self.isOnNetwork = isOnNetwork
        images.countLimit = 96
    }

    func setCacheDirectory(_ url: URL?) {
        lock.withLock { directory = url }
    }

    func setPrivate(_ value: Bool) {
        lock.withLock {
            guard value != isPrivate else { return }
            isPrivate = value
            generation &+= 1
            images.removeAllObjects()
        }
    }

    func setActiveSource(_ path: String?, persist: Bool = true) {
        lock.withLock {
            guard activeSource != path || allowPersistence != persist else { return }
            if !allowPersistence { images.removeAllObjects() }
            activeSource = path
            allowPersistence = persist
            generation &+= 1
        }
    }

    func cachedImage(path: String, time: Double) -> NSImage? {
        guard let key = cacheKey(path: path, time: time) else { return nil }
        return images.object(forKey: key as NSString)
    }

    func request(path: String, time: Double, completion: @escaping @MainActor (NSImage?) -> Void) {
        guard Self.cacheMillis(for: time) != nil else {
            DispatchQueue.main.async { completion(nil) }
            return
        }
        let expected = lock.withLock { (source: activeSource, generation: generation) }
        guard expected.source == path else { return }
        queue.async { [weak self] in
            guard let self else { return }
            let image = self.resolve(path: path, time: time, expectedGeneration: expected.generation)
            DispatchQueue.main.async {
                let current = self.lock.withLock { (source: self.activeSource, generation: self.generation) }
                guard current.source == path, current.generation == expected.generation else { return }
                completion(image)
            }
        }
    }

    private func fingerprint(_ path: String) -> String? {
        // These belong to the film that plays, and would take the line from it.
        guard !isOnNetwork(path) else { return nil }
        var key = [CChar](repeating: 0, count: 17)
        let length = UInt(key.count)
        guard path.withCString({ okp_history_poster_key($0, &key, length) }) else { return nil }
        return String(cString: key)
    }

    /// Checked conversion from finite nonnegative seconds to `Int64` milliseconds.
    /// Returns `nil` for negative, non-finite, or out-of-range timestamps instead of trapping.
    static func cacheMillis(for time: Double) -> Int64? {
        guard time.isFinite, time >= 0 else { return nil }
        let rounded = (time * 1000.0).rounded()
        guard rounded.isFinite, rounded >= 0 else { return nil }
        return Int64(exactly: rounded == 0 ? 0 : rounded)
    }

    func cacheKey(path: String, time: Double) -> String? {
        guard let fp = fingerprint(path), let millis = Self.cacheMillis(for: time) else { return nil }
        return "\(fp)-\(millis)"
    }

    private func resolve(path: String, time: Double, expectedGeneration: UInt64) -> NSImage? {
        let (cacheDir, privateNow, currentGen) = lock.withLock {
            (allowPersistence ? directory : nil, isPrivate, generation)
        }
        guard currentGen == expectedGeneration, let key = cacheKey(path: path, time: time) else { return nil }
        let nsKey = key as NSString
        if let cached = images.object(forKey: nsKey) { return cached }

        let fileURL = cacheDir?.appendingPathComponent("bookmark-\(key).png")
        let saved = fileURL.flatMap { CGImageSourceCreateWithURL($0 as CFURL, nil) }
            .flatMap { CGImageSourceCreateImageAtIndex($0, 0, nil) }
        var turned: Bool?
        if let fileURL, saved != nil, !privateNow, UprightPicture.isUnchecked(fileURL, of: path) {
            turned = UprightPicture.isTurned(path)
        }
        // An old picture on its side is made again, and serves on if that fails.
        let made = saved == nil || turned == true ? decode(path: path, time: time) : nil
        guard let cgImage = made ?? saved else { return nil }
        let image = NSImage(cgImage: cgImage, size: NSSize(width: 56, height: 32))
        let canPersist = lock.withLock { !isPrivate && generation == expectedGeneration }
        if !privateNow && canPersist, let cacheDir, let fileURL {
            if let made, let png = pngData(made) {
                try? FileManager.default.createDirectory(at: cacheDir, withIntermediateDirectories: true)
                if (try? png.write(to: fileURL, options: .atomic)) != nil { UprightPicture.markChecked(fileURL) }
            } else if turned == false {
                UprightPicture.markChecked(fileURL)
            }
        }
        // A decode may have overlapped a source or privacy change. Never
        // reinsert its image into a cache that the panel has already cleared.
        lock.withLock {
            if generation == expectedGeneration { images.setObject(image, forKey: nsKey) }
        }
        return image
    }

    private func decode(path: String, time: Double) -> CGImage? {
        Self.decodeFrame { pixels, count in
            path.withCString { okp_media_frame_decode($0, time, pixels, count) }
        }
    }

    /// The opaque Direct Play handle never goes through the file decoder,
    /// fingerprinting or disk cache. Rust resolves it against the live stream.
    static func requestJellyfinFrame(location: String, start: Double, end: Double,
                                    completion: @escaping @MainActor (NSImage?) -> Void) {
        DispatchQueue.global(qos: .utility).async {
            let image = decodeFrame { pixels, count in
                guard !location.utf8.contains(0) else { return false }
                return location.withCString { okp_jellyfin_chapter_frame($0, start, end, pixels, count) }
            }
            DispatchQueue.main.async {
                completion(image.map { NSImage(cgImage: $0, size: NSSize(width: 80, height: 45)) })
            }
        }
    }

    /// Both frame APIs return tightly packed 160 × 90 BGRx.
    private static func decodeFrame(_ fill: (UnsafeMutablePointer<UInt8>?, UInt) -> Bool) -> CGImage? {
        let width = pixelWidth
        let height = pixelHeight
        var pixels = Data(count: width * height * 4)
        let count = UInt(pixels.count)
        let ok = pixels.withUnsafeMutableBytes { buffer in
            fill(buffer.bindMemory(to: UInt8.self).baseAddress, count)
        }
        guard ok, let provider = CGDataProvider(data: pixels as CFData),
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
