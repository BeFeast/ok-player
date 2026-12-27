import AppKit
import XCTest
@testable import OKPlayerShell

final class JellyfinSyncControlsTests: XCTestCase {
    @MainActor func testTheSceneSwitchWorksWithoutASignInAndSaysWhatItDownloads() throws {
        _ = NSApplication.shared
        let library = JellyfinLibrary { _, _ in }
        var allowed: [Bool] = []
        library.allowScenes = { allowed.append($0) }
        let pane = JellyfinSettingsPane(library: library)
        func views(_ view: NSView) -> [NSView] { [view] + view.subviews.flatMap(views) }
        let control = try XCTUnwrap(views(pane).compactMap { $0 as? NSSwitch }
            .first { $0.accessibilityLabel() == "Show who is on screen" })
        XCTAssertNil(library.user)
        XCTAssertTrue(control.isEnabled)
        XCTAssertEqual(control.state, .on)
        for state in [NSControl.StateValue.off, .on] {
            control.state = state
            XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(control.action), to: control.target, from: control))
            XCTAssertEqual(library.namesScenes, state == .on)
            XCTAssertEqual(control.state, state)
        }
        XCTAssertEqual(allowed, [false, true])
        let texts = views(pane).compactMap { ($0 as? NSTextField)?.stringValue }
        XCTAssertTrue(texts.contains { $0.contains("on this Mac") && $0.contains("39 MB") && $0.contains("GitHub") }, "\(texts)")
    }

    @MainActor func testSettingsExposesProfileSyncAndTracksTheLibrary() throws {
        _ = NSApplication.shared
        var updates: [Bool] = []
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, writable: true, sync: false))
            case "consent":
                let enabled = request["enabled"] as? Bool == true
                updates.append(enabled)
                reply(JellyfinReply(sync: enabled))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.configureHistory(directory: FileManager.default.temporaryDirectory)
        let pane = JellyfinSettingsPane(library: library)
        func findSync(_ view: NSView) -> NSSwitch? {
            if let control = view as? NSSwitch, control.identifier?.rawValue == "jellyfin.sync" { return control }
            for child in view.subviews {
                if let found = findSync(child) { return found }
            }
            return nil
        }
        let control = try XCTUnwrap(findSync(pane), "No sync switch in Jellyfin settings")
        XCTAssertFalse(control.isEnabled)
        library.connect(password: "fixture")
        XCTAssertTrue(control.isEnabled)
        XCTAssertEqual(control.state, .off)
        XCTAssertTrue(updates.isEmpty)
        // A detached control cannot present confirmation or grant consent.
        control.state = .on
        XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(control.action), to: control.target, from: control))
        XCTAssertTrue(updates.isEmpty)
        XCTAssertEqual(control.state, .off)
        library.setSyncEnabled(true, for: library.consentEpoch)
        XCTAssertEqual(control.state, .on)
        control.state = .off
        XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(control.action), to: control.target, from: control))
        XCTAssertEqual(updates, [true, false])
        XCTAssertFalse(library.syncEnabled)
        library.signOut()
        XCTAssertFalse(control.isEnabled)
    }
}
