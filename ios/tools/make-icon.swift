// Draws the app icon from brand/ok-player-mark.svg and brand/palette.json.
//
//     swift tools/make-icon.swift        (from the ios folder, on macOS)
//
// The PNG files are checked in, so a normal build does not need this.
import AppKit

let root = URL(fileURLWithPath: FileManager.default.currentDirectoryPath).deletingLastPathComponent()
let palette = try JSONSerialization.jsonObject(with: Data(contentsOf: root.appending(path: "brand/palette.json"))) as! [String: Any]
let svg = try String(contentsOf: root.appending(path: "brand/ok-player-mark.svg"), encoding: .utf8)
let icon = URL(fileURLWithPath: "App/Assets.xcassets/AppIcon.appiconset")
let side = 1024

func colour(_ table: String, _ role: String) -> NSColor {
    let hex = (palette[table] as! [String: String])[role]!.dropFirst()
    let value = Int(hex, radix: 16)!
    return NSColor(srgbRed: CGFloat(value >> 16 & 255) / 255, green: CGFloat(value >> 8 & 255) / 255, blue: CGFloat(value & 255) / 255, alpha: 1)
}

func draw(_ name: String, from top: NSColor, to bottom: NSColor, mark: String) throws {
    // An iOS icon must not have an alpha channel.
    let context = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0,
                            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
    NSGradient(starting: top, ending: bottom)!.draw(in: NSRect(x: 0, y: 0, width: side, height: side), angle: -90)
    let image = NSImage(data: Data(mark.utf8))!
    let width = CGFloat(side) * 0.74, height = width * 96 / 124
    image.draw(in: NSRect(x: (CGFloat(side) - width) / 2, y: (CGFloat(side) - height) / 2, width: width, height: height))
    let png = NSBitmapImageRep(cgImage: context.makeImage()!).representation(using: .png, properties: [:])!
    try png.write(to: icon.appending(path: name))
}

try draw("Icon.png", from: colour("light", "surface"), to: colour("light", "selected"), mark: svg)
// The mark's blue is too dark on the dark canvas, so the dark icon uses the dark theme's link colour.
let bright = svg.replacingOccurrences(of: "#2563EB", with: "#38BDF8").replacingOccurrences(of: "#173D92", with: "#2563EB")
try draw("Icon-dark.png", from: colour("dark", "surfaceRaised"), to: colour("dark", "canvas"), mark: bright)
