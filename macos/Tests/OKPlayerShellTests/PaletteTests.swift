import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// The shell's chrome colours come from the generated palette table and follow the
/// appearance they are drawn in.
final class PaletteTests: XCTestCase {
    /// The 0xRRGGBB value `color` resolves to when drawn in the named appearance.
    private func resolved(_ color: NSColor, in name: NSAppearance.Name) throws -> UInt32 {
        let appearance = try XCTUnwrap(NSAppearance(named: name))
        var converted: NSColor?
        appearance.performAsCurrentDrawingAppearance { converted = color.usingColorSpace(.sRGB) }
        let srgb = try XCTUnwrap(converted, "\(color) has no sRGB form")
        let channel = { (value: CGFloat) in UInt32((value * 255).rounded()) }
        return channel(srgb.redComponent) << 16 | channel(srgb.greenComponent) << 8 | channel(srgb.blueComponent)
    }

    func testPlayerIIIIsTheDefaultAndPreservesExistingLightAndAppearanceChoices() throws {
        let name = "test-player-appearance-" + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: name))
        // Registration is process-wide even for a named suite.
        let registration = preferences.volatileDomain(forName: UserDefaults.registrationDomain)
        defer {
            preferences.setVolatileDomain(registration, forName: UserDefaults.registrationDomain)
            preferences.removePersistentDomain(forName: name)
        }
        Riviera.registerDefaults(in: preferences)
        XCTAssertTrue(preferences.bool(forKey: Riviera.key))
        XCTAssertNil(preferences.persistentDomain(forName: name)?[Riviera.key])
        XCTAssertNil(preferences.persistentDomain(forName: name)?[Riviera.azureKey])
        preferences.set(true, forKey: Riviera.azureKey)
        preferences.set(false, forKey: Riviera.key)
        Riviera.registerDefaults(in: preferences)
        XCTAssertFalse(preferences.bool(forKey: Riviera.key))
        XCTAssertTrue(preferences.bool(forKey: Riviera.azureKey))
    }

    func testEveryRoleResolvesToItsLightValueInAquaAndItsDarkValueInDarkAqua() throws {
        let defaults = UserDefaults.standard
        let original = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
        defer { defaults.setVolatileDomain(original, forName: UserDefaults.argumentDomain) }
        var arguments = original
        arguments[Riviera.key] = false
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        // Without a role whose two values differ, the dark half would prove nothing.
        XCTAssertTrue(PaletteRole.allCases.contains { $0.srgb.light != $0.srgb.dark })
        for role in PaletteRole.allCases {
            XCTAssertEqual(try resolved(role.color, in: .aqua), role.srgb.light, "\(role) in light")
            XCTAssertEqual(try resolved(role.color, in: .darkAqua), role.srgb.dark, "\(role) in dark")
        }
    }

    func testAzureLightChangesTheLightSurfaceAndRetainsScope() throws {
        let defaults = UserDefaults.standard
        let original = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
        defer { defaults.setVolatileDomain(original, forName: UserDefaults.argumentDomain) }
        var arguments = original
        arguments["OKPlayerRivieraScope"] = true
        arguments["OKPlayerAzureLight"] = true
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        XCTAssertEqual(try resolved(PaletteRole.canvas.color, in: .aqua), 0xF1F7FF)
        XCTAssertEqual(try resolved(PaletteRole.accent.color, in: .aqua), 0x006AC9)
        XCTAssertEqual(try resolved(PaletteRole.textMuted.color, in: .aqua), 0x405D7B)
        XCTAssertEqual(try resolved(PaletteRole.accent.color, in: .darkAqua), 0xFFD2B2)
        arguments["OKPlayerAzureLight"] = false
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        XCTAssertEqual(try resolved(PaletteRole.accent.color, in: .aqua), 0x006F73)
        arguments["OKPlayerRivieraScope"] = false
        arguments["OKPlayerAzureLight"] = true
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        XCTAssertEqual(try resolved(PaletteRole.accent.color, in: .aqua), PaletteRole.accent.srgb.light)
    }

    func testLocalStudioPairFollowsAppearanceAndLeavesVideoInkLight() throws {
        let defaults = UserDefaults.standard
        let original = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
        defer { defaults.setVolatileDomain(original, forName: UserDefaults.argumentDomain) }
        var arguments = original
        arguments["OKPlayerRivieraScope"] = true
        arguments[Riviera.azureKey] = false
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        let expected: [(PaletteRole, UInt32, UInt32)] = [
            (.canvas, 0xF9FCFB, 0x23152F), (.text, 0x102E3A, 0xFFF8F4),
            (.textMuted, 0x526971, 0xE6D9ED), (.accent, 0x006F73, 0xFFD2B2),
            (.onAccent, 0xFFFFFF, 0x351A20)
        ]
        for (role, light, dark) in expected {
            let swatch = role.color
            XCTAssertEqual(try resolved(swatch, in: .aqua), light)
            XCTAssertEqual(try resolved(swatch, in: .darkAqua), dark)
            XCTAssertEqual(try resolved(swatch, in: .aqua), light)
        }
        XCTAssertEqual(try resolved(PaletteRole.text.overVideo, in: .aqua), PaletteRole.text.srgb.dark)
        let controls = TransportOverlay()
        let play = try XCTUnwrap(controls.playButton.contentTintColor)
        let next = try XCTUnwrap(controls.nextButton.contentTintColor)
        XCTAssertNil(controls.panel.appearance)
        XCTAssertEqual(try resolved(play, in: .aqua), 0xFFFFFF)
        XCTAssertEqual(try resolved(play, in: .darkAqua), 0x351A20)
        XCTAssertEqual(try resolved(next, in: .aqua), 0x102E3A)
        XCTAssertEqual(try resolved(next, in: .darkAqua), 0xFFF8F4)
        arguments["OKPlayerRivieraScope"] = false
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        XCTAssertEqual(try resolved(PaletteRole.accent.color, in: .darkAqua), PaletteRole.accent.srgb.dark)
    }

    override func record(_ issue: XCTIssue) {
        super.record(issue)
        if name.contains("testKaraokeMarker") {
            print("::error::Karaoke contrast, line \(issue.sourceCodeContext.location?.lineNumber ?? 0) — \(issue.compactDescription)")
        }
    }

    @MainActor
    func testKaraokeMarkerRendersTextContrastOnCanvasInBothAppearances() throws {
        func luminance(_ color: NSColor) -> Double {
            func linear(_ component: CGFloat) -> Double {
                let value = Double(component)
                return value <= 0.04045 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4)
            }
            return 0.2126 * linear(color.redComponent) + 0.7152 * linear(color.greenComponent)
                + 0.0722 * linear(color.blueComponent)
        }
        @MainActor
        func renderedContrast<Content: View>(_ content: Content, in scheme: ColorScheme) throws -> Double {
            // The dynamic NSColor provider follows AppKit's drawing appearance.
            // Set it as well as SwiftUI's scheme when drawing offscreen.
            let appearance = try XCTUnwrap(NSAppearance(named: scheme == .light ? .aqua : .darkAqua))
            var rendered: CGImage?
            appearance.performAsCurrentDrawingAppearance {
                let marker = content.padding(2).background(Color(nsColor: .windowBackgroundColor))
                    .environment(\.colorScheme, scheme)
                let renderer = ImageRenderer(content: marker)
                renderer.scale = 3
                rendered = renderer.cgImage
            }
            let image = NSBitmapImageRep(cgImage: try XCTUnwrap(rendered))
            let canvas = luminance(try XCTUnwrap(image.colorAt(x: 1, y: 1)?.usingColorSpace(.sRGB)))
            func contrast(_ ink: Double) -> Double { (max(canvas, ink) + 0.05) / (min(canvas, ink) + 0.05) }
            // Look for solid ink inside a glyph, avoiding its antialiased edges.
            var strongest = 1.0
            for y in 0..<image.pixelsHigh {
                for x in 0..<image.pixelsWide {
                    if let pixel = image.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) {
                        strongest = max(strongest, contrast(luminance(pixel)))
                    }
                }
            }
            return strongest
        }
        // Compare like-for-like glyphs. The rasterized foreground of a 12 pt
        // label can differ from the solid sRGB swatch, even at 3×.
        let reference = HStack(spacing: 4) {
            Image(systemName: "music.mic")
            Text("Karaoke")
        }
        .font(.system(size: 12, weight: .medium))
        .foregroundStyle(Color(nsColor: .labelColor))
        .fixedSize()
        for scheme in [ColorScheme.light, .dark] {
            let measured = try renderedContrast(KaraokeBadge(), in: scheme)
            let expected = try renderedContrast(reference, in: scheme)
            XCTAssertGreaterThanOrEqual(measured, 4.5, "\(scheme)")
            XCTAssertEqual(measured, expected, accuracy: 0.5, "\(scheme)")
        }
    }

    func testTransportKeepsItsDarkForegroundOverVideoInBothAppearances() throws {
        let defaults = UserDefaults.standard
        let original = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
        defer { defaults.setVolatileDomain(original, forName: UserDefaults.argumentDomain) }
        var arguments = original
        arguments[Riviera.key] = false
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        let transport = TransportOverlay()
        let play = try XCTUnwrap(transport.playButton.contentTintColor)
        let next = try XCTUnwrap(transport.nextButton.contentTintColor)
        XCTAssertEqual(transport.panel.appearance?.name, .darkAqua)
        XCTAssertEqual(try resolved(play, in: .aqua), PaletteRole.onAccent.srgb.dark)
        XCTAssertEqual(try resolved(play, in: .darkAqua), PaletteRole.onAccent.srgb.dark)
        XCTAssertEqual(try resolved(next, in: .aqua), PaletteRole.text.srgb.dark)
        XCTAssertEqual(try resolved(next, in: .darkAqua), PaletteRole.text.srgb.dark)
    }

    func testSRGBValueSplitsIntoRedGreenAndBlueChannels() throws {
        let color = try XCTUnwrap(NSColor.fromSRGB(0x15A89D).usingColorSpace(.sRGB))
        XCTAssertEqual(color.redComponent * 255, 0x15, accuracy: 0.001)
        XCTAssertEqual(color.greenComponent * 255, 0xA8, accuracy: 0.001)
        XCTAssertEqual(color.blueComponent * 255, 0x9D, accuracy: 0.001)
        XCTAssertEqual(color.alphaComponent, 1)
    }
}
