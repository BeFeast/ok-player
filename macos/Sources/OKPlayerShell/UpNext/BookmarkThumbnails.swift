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
    private var activeSource: String?
    private var generation: UInt64 = 0

    init(directory: URL? = nil) {
        self.directory = directory
        images.countLimit = 96
    }

    func setCacheDirectory(_ url: URL?) {
        lock.withLock { directory = url }
    }

    func setPrivate(_ value: Bool) {
        lock.withLock {
            guard value != isPrivate else { return }
            isPrivate = value
        }
    }

    func setActiveSource(_ path: String?) {
        lock.withLock {
            guard activeSource != path else { return }
            activeSource = path
            generation &+= 1
        }
    }

    func cachedImage(path: String, time: Double) -> NSImage? {
        guard let key = cacheKey(path: path, time: time) else { return nil }
        return images.object(forKey: key as NSString)
    }

    func request(path: String, time: Double, completion: @escaping @MainActor (NSImage?) -> Void) {
        guard time.isFinite, time >= 0 else {
            DispatchQueue.main.async { completion(nil) }
            return
        }
        let expected = lock.withLock { (source: activeSource, generation: generation) }
        guard expected.source == path else { return }
        if let cached = cachedImage(path: path, time: time) {
            DispatchQueue.main.async { completion(cached) }
            return
        }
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

    private static func isNetworkURL(_ path: String) -> Bool {
        path.hasPrefix("http://") || path.hasPrefix("https://")
    }

    private func fingerprint(_ path: String) -> String? {
        var key = [CChar](repeating: 0, count: 17)
        let length = UInt(key.count)
        if path.withCString({ okp_history_poster_key($0, &key, length) }) {
            return String(cString: key)
        }
        guard Self.isNetworkURL(path) else { return nil }
        // Stable FNV-1a 64-bit hex fingerprint for in-memory caching of stream URL thumbnails.
        var hash: UInt64 = 0xcbf29ce484222325
        for byte in path.utf8 {
            hash ^= UInt64(byte)
            hash &*= 0x100000001b3
        }
        return String(format: "u%016llx", hash)
    }

    private func cacheKey(path: String, time: Double) -> String? {
        guard let fp = fingerprint(path) else { return nil }
        let millis = Int64((time * 1000.0).rounded())
        return "\(fp)-\(millis)"
    }

    private func resolve(path: String, time: Double, expectedGeneration: UInt64) -> NSImage? {
        guard let key = cacheKey(path: path, time: time) else { return nil }
        let nsKey = key as NSString
        if let cached = images.object(forKey: nsKey) { return cached }

        let (cacheDir, privateNow, currentGen) = lock.withLock { (directory, isPrivate, generation) }
        guard currentGen == expectedGeneration else { return nil }

        let isNetwork = Self.isNetworkURL(path)
        let fileURL = isNetwork ? nil : cacheDir?.appendingPathComponent("bookmark-\(key).png")
        if let fileURL, let source = CGImageSourceCreateWithURL(fileURL as CFURL, nil),
           let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil) {
            let image = NSImage(cgImage: cgImage, size: NSSize(width: 56, height: 32))
            images.setObject(image, forKey: nsKey)
            return image
        }

        guard let cgImage = decode(path: path, time: time) else { return nil }
        let image = NSImage(cgImage: cgImage, size: NSSize(width: 56, height: 32))
        let canPersist = !isNetwork && lock.withLock { !isPrivate && generation == expectedGeneration }
        if !privateNow && canPersist, let cacheDir, let fileURL, let png = pngData(cgImage) {
            try? FileManager.default.createDirectory(at: cacheDir, withIntermediateDirectories: true)
            try? png.write(to: fileURL, options: .atomic)
        }
        images.setObject(image, forKey: nsKey)
        return image
    }

    private func decode(path: String, time: Double) -> CGImage? {
        let width = Self.pixelWidth
        let height = Self.pixelHeight
        var pixels = Data(count: width * height * 4)
        let count = UInt(pixels.count)
        let ok = path.withCString { cPath in
            pixels.withUnsafeMutableBytes { buffer in
                okp_media_frame_decode(cPath, time, buffer.bindMemory(to: UInt8.self).baseAddress, count)
            }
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
