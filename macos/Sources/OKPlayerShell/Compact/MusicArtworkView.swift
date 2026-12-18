import AppKit
import AVFoundation
import ImageIO
import QuartzCore

final class MusicArtworkView: NSView {
    private let art = MusicCover()
    private let placeholder = NSImageView()
    private var drifts = false
    var onArtworkChanged: ((CGImage?) -> Void)?
    var hasImage: Bool { art.image != nil }

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 18
        layer?.cornerCurve = .continuous
        layer?.masksToBounds = true
        art.wantsLayer = true
        addSubview(art)
        placeholder.image = NSImage(systemSymbolName: "music.note", accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(pointSize: 42, weight: .regular))
        placeholder.contentTintColor = .secondaryLabelColor
        addSubview(placeholder)
        setAccessibilityElement(true)
        setAccessibilityRole(.image)
        show(nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func layout() {
        super.layout()
        art.frame = bounds
        let side = min(64, bounds.width * 0.55)
        placeholder.frame = NSRect(x: bounds.midX - side / 2, y: bounds.midY - side / 2,
                                   width: side, height: side)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard !hasImage else { return }
        NSColor.controlBackgroundColor.setFill()
        dirtyRect.fill()
    }

    func show(_ image: CGImage?) {
        resetMotion()
        if hasImage != (image != nil) { superview?.needsLayout = true }
        art.image = image
        onArtworkChanged?(image)
        art.isHidden = image == nil
        placeholder.isHidden = image != nil
        setAccessibilityLabel(image == nil ? "Artwork unavailable" : "Album artwork")
        needsDisplay = true
    }

    func updateMotion(playing: Bool, reduceMotion: Bool) {
        guard hasImage, !reduceMotion, let art = art.layer else { resetMotion(); return }
        guard playing != drifts else { return }
        drifts = playing
        let now = CACurrentMediaTime()
        if playing {
            let start = art.timeOffset
            art.speed = 1
            art.timeOffset = 0
            art.beginTime = now - start
            if art.animation(forKey: "artwork-drift") == nil {
                let animation = CABasicAnimation(keyPath: "transform.scale")
                animation.fromValue = 1
                animation.toValue = 1.06
                animation.duration = 22
                animation.autoreverses = true
                animation.repeatCount = .infinity
                animation.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                art.add(animation, forKey: "artwork-drift")
            }
        } else {
            art.timeOffset = art.convertTime(now, from: nil)
            art.speed = 0
        }
    }

    private func resetMotion() {
        guard let art = art.layer, art.animation(forKey: "artwork-drift") != nil else { return }
        art.removeAnimation(forKey: "artwork-drift")
        art.speed = 1
        art.timeOffset = 0
        art.beginTime = 0
        drifts = false
    }
}

/// Diffuse the embedded cover into the space around it. Keep just nine
/// pixels for the backdrop and clear those at the same time as the cover.
final class MusicBackdrop: NSView {
    private var sample: CGImage?

    func show(_ cover: CGImage?) {
        sample = nil
        defer { needsDisplay = true }
        guard let cover, let context = CGContext(data: nil, width: 3, height: 3, bitsPerComponent: 8,
            bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return }
        context.interpolationQuality = .high
        context.draw(cover, in: CGRect(x: 0, y: 0, width: 3, height: 3))
        sample = context.makeImage()
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let sample, let context = NSGraphicsContext.current?.cgContext else { return }
        context.saveGState()
        context.setAlpha(0.40)
        context.interpolationQuality = .high
        context.draw(sample, in: bounds)
        context.restoreGState()
        let base = NSColor.windowBackgroundColor
        NSGradient(starting: base, ending: base.withAlphaComponent(0))?
            .draw(from: NSPoint(x: bounds.midX, y: bounds.height * 0.36),
                  to: NSPoint(x: bounds.midX, y: bounds.height * 0.85),
                  options: [.drawsBeforeStartingLocation, .drawsAfterEndingLocation])
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

private final class MusicCover: NSView {
    var image: CGImage? { didSet { needsDisplay = true } }

    override func draw(_ dirtyRect: NSRect) {
        guard let image, let context = NSGraphicsContext.current?.cgContext else { return }
        let scale = max(bounds.width / CGFloat(image.width), bounds.height / CGFloat(image.height))
        let size = CGSize(width: CGFloat(image.width) * scale, height: CGFloat(image.height) * scale)
        context.draw(image, in: CGRect(x: bounds.midX - size.width / 2, y: bounds.midY - size.height / 2,
                                       width: size.width, height: size.height))
    }
}

/// Compact and Now Playing use the active profile's poster store. A video
/// can look like audio until its first frame, so check the core's file types
/// before requesting audio artwork without a duration.
struct MusicArtworkLoader {
    let posters: HistoryPosters
    let audioExtensions: [String]

    func load(_ source: MediaSource, privateSession: Bool) async -> CGImage? {
        let path = source.location
        guard !privateSession, source.kind == .local,
              audioExtensions.contains((path as NSString).pathExtension.lowercased()),
              let preview = await posters.cachedPreview(path: path, mounted: nil),
              !Task.isCancelled else { return nil }
        if let image = preview.image { return image }
        // Keep native-resolution embedded pictures, including tags AVFoundation
        // understands beyond the core's bounded metadata reader.
        if let embedded = await EmbeddedMusicArtwork.load(source) {
            guard !Task.isCancelled,
                  await posters.cachedPreview(path: path, mounted: nil)?.key == preview.key else { return nil }
            return embedded
        }
        return await posters.image(path: path, duration: 0, privateSession: privateSession)
    }
}

enum EmbeddedMusicArtwork {
    /// AVFoundation supplies the local file's native artwork metadata.
    /// Downsampling caps the decoded image size regardless of the original.
    static func load(_ source: MediaSource) async -> CGImage? {
        guard source.kind == .local else { return nil }
        let asset = AVURLAsset(url: URL(fileURLWithPath: source.location))
        guard let metadata = try? await asset.load(.commonMetadata) else { return nil }
        for item in AVMetadataItem.metadataItems(from: metadata, filteredByIdentifier: .commonIdentifierArtwork) {
            guard !Task.isCancelled, let data = try? await item.load(.dataValue),
                  data.count <= 24 * 1024 * 1024,
                  let imageSource = CGImageSourceCreateWithData(data as CFData, nil) else { continue }
            let options: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceThumbnailMaxPixelSize: 1200,
            ]
            if let image = CGImageSourceCreateThumbnailAtIndex(imageSource, 0, options as CFDictionary) {
                return image
            }
        }
        return nil
    }
}
