import AppKit
import XCTest
@testable import OKPlayerShell

final class JellyfinSyncControlsTests: XCTestCase {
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
