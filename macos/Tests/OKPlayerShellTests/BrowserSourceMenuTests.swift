import AppKit
import XCTest
@testable import OKPlayerShell

final class BrowserSourceMenuTests: XCTestCase {
    @MainActor
    func testMountedMenuSwitchesSourcesWithoutReplacingCornerPlayback() throws {
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 440, height: 300)
        let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = NSView(frame: frame)
        window.contentView = root
        let layout = BrowserLayout()
        let video = NSView()
        root.addSubview(video)
        layout.install(in: root, video: video, full: [])
        let navigation = PlayerNavigation()
        navigation.browse(.history)
        navigation.opening()
        let generation = navigation.openCount
        let chrome = layout.chrome
        chrome.playing = true
        chrome.selected = navigation.section
        chrome.select = { [weak chrome] section in
            navigation.browse(section)
            chrome?.selected = section
        }
        func sourceMenu(_ view: NSView) -> NSPopUpButton? {
            if let button = view as? NSPopUpButton, button.accessibilityLabel() == "Switch source" { return button }
            for child in view.subviews {
                if let button = sourceMenu(child) { return button }
            }
            return nil
        }
        func settle() {
            let limit = Date().addingTimeInterval(0.15)
            repeat {
                root.layoutSubtreeIfNeeded()
                root.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < limit
        }
        settle()
        let button = try XCTUnwrap(sourceMenu(layout.tabs))
        XCTAssertTrue(button.pullsDown)
        XCTAssertEqual(button.item(at: 0)?.title, "Browse")
        XCTAssertTrue(button.acceptsFirstMouse(for: nil))
        let menu = try XCTUnwrap(button.menu)
        let steps: [(String, PlayerSection, Bool)] = [
            ("On My Mac", .library, true), ("History", .history, true),
            ("Playlists", .library, false), ("YouTube", .library, false), ("Jellyfin", .library, false), ("Home", .home, false),
        ]
        for (title, section, local) in steps {
            let item = try XCTUnwrap(menu.item(withTitle: title))
            menu.performActionForItem(at: menu.index(of: item))
            settle()
            XCTAssertEqual(navigation.section, section)
            XCTAssertEqual(chrome.local, local)
            XCTAssertEqual(button.item(at: 0)?.title, title)
            XCTAssertTrue(navigation.inCorner)
            XCTAssertEqual(navigation.openCount, generation)
            let rect = button.convert(button.bounds, to: root)
            XCTAssertTrue(root.bounds.contains(rect))
            XCTAssertLessThan(rect.maxX, root.bounds.maxX - 100, "Reserve space for Search, Up Next and privacy")
        }
        navigation.ended()
        XCTAssertEqual(navigation.section, .history)
    }

    @MainActor
    func testOpeningFilesAndPlaylistsDoesNotRedirectTheBrowser() throws {
        _ = NSApplication.shared
        let chrome = BrowserChrome()
        chrome.selected = .library
        var actions: [String] = []
        chrome.openFile = { actions.append("file") }
        chrome.openPlaylist = { actions.append("playlist") }
        chrome.fullQueue = { actions.append("current") }
        chrome.select = { _ in XCTFail("File commands should not navigate before a file is picked") }
        let button = BrowserSourceButton(chrome: chrome)
        button.update(selection: chrome.destination, hasPlaylist: false)
        let menu = try XCTUnwrap(button.menu)
        let current = try XCTUnwrap(menu.item(withTitle: "Show Current Playlist"))
        XCTAssertFalse(current.isEnabled)
        let open = try XCTUnwrap(menu.item(withTitle: "Open Playlist…"))
        menu.performActionForItem(at: menu.index(of: open))
        let file = try XCTUnwrap(menu.item(withTitle: "Open…"))
        menu.performActionForItem(at: menu.index(of: file))
        button.update(selection: chrome.destination, hasPlaylist: true)
        XCTAssertTrue(current.isEnabled)
        menu.performActionForItem(at: menu.index(of: current))
        XCTAssertEqual(actions, ["playlist", "file", "current"])
        XCTAssertEqual(button.item(at: 0)?.title, "Jellyfin")
        XCTAssertFalse(chrome.local)
    }
}
