import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class LocalCatalogGridTests: XCTestCase {
    @MainActor
    func testUnclassifiedVideoIsAnActionableTileInAllBeforeSearching() async throws {
        _ = NSApplication.shared
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let folder = root.appendingPathComponent("Selected")
        try files.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        for name in ["Clip.mov", "Orchard.2024.mkv", "Atlas.S01E02.mp4"] {
            try Data().write(to: folder.appendingPathComponent(name))
        }
        let catalog = LocalCatalog(configDirectory: root.appendingPathComponent("Profile"))
        catalog.setPrivate(false)
        catalog.loadPreview = { _, _, _ in nil }
        catalog.add(folder, online: false)
        var controls: [String: HistoryControl] = [:]
        catalog.gridControls = { controls = $0 }
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 930, height: 540),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let library = JellyfinLibrary { _, _ in XCTFail("Opening a local grid must not contact a server") }
        let view = LocalCatalogView(catalog: catalog, library: library,
                                    play: { _, _ in XCTFail("Selecting a tile must not start playback") },
                                    inspect: { _ in XCTFail("Expected a local item") })
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        window.contentView = host
        let deadline = Date().addingTimeInterval(4)
        repeat {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            if controls.keys.filter({ $0.hasPrefix("tile:") }).count == 3 { break }
            try await Task.sleep(nanoseconds: 20_000_000)
        } while Date() < deadline
        XCTAssertFalse(window.isVisible)
        XCTAssertEqual(catalog.shelf, .all)
        XCTAssertTrue(catalog.query.isEmpty)
        let clip = try XCTUnwrap(catalog.items.first { $0.filename == "Clip.mov" })
        let tile = try XCTUnwrap(controls["tile:" + clip.path])
        XCTAssertFalse(tile.frame.isEmpty)
        let activate = try XCTUnwrap(tile.activate)
        activate()
        XCTAssertEqual(catalog.selection, clip)
    }
}
