import AppKit
import XCTest
@testable import OKPlayerShell

/// `CompanionSpace` (#1014): Space in Settings, About, History and Media
/// Information plays and pauses once per press unless a text input owns it.
final class CompanionSpaceTests: XCTestCase {
    private var dispatched: [Command] = []
    private var commands: PlayerCommands!
    private var space: CompanionSpace!
    private var companion: NSWindow!
    private var other: NSWindow!

    override func setUpWithError() throws {
        try super.setUpWithError()
        _ = NSApplication.shared
        dispatched = []
        commands = PlayerCommands()
        let rows = try MenuFixtures.registry()
        commands.connect(session: { [unowned self] command in
                             self.dispatched.append(command)
                             return .accepted(requestId: 1)
                         },
                         registry: { _ in rows }, keys: try MenuFixtures.keys())
        companion = Self.window()
        other = Self.window()
        space = CompanionSpace(commands: commands)
        space.isCompanion = { [unowned self] window in window === self.companion }
    }

    override func tearDown() {
        companion.close()
        other.close()
        super.tearDown()
    }

    private static func window() -> NSWindow {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
                              backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        window.contentView = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
        return window
    }

    private func key(_ characters: String = " ", code: UInt16 = 49, modifiers: NSEvent.ModifierFlags = [],
                     repeat isRepeat: Bool = false) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers, timestamp: 0,
                                       windowNumber: 0, context: nil, characters: characters,
                                       charactersIgnoringModifiers: characters, isARepeat: isRepeat, keyCode: code))
    }

    private var playPauses: Int { dispatched.filter { $0 == .invokeCommand(id: "play-pause") }.count }

    func testSpaceInACompanionPlaysAndPausesOncePerPress() throws {
        XCTAssertTrue(space.handle(try key(), in: companion))
        XCTAssertEqual(dispatched, [.invokeCommand(id: "play-pause")])
        XCTAssertTrue(space.handle(try key(repeat: true), in: companion), "the held repeat is taken")
        XCTAssertEqual(playPauses, 1, "a held Space does not toggle again")
        XCTAssertEqual(commands.lastInvocation, PlayerCommands.Invocation(id: "play-pause", outcome: .heldRepeat))
        XCTAssertTrue(space.handle(try key(), in: companion))
        XCTAssertEqual(playPauses, 2)
    }

    func testAFocusedButtonInACompanionDoesNotTakeSpace() throws {
        let button = NSButton(title: "Reset", target: nil, action: nil)
        companion.contentView?.addSubview(button)
        companion.makeFirstResponder(button)
        XCTAssertTrue(space.handle(try key(), in: companion))
        XCTAssertEqual(playPauses, 1)
    }

    /// Negative control: a text input with text keeps Space for typing.
    func testATextInputKeepsSpace() throws {
        let field = NSSearchField(string: "")
        companion.contentView?.addSubview(field)
        XCTAssertTrue(companion.makeFirstResponder(field))
        XCTAssertFalse(CompanionSpace.ownsSpace(companion), "an empty search field takes no leading space")
        XCTAssertTrue(space.handle(try key(), in: companion))
        let fieldEditor = try XCTUnwrap(companion.firstResponder as? NSTextView)
        fieldEditor.insertText("lo", replacementRange: fieldEditor.selectedRange())
        XCTAssertTrue(CompanionSpace.ownsSpace(companion))
        XCTAssertFalse(space.handle(try key(), in: companion), "typing a query keeps its spaces")

        let editor = NSTextView(frame: NSRect(x: 0, y: 0, width: 200, height: 100))
        companion.contentView?.addSubview(editor)
        XCTAssertTrue(companion.makeFirstResponder(editor))
        XCTAssertFalse(space.handle(try key(), in: companion), "a multi-line editor keeps Space even when empty")
        editor.isEditable = false
        XCTAssertTrue(space.handle(try key(), in: companion), "a read-only text view does not own Space")
        XCTAssertEqual(playPauses, 2)
    }

    func testOtherWindowsKeysAndModifiersAreLeftAlone() throws {
        XCTAssertFalse(space.handle(try key(), in: other), "the player window routes its own keys")
        XCTAssertFalse(space.handle(try key(), in: nil))
        XCTAssertFalse(space.handle(try key(modifiers: [.shift]), in: companion))
        XCTAssertFalse(space.handle(try key(modifiers: [.command]), in: companion))
        XCTAssertFalse(space.handle(try key("k", code: 40), in: companion))
        space.enabled = false
        XCTAssertFalse(space.handle(try key(), in: companion))
        XCTAssertTrue(dispatched.isEmpty)
    }
}
