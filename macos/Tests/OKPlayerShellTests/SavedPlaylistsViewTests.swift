import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class SavedPlaylistsViewTests: XCTestCase {
    private let local = SavedPlaylistEntry(label: "Échos", source: .local(path: "Echos.flac"))
    private let remote = SavedPlaylistEntry(label: "Live at the Garden", source: .jellyfin(
        profile: "studio", item: UUID(), edition: "recording"))
    private let video = SavedPlaylistEntry(label: "Ocean Drive", source: .youtube(
        url: "https://www.youtube.com/watch?v=abcdefghijk"))
    private let link = SavedPlaylist(id: UUID(), label: "Friday selections",
                                     content: .original(url: "https://www.youtube.com/playlist?list=PLabcdefghijk"))

    private var mix: SavedPlaylist {
        SavedPlaylist(id: UUID(), label: "After hours",
                      content: .snapshot(entries: [local, remote, video, local]))
    }

    func testSearchUsesTitlesAndSourcesWithoutExposingProfileOrPath() {
        let model = SavedPlaylistsModel()
        let copy = mix
        model.isPrivate = false
        model.playlists = [copy, link]
        for query in ["  ECHOS ", "Garden", "jellyfin", "On My Mac", "After"] {
            model.query = query
            XCTAssertEqual(model.visible, [copy])
        }
        model.query = "youtube"
        XCTAssertEqual(model.visible, [copy, link])
        model.query = "original"
        XCTAssertEqual(model.visible, [link])
        for query in ["studio", "flac", "PLabcdefghijk"] {
            model.query = query
            XCTAssertTrue(model.visible.isEmpty)
        }
        model.query = " "
        XCTAssertEqual(model.visible, [copy, link])
        XCTAssertEqual(model.visible.map(\.playlistCaption), ["Mixed · 4 items", "YouTube · Original"])
        XCTAssertEqual(copy.playlistSources, ["On My Mac", "Jellyfin", "YouTube"])
    }

    @MainActor
    func testTheWholeMixedPlaylistIsScopedToItsJellyfinProfile() {
        let playlists = [link, mix]
        XCTAssertEqual(SavedPlaylistController.visible(playlists, profile: nil), [link])
        XCTAssertEqual(SavedPlaylistController.visible(playlists, profile: "other"), [link])
        XCTAssertEqual(SavedPlaylistController.visible(playlists, profile: "studio"), playlists)
    }

    @MainActor
    func testSelectionRefreshAndLatePreviewCannotReplaceAnotherCollection() {
        let model = SavedPlaylistsModel()
        let copy = mix
        model.isPrivate = false
        model.playlists = [link, copy]
        var inspected: [UUID?] = []
        var starts: [Int] = []
        model.details = { inspected.append($0?.id) }
        model.play = { _, index in starts.append(index) }
        model.select(link)
        model.loadingPreview = true
        model.select(copy)
        XCTAssertFalse(model.loadingPreview)
        model.setPreview([video], for: link)
        XCTAssertNil(model.preview)
        XCTAssertEqual(model.selection, copy)
        XCTAssertTrue(starts.isEmpty)
        model.start(copy, at: -1)
        model.start(copy, at: 4)
        model.start(link, at: 1)
        XCTAssertTrue(starts.isEmpty)
        model.start(copy, at: 3)
        let revised = SavedPlaylist(id: copy.id, label: copy.label, content: .snapshot(entries: [remote]))
        model.playlists = [link, revised]
        XCTAssertEqual(model.selection, revised)
        model.start(copy, at: 0)
        XCTAssertEqual(starts, [3])
        model.select(nil)
        XCTAssertEqual(inspected, [link.id, copy.id, nil])
        model.select(link)
        model.loadingPreview = true
        model.setPreview([video], for: link)
        XCTAssertEqual(model.preview, [video])
        XCTAssertFalse(model.loadingPreview)
        model.loadingPreview = true
        XCTAssertNil(model.preview)
        model.setPreview([video, video], for: link)
        XCTAssertEqual(model.preview, [video, video])
        model.playlists = [revised]
        XCTAssertNil(model.selection)
        XCTAssertNil(model.preview)
        model.select(copy)
        XCTAssertNil(model.selection)
    }

    @MainActor
    func testOnlyTheSelectedCopyCanBeReplacedFromAnActiveQueue() {
        let model = SavedPlaylistsModel()
        model.isPrivate = false
        let copy = mix
        model.playlists = [copy, link]
        var requests: [UUID] = []
        model.replace = { requests.append($0.id) }
        model.select(copy)
        model.confirmReplacement(copy)
        XCTAssertTrue(requests.isEmpty)
        model.save = {}
        model.confirmReplacement(copy)
        model.select(link)
        model.confirmReplacement(copy)
        model.confirmReplacement(link)
        model.isPrivate = true
        model.confirmReplacement(copy)
        XCTAssertEqual(requests, [copy.id])
    }

    @MainActor
    func testRemovalRequiresCurrentDetailAndPrivateTransitionClearsBrowsing() {
        let model = SavedPlaylistsModel()
        let copy = mix
        var removed: [SavedPlaylist] = []
        model.remove = { removed.append($0) }
        model.play = { _, _ in XCTFail("Stale action must not start playback") }
        model.isPrivate = false
        model.playlists = [copy, link]
        model.select(copy)
        XCTAssertTrue(removed.isEmpty)
        model.confirmRemoval(link)
        model.busy = true
        model.start(copy)
        model.confirmRemoval(copy)
        XCTAssertTrue(removed.isEmpty)
        model.busy = false
        model.confirmRemoval(copy)
        XCTAssertEqual(removed, [copy])
        model.select(link)
        model.setPreview([video], for: link)
        model.anchor = link.id
        model.query = "Friday"
        model.problem = "Couldn’t open the playlist."
        model.isPrivate = true
        model.confirmRemoval(link)
        model.playlists = [copy, link]
        model.start(copy)
        model.select(link)
        model.setPreview([video], for: link)
        XCTAssertEqual(removed, [copy])
        XCTAssertNil(model.selection)
        XCTAssertNil(model.preview)
        XCTAssertNil(model.problem)
        XCTAssertNil(model.anchor)
        XCTAssertTrue(model.visible.isEmpty)
        XCTAssertTrue(model.query.isEmpty)
        model.isPrivate = false
        XCTAssertTrue(model.playlists.isEmpty)
    }

    @MainActor
    func testCoverOpensDetailWhilePlayAndDuplicateRowsUseExplicitIndices() throws {
        _ = NSApplication.shared
        let model = SavedPlaylistsModel()
        let copy = mix
        model.isPrivate = false
        model.openFile = {}
        model.save = {}
        var plays: [Int] = []
        model.play = { _, index in plays.append(index) }
        var controls: [String: HistoryControl] = [:]
        let view = SavedPlaylistsView(model: model)
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1140, height: 670),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        defer { window.close() }
        window.contentView = host

        func render(_ name: String) throws {
            let deadline = Date().addingTimeInterval(0.2)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
            XCTAssertFalse(window.isVisible)
            guard let output = ProcessInfo.processInfo.environment["OKP_PLAYLISTS_EVIDENCE"],
                  !output.isEmpty else { return }
            let directory = URL(fileURLWithPath: output, isDirectory: true)
            let values = try directory.resourceValues(forKeys: [.isDirectoryKey])
            guard try XCTUnwrap(values.isDirectory) else { return XCTFail("Expected an evidence folder") }
            let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
            host.effectiveAppearance.performAsCurrentDrawingAppearance {
                host.cacheDisplay(in: host.bounds, to: bitmap)
            }
            let image = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
            try image.write(to: directory.appendingPathComponent(name + ".png"))
        }

        try render("playlists-empty")
        XCTAssertNotNil(controls["playlists.open"]?.activate)
        model.playlists = [
            copy, link,
            SavedPlaylist(id: UUID(), label: "Studio sessions", content: .snapshot(entries: [local, local])),
            SavedPlaylist(id: UUID(), label: "Live recordings", content: .snapshot(entries: [remote])),
            SavedPlaylist(id: UUID(), label: "Ocean Drive", content: .snapshot(entries: [video, video]))
        ]
        try render("playlists-grid")
        let coverID = "playlists.show:" + copy.id.uuidString
        let playID = "playlists.play:" + copy.id.uuidString
        let cover = try XCTUnwrap(controls[coverID])
        let play = try XCTUnwrap(controls[playID])
        XCTAssertTrue(cover.frame.contains(play.frame))
        try XCTUnwrap(cover.activate)()
        try render("playlists-detail")
        XCTAssertEqual(model.selection, copy)
        XCTAssertTrue(plays.isEmpty)
        let tile = try XCTUnwrap(controls[coverID]?.frame)
        let row = try XCTUnwrap(controls["playlists.track:0"]?.frame)
        XCTAssertGreaterThan(row.minX, tile.maxX)
        try XCTUnwrap(controls["playlists.track:3"]?.activate)()
        XCTAssertEqual(plays, [3])
        window.appearance = NSAppearance(named: .aqua)
        window.setContentSize(CGSize(width: 440, height: 600))
        try render("playlists-detail-narrow")
        let narrowRow = try XCTUnwrap(controls["playlists.track:0"]?.frame)
        XCTAssertEqual(narrowRow.midX, host.bounds.midX, accuracy: 1)
        XCTAssertGreaterThan(narrowRow.width, host.bounds.width * 0.88)
        XCTAssertTrue(host.bounds.contains(narrowRow))
        model.select(nil)
        try render("playlists-grid-narrow")
        try XCTUnwrap(controls[playID]?.activate)()
        XCTAssertEqual(plays, [3, 0])
        XCTAssertNil(model.selection)
        try XCTUnwrap(controls["playlists.show:" + link.id.uuidString]?.activate)()
        model.setPreview([video], for: link)
        try render("playlists-original")
        XCTAssertNotNil(controls["playlists.preview:0"])
        XCTAssertNil(controls["playlists.preview:0"]?.activate)
        XCTAssertNil(controls["playlists.track:0"])
        try XCTUnwrap(controls["playlists.start"]?.activate)()
        XCTAssertEqual(plays, [3, 0, 0])
        model.isPrivate = true
        try render("playlists-private")
        XCTAssertTrue(controls.isEmpty)
        try XCTUnwrap(play.activate)()
        XCTAssertEqual(plays, [3, 0, 0])
    }
}
