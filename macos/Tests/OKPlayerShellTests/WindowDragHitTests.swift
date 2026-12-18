import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class WindowDragHitTests: XCTestCase {
    @MainActor
    func testPlainSwiftUIButtonKeepsItsPressAboveTheBackground() throws {
        _ = NSApplication.shared
        let controller = PlayerWindowController(contentRect: NSRect(x: 0, y: 0, width: 600, height: 400))
        let window = controller.window
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        controller.install(in: root, videoArea: NSView())
        let browser = FirstClickHostingView(rootView: Button(action: {}) {
            Text("Resume").frame(width: 100, height: 40).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(WindowDragBackground()))
        browser.sizingOptions = []
        browser.frame = root.bounds
        root.addSubview(browser)
        root.layoutSubtreeIfNeeded()
        root.displayIfNeeded()
        let center = NSPoint(x: browser.bounds.midX, y: browser.bounds.midY)
        let margin = NSPoint(x: 24, y: browser.bounds.midY)
        XCTAssertFalse(controller.isDraggableBackground(at: browser.convert(center, to: nil)))
        XCTAssertTrue(controller.isDraggableBackground(at: browser.convert(margin, to: nil)))
    }

    @MainActor
    func testControlsAndResizeEdgesKeepTheirPress() throws {
        _ = NSApplication.shared
        let controller = PlayerWindowController(contentRect: NSRect(x: 0, y: 0, width: 960, height: 580))
        let window = controller.window
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        controller.install(in: root, videoArea: NSView())
        let welcome = WelcomeFirstRun()
        welcome.frame = root.bounds
        root.addSubview(welcome)
        let controls: [NSView] = [ScrubberView(), VolumeSliderView(), NSPopUpButton(frame: .zero, pullsDown: false),
                                  NSTextField(string: "Search"), NSScroller(frame: .zero)]
        for (index, control) in controls.enumerated() {
            control.frame = NSRect(x: CGFloat(100 + index * 130), y: 12, width: 120, height: 24)
            root.addSubview(control)
        }
        root.layoutSubtreeIfNeeded()
        XCTAssertTrue(controller.isDraggableBackground(at: root.convert(NSPoint(x: 50, y: 24), to: nil)))
        XCTAssertFalse(controller.isDraggableBackground(at: root.convert(NSPoint(x: 2, y: 24), to: nil)))
        for control in controls + [welcome.openButton, welcome.urlButton, welcome.libraryButton] {
            let point = control.convert(NSPoint(x: control.bounds.midX, y: control.bounds.midY), to: nil)
            XCTAssertFalse(controller.isDraggableBackground(at: point), "\(type(of: control)) owns the press")
        }
    }
}
