import CoreGraphics
import Foundation
import ImageIO
import SwiftUI

/// The light a picture gives the room: its mean colour in OKLCH. Worked out once for each picture.
struct CinemaLight: Equatable {
    /// How far the viewer has gone into the room: the overview, a library, an open title.
    enum Depth: Int { case overview, library, title }

    var lightness: Double
    var chroma: Double
    /// In degrees.
    var hue: Double

    static let dim = CinemaLight(lightness: 0.3, chroma: 0, hue: 70)

    /// The walls. They take a trace of the picture's colour and get darker on the way in.
    func wall(_ depth: Depth, dark: Bool) -> Color {
        dark
            ? Self.color([0.225, 0.2, 0.17][depth.rawValue] + lightness * 0.045, min(chroma * 0.28, 0.032), hue)
            : Self.color([0.95, 0.93, 0.905][depth.rawValue] + (lightness - 0.5) * 0.02, min(chroma * 0.12, 0.016), hue)
    }

    /// What is chosen, and how far it was watched.
    func lit(dark: Bool) -> Color {
        dark ? Self.color(0.84, min(chroma * 0.8, 0.11), hue) : Self.color(0.44, min(chroma * 0.8, 0.1), hue)
    }

    /// The spine of an album, dark enough to stand beside its cover.
    var spine: Color { Self.color(min(0.5, max(0.3, lightness)), min(chroma, 0.11), hue) }

    private static func color(_ lightness: Double, _ chroma: Double, _ hue: Double) -> Color {
        let (red, green, blue) = Self.rgb(lightness, chroma, hue)
        return Color(.sRGB, red: red, green: green, blue: blue)
    }

    static func rgb(_ lightness: Double, _ chroma: Double, _ hue: Double) -> (Double, Double, Double) {
        let a = chroma * cos(hue * .pi / 180), b = chroma * sin(hue * .pi / 180)
        let l = pow(lightness + 0.3963377774 * a + 0.2158037573 * b, 3)
        let m = pow(lightness - 0.1055613458 * a - 0.0638541728 * b, 3)
        let s = pow(lightness - 0.0894841775 * a - 1.2914855480 * b, 3)
        func encoded(_ value: Double) -> Double {
            let value = min(1, max(0, value))
            return value <= 0.0031308 ? 12.92 * value : 1.055 * pow(value, 1 / 2.4) - 0.055
        }
        return (encoded(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
                encoded(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
                encoded(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s))
    }

    /// Mean of 8-bit sRGB pixels with four bytes each.
    static func mean(of pixels: [UInt8]) -> CinemaLight {
        var lightness = 0.0, a = 0.0, b = 0.0, count = 0.0
        for index in stride(from: 0, to: pixels.count - 3, by: 4) {
            func linear(_ byte: UInt8) -> Double {
                let value = Double(byte) / 255
                return value <= 0.04045 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4)
            }
            let red = linear(pixels[index]), green = linear(pixels[index + 1]), blue = linear(pixels[index + 2])
            let l = cbrt(0.4122214708 * red + 0.5363325363 * green + 0.0514459929 * blue)
            let m = cbrt(0.2119034982 * red + 0.6806995451 * green + 0.1073969566 * blue)
            let s = cbrt(0.0883024619 * red + 0.2817188376 * green + 0.6299787005 * blue)
            lightness += 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s
            a += 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s
            b += 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s
            count += 1
        }
        guard count > 0 else { return .dim }
        (lightness, a, b) = (lightness / count, a / count, b / count)
        let hue = atan2(b, a) * 180 / .pi
        return CinemaLight(lightness: lightness, chroma: (a * a + b * b).squareRoot(), hue: hue < 0 ? hue + 360 : hue)
    }

    init(lightness: Double, chroma: Double, hue: Double) {
        (self.lightness, self.chroma, self.hue) = (lightness, chroma, hue)
    }

    init(_ image: CGImage) { self = Self.mean(of: CinemaPicture.pixels(of: image, width: 24, height: 24)) }
}

/// A decoded picture with what the room needs of it.
struct CinemaPicture {
    let image: CGImage
    let light: CinemaLight
    /// The lower part of the picture out of focus, as it falls on the wall under the screen. Small, and
    /// stretched when it is drawn: nothing is blurred again with each frame.
    let spill: CGImage?

    var aspect: CGFloat { CGFloat(image.width) / CGFloat(max(1, image.height)) }

    /// Decodes and measures. Call it away from the main thread. `side`: no longer than this.
    static func make(_ data: Data, side: Int = 1920) -> CinemaPicture? {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceThumbnailMaxPixelSize: side,
            kCGImageSourceShouldCacheImmediately: true, kCGImageSourceCreateThumbnailWithTransform: true,
        ]
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else { return nil }
        return CinemaPicture(image: image, light: CinemaLight(image), spill: blurred(image))
    }

    static func pixels(of image: CGImage, width: Int, height: Int, from rect: CGRect? = nil) -> [UInt8] {
        var bytes = [UInt8](repeating: 0, count: width * height * 4)
        bytes.withUnsafeMutableBytes { buffer in
            guard let space = CGColorSpace(name: CGColorSpace.sRGB),
                  let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width * 4, space: space,
                                          bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return }
            context.interpolationQuality = .medium
            let part = rect.flatMap(image.cropping(to:)) ?? image
            context.draw(part, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        return bytes
    }

    /// Two passes of a box over 48 × 16 pixels, upside down, like a reflection.
    private static func blurred(_ image: CGImage) -> CGImage? {
        let width = 48, height = 16
        let lower = CGRect(x: 0, y: CGFloat(image.height) * 0.55, width: CGFloat(image.width),
                           height: CGFloat(image.height) * 0.45)
        var source = pixels(of: image, width: width, height: height, from: lower)
        for _ in 0..<2 {
            var result = source
            for y in 0..<height {
                for x in 0..<width {
                    var sum = (0, 0, 0), count = 0
                    for ny in max(0, y - 2)...min(height - 1, y + 2) {
                        for nx in max(0, x - 4)...min(width - 1, x + 4) {
                            let at = (ny * width + nx) * 4
                            sum = (sum.0 + Int(source[at]), sum.1 + Int(source[at + 1]), sum.2 + Int(source[at + 2]))
                            count += 1
                        }
                    }
                    let at = (y * width + x) * 4
                    result[at] = UInt8(sum.0 / count)
                    result[at + 1] = UInt8(sum.1 / count)
                    result[at + 2] = UInt8(sum.2 / count)
                }
            }
            source = result
        }
        let row = width * 4
        let flipped = (0..<height).reversed().flatMap { source[($0 * row)..<(($0 + 1) * row)] }
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let provider = CGDataProvider(data: Data(flipped) as CFData) else { return nil }
        return CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: row,
                       space: space, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                       provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    }
}
