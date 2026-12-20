import AppKit
import ImageIO
import UniformTypeIdentifiers

/// The plain-text editor accepts one raster attachment per paste through AppKit's normal Paste action.
/// Keep text insertion and undo with NSTextView, and only read images on an explicit paste.
@MainActor
final class FeedbackDescriptionView: NSTextView {
    var attach: ((Data?) -> Void)?

    override var readablePasteboardTypes: [NSPasteboard.PasteboardType] {
        [.fileURL] + FeedbackImage.pasteTypes + super.readablePasteboardTypes
    }

    override func readSelection(from pboard: NSPasteboard, type: NSPasteboard.PasteboardType) -> Bool {
        guard isEditable else { return false }
        guard type == .fileURL || FeedbackImage.pasteTypes.contains(type) else {
            return super.readSelection(from: pboard, type: type)
        }
        attach?(FeedbackImage.pastedPNG(from: pboard, type: type))
        return true
    }
}

enum FeedbackImage {
    static let maximumCount = 4
    private static let inputLimit = 64 * 1024 * 1024
    static let byteLimit = 8 * 1024 * 1024
    private static let types: [UTType] = [.png, .tiff, .jpeg, .heic, .heif, .gif, .bmp, .webP]
    static let pasteTypes = types.map { NSPasteboard.PasteboardType($0.identifier) }

    @MainActor
    static func pastedPNG(from board: NSPasteboard, type: NSPasteboard.PasteboardType) -> Data? {
        // Do not read a path from ordinary text, open a network URL, or attach a Finder icon.
        guard board.pasteboardItems?.count == 1 else { return nil }
        let source: CGImageSource?
        if type == .fileURL {
            guard let text = board.string(forType: type), let url = URL(string: text),
                  url.isFileURL, url.host == nil || url.host == "" || url.host == "localhost",
                  let attributes = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey]),
                  let size = attributes.fileSize, size <= inputLimit,
                  attributes.isRegularFile == true, attributes.isSymbolicLink != true else { return nil }
            source = CGImageSourceCreateWithURL(url as CFURL, nil)
        } else {
            guard let data = board.data(forType: type), data.count <= inputLimit else { return nil }
            source = CGImageSourceCreateWithData(data as CFData, nil)
        }
        guard let source, let identifier = CGImageSourceGetType(source),
              types.contains(where: { $0.identifier == identifier as String }),
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int,
              let height = properties[kCGImagePropertyPixelHeight] as? Int,
              width > 0, height > 0 else { return nil }
        let scale = min(1, sqrt(1_500_000 / (Double(width) * Double(height))))
        let edge = max(1, Int((Double(max(width, height)) * scale).rounded(.down)))
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: min(4096, edge),
        ]
        guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else { return nil }
        return png(image)
    }

    static func preview(_ data: Data) -> NSImage? {
        guard data.count <= byteLimit, let source = CGImageSourceCreateWithData(data as CFData, nil),
              let identifier = CGImageSourceGetType(source), identifier as String == UTType.png.identifier,
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int,
              let height = properties[kCGImagePropertyPixelHeight] as? Int,
              (1...4096).contains(width), (1...4096).contains(height) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: min(192, max(width, height)),
        ]
        guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else { return nil }
        return NSImage(cgImage: image, size: .zero)
    }

    /// A fresh bitmap strips file metadata and keeps even a 16-bit source within the PNG budget.
    static func png(_ image: CGImage) -> Data? {
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(data: nil, width: image.width, height: image.height, bitsPerComponent: 8,
                                      bytesPerRow: 0, space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        guard let bitmap = context.makeImage(),
              let data = NSBitmapImageRep(cgImage: bitmap).representation(using: .png, properties: [:]),
              data.count <= byteLimit else { return nil }
        return data
    }
}
