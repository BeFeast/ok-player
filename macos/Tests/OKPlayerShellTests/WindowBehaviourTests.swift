import AppKit
import XCTest
@testable import OKPlayerShell

/// Check keyboard fullscreen, resize and chrome decisions (#881).
/// PlayerWindowControllerTests drives these rules through a real window.
final class WindowBehaviourTests: XCTestCase {
    // MARK: Fullscreen command routing

    func testFTogglesFullscreenInAWindowAndInFullscreen() {
        for fullscreen in [false, true] {
            XCTAssertEqual(WindowKeys.command(forKey: "f", keyCode: 3, modifiers: [], isRepeat: false,
                                              isFullscreen: fullscreen), .toggleFullscreen)
        }
    }

    func testOnlyAPlainFirstPressOfFIsAWindowKey() {
        XCTAssertNil(WindowKeys.command(forKey: "f", keyCode: 3, modifiers: [], isRepeat: true, isFullscreen: false),
                     "holding F must not flip fullscreen back and forth")
        for modifiers: NSEvent.ModifierFlags in [.command, .shift, .option, .control] {
            XCTAssertNil(WindowKeys.command(forKey: "f", keyCode: 3, modifiers: modifiers, isRepeat: false,
                                            isFullscreen: false), "\(modifiers)")
        }
        XCTAssertNil(WindowKeys.command(forKey: "g", keyCode: 5, modifiers: [], isRepeat: false, isFullscreen: false))
        XCTAssertEqual(WindowKeys.command(forKey: "f", keyCode: 3, modifiers: [.capsLock, .function], isRepeat: false,
                                          isFullscreen: false), .toggleFullscreen, "lock and fn are not chords")
    }

    func testEscapeLeavesFullscreenAndIsNotTakenInAWindow() {
        XCTAssertEqual(WindowKeys.command(forKey: "\u{1b}", keyCode: WindowKeys.escapeKeyCode, modifiers: [],
                                          isRepeat: false, isFullscreen: true), .exitFullscreen)
        XCTAssertNil(WindowKeys.command(forKey: "\u{1b}", keyCode: WindowKeys.escapeKeyCode, modifiers: [],
                                        isRepeat: false, isFullscreen: false))
    }

    func testControlCommandFIsTheFullScreenKeyEquivalent() {
        XCTAssertEqual(WindowKeys.command(forKeyEquivalent: "f", modifiers: [.command, .control]), .toggleFullscreen)
        XCTAssertNil(WindowKeys.command(forKeyEquivalent: "f", modifiers: [.command]), "Command-F is Find")
        XCTAssertNil(WindowKeys.command(forKeyEquivalent: "f", modifiers: [.command, .control, .shift]))
        XCTAssertNil(WindowKeys.command(forKeyEquivalent: "g", modifiers: [.command, .control]))
    }

    func testLeavingFullscreenDoesNothingInAWindowAndTogglingAlwaysToggles() {
        XCTAssertTrue(WindowCommand.exitFullscreen.togglesFullscreen(isFullscreen: true))
        XCTAssertFalse(WindowCommand.exitFullscreen.togglesFullscreen(isFullscreen: false),
                       "Escape in a window must not enter fullscreen")
        XCTAssertTrue(WindowCommand.toggleFullscreen.togglesFullscreen(isFullscreen: false))
        XCTAssertTrue(WindowCommand.toggleFullscreen.togglesFullscreen(isFullscreen: true))
    }

    // MARK: Resize aspect

    private let bar = CGSize(width: 0, height: 48)
    private let minimum = CGSize(width: 420, height: 280)
    private let wide = CGSize(width: 640, height: 360)

    /// How far the video area (`size` less `chrome`) is from the aspect of `video`, in points of width.
    private func aspectError(_ size: CGSize, video: CGSize, chrome: CGSize) -> CGFloat {
        abs((size.width - chrome.width) - (size.height - chrome.height) * video.width / video.height)
    }

    func testAResizeKeepsTheVideoAreaAboveTheControlBarAtTheVideosAspect() {
        let current = CGSize(width: 640, height: 408)
        // A drag that is mostly sideways: the width leads.
        let wider = VideoAreaAspect.constrain(proposed: CGSize(width: 1000, height: 500), current: current,
                                              video: wide, chrome: bar, minimum: minimum)
        XCTAssertEqual(wider.width, 1000)
        XCTAssertLessThanOrEqual(aspectError(wider, video: wide, chrome: bar), 1, "\(wider)")
        // A drag on the bottom edge: the height leads and the width follows.
        let taller = VideoAreaAspect.constrain(proposed: CGSize(width: 640, height: 600), current: current,
                                               video: wide, chrome: bar, minimum: minimum)
        XCTAssertEqual(taller.height, 600)
        XCTAssertLessThanOrEqual(aspectError(taller, video: wide, chrome: bar), 1, "\(taller)")
        XCTAssertGreaterThan(taller.width, 640)
    }

    func testTheWholeContentKeepsTheAspectWhenTheWindowHasNoControlsOutsideTheVideo() {
        let size = VideoAreaAspect.constrain(proposed: CGSize(width: 1200, height: 500),
                                             current: CGSize(width: 640, height: 360), video: wide, chrome: .zero,
                                             minimum: minimum)
        XCTAssertEqual(size, CGSize(width: 1200, height: 675))
    }

    func testAResizeNeverGoesBelowTheMinimumAndKeepsTheAspectThere() {
        let small = VideoAreaAspect.constrain(proposed: CGSize(width: 300, height: 200),
                                              current: CGSize(width: 640, height: 408), video: wide, chrome: bar,
                                              minimum: minimum)
        XCTAssertGreaterThanOrEqual(small.width, minimum.width)
        XCTAssertGreaterThanOrEqual(small.height, minimum.height)
        XCTAssertLessThanOrEqual(aspectError(small, video: wide, chrome: bar), 1, "\(small)")
        let portrait = CGSize(width: 1080, height: 1920)
        let narrow = VideoAreaAspect.constrain(proposed: CGSize(width: 420, height: 300),
                                               current: CGSize(width: 500, height: 937), video: portrait, chrome: bar,
                                               minimum: minimum)
        XCTAssertGreaterThanOrEqual(narrow.width, minimum.width)
        XCTAssertGreaterThanOrEqual(narrow.height, minimum.height)
        XCTAssertLessThanOrEqual(aspectError(narrow, video: portrait, chrome: bar), 1, "\(narrow)")
    }

    func testAResizeAtTheWorkAreaLimitKeepsControlsWithinReach() {
        let workArea = CGSize(width: 700, height: 600)
        let size = VideoAreaAspect.constrain(
            proposed: CGSize(width: 680, height: 950), current: CGSize(width: 420, height: 580),
            video: CGSize(width: 1080, height: 1920), chrome: CGSize(width: 0, height: 40),
            minimum: CGSize(width: 420, height: 280), maximum: workArea)
        XCTAssertEqual(size, CGSize(width: 420, height: 600), "a narrow portrait uses pillarboxing at the minimum width")
    }

    func testOnlyAVideoWithASizeLocksTheAspect() {
        XCTAssertEqual(VideoAreaAspect.lock(for: VideoGeometry(width: 1920, height: 800, displayAspect: 2.4)),
                       CGSize(width: 1920, height: 800))
        XCTAssertNil(VideoAreaAspect.lock(for: nil))
        XCTAssertNil(VideoAreaAspect.lock(for: VideoGeometry(width: 0, height: 720, displayAspect: 0)))
        XCTAssertEqual(VideoAreaAspect.constrain(proposed: CGSize(width: 777, height: 333),
                                                 current: CGSize(width: 640, height: 408), video: .zero, chrome: bar,
                                                 minimum: minimum),
                       CGSize(width: 777, height: 333), "without a video size a resize is free")
    }

    // MARK: Screen areas

    func testAScreenAreaIsPassedAsTheWholePointsInsideIt() {
        XCTAssertEqual(WindowRect(inside: CGRect(x: 0.5, y: 24.3, width: 1511, height: 920.4)),
                       WindowRect(x: 1, y: 25, width: 1510, height: 919))
        XCTAssertEqual(WindowRect(inside: CGRect(x: -1920, y: 70, width: 1920, height: 1010)),
                       WindowRect(x: -1920, y: 70, width: 1920, height: 1010))
        XCTAssertEqual(WindowRect(x: 45, y: 73, width: 1421, height: 799).cgRect,
                       CGRect(x: 45, y: 73, width: 1421, height: 799))
    }

    // MARK: Chrome

    func testTheTrafficLightsAndTheTitleFollowTheOSCInAWindow() {
        var chrome = WindowChromeState(hasMedia: true)
        XCTAssertTrue(chrome.trafficLightsVisible)
        XCTAssertTrue(chrome.titleChromeVisible)
        chrome.oscVisible = false
        XCTAssertFalse(chrome.trafficLightsVisible)
        XCTAssertFalse(chrome.titleChromeVisible)
    }

    func testIdleChromeRemainsUsableWhenTheTransportIsHidden() {
        let chrome = WindowChromeState(oscVisible: false)
        XCTAssertTrue(chrome.trafficLightsVisible)
        XCTAssertTrue(chrome.titleChromeVisible)
    }

    func testFullscreenLeavesTheTitleBarToTheSystem() {
        let chrome = WindowChromeState(oscVisible: false, fullscreen: true)
        XCTAssertTrue(chrome.trafficLightsVisible, "the system shows them with its title bar")
        XCTAssertFalse(chrome.titleChromeVisible)
        XCTAssertFalse(WindowChromeState(oscVisible: true, fullscreen: true).titleChromeVisible)
    }
}
