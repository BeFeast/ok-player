import AppKit
import XCTest
@testable import OKPlayerShell

final class MusicVolumeTests: XCTestCase {
    @MainActor
    func testAlbumUsesThemedTrackWithUnityResetAndKeepsMuteAndEntryWhenNarrow() throws {
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 1280, height: 480)
        let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = NSView(frame: frame)
        window.contentView = root
        let library = JellyfinLibrary { _, _ in }
        let album = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"album","title":"New Day","folder":true,"kind":"MusicAlbum"}
        """.utf8))
        let song = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"track","title":"Morning","kind":"Audio","folder":false,"duration":230}
        """.utf8))
        let page = JellyfinDirectory(album)
        page.append([song])
        let chrome = BrowserChrome()
        let session = library.musicSession
        let bar = BrowserMusic()
        var changes: [Double] = []
        chrome.level = 37
        chrome.toggleMute = { [weak chrome] in chrome?.muted.toggle() }
        session.updateVolume = { value in
            changes.append(value)
            chrome.level = value
            chrome.muted = false
        }
        bar.install(in: root, library: library, chrome: chrome, reserve: { _ in })
        session.playing = page
        session.track = song
        session.position = 41
        func settle() {
            let until = Date().addingTimeInterval(0.18)
            repeat {
                root.layoutSubtreeIfNeeded()
                root.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < until
            XCTAssertFalse(window.isVisible)
        }
        func volumeSlider(_ view: NSView) -> VolumeSliderView? {
            if let slider = view as? VolumeSliderView { return slider }
            for child in view.subviews {
                if let slider = volumeSlider(child) { return slider }
            }
            return nil
        }
        settle()
        let slider = try XCTUnwrap(volumeSlider(root))
        XCTAssertEqual(slider.accessibilityRole(), .slider)
        XCTAssertEqual(slider.accessibilityValue() as? String, "37%")
        XCTAssertTrue(slider.onThemedSurface)
        XCTAssertGreaterThanOrEqual(slider.frame.height, 30)
        XCTAssertGreaterThanOrEqual(slider.frame.width, 160)
        XCTAssertEqual(try XCTUnwrap(slider.volume).unityFraction, 100.0 / 130, accuracy: 0.0001)
        XCTAssertTrue(slider.accessibilityPerformIncrement())
        XCTAssertEqual(changes, [38])
        settle()
        XCTAssertTrue(slider.accessibilityPerformDecrement())
        XCTAssertEqual(changes, [38, 37])
        try XCTUnwrap(bar.controls["music.mute"]?.activate)()
        settle()
        XCTAssertTrue(chrome.muted)
        XCTAssertEqual(chrome.level, 37)
        XCTAssertEqual(slider.volume?.muted, true)

        let point = slider.convert(NSPoint(x: slider.bounds.width * 0.25, y: slider.bounds.midY), to: nil)
        let reset = try XCTUnwrap(NSEvent.mouseEvent(with: .leftMouseDown, location: point, modifierFlags: [.option],
                                                     timestamp: 0, windowNumber: window.windowNumber, context: nil,
                                                     eventNumber: 1, clickCount: 1, pressure: 1))
        try XCTUnwrap(slider.superview).mouseDown(with: reset)
        settle()
        XCTAssertFalse(chrome.muted)
        XCTAssertEqual(changes, [38, 37, 100])
        XCTAssertEqual(slider.volume?.level, 100)

        for width: CGFloat in [800, 620, 440, 390] {
            window.setContentSize(NSSize(width: width, height: 480))
            settle()
            let mute = try XCTUnwrap(bar.controls["music.mute"])
            let entry = try XCTUnwrap(bar.controls["music.percent"])
            let next = try XCTUnwrap(bar.controls["music.next"])
            XCTAssertGreaterThanOrEqual(mute.frame.minX, next.frame.maxX)
            XCTAssertLessThanOrEqual(entry.frame.maxX, try XCTUnwrap(bar.controls["music.queue"]).frame.minX)
            try XCTUnwrap(mute.activate)()
            XCTAssertTrue(chrome.muted)
            try XCTUnwrap(mute.activate)()
            XCTAssertFalse(chrome.muted)
            XCTAssertEqual(chrome.level, 100)
            XCTAssertNotNil(entry.activate)
        }
        XCTAssertEqual(changes, [38, 37, 100])
        XCTAssertTrue(session.track === song)
        XCTAssertEqual(session.position, 41)
    }
}
