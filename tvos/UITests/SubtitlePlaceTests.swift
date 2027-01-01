import XCTest

/// Where the lines of the subtitles stand after a sleep (#1796), measured in a picture of the screen.
/// UITests/verify-lines.py starts the server with a black film and runs this; without it, it is skipped.
final class SubtitlePlaceTests: XCTestCase {
    private let app = XCUIApplication()

    /// What is bright on the screen, in parts of its width and height. Nil: nothing is.
    private func bright(_ picture: XCUIScreenshot) throws -> CGRect? {
        let (width, height) = (960, 540)
        var pixels = [UInt8](repeating: 0, count: width * height)
        let context = try XCTUnwrap(CGContext(data: &pixels, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
                                              space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue))
        context.draw(try XCTUnwrap(picture.image.cgImage), in: CGRect(x: 0, y: 0, width: width, height: height))
        var (left, right, top, bottom) = (width, -1, height, -1)
        for y in 0..<height {
            for x in 0..<width where pixels[y * width + x] > 160 {
                (left, right, top, bottom) = (min(left, x), max(right, x), min(top, y), max(bottom, y))
            }
        }
        guard bottom >= 0 else { return nil }
        return CGRect(x: Double(left) / Double(width), y: Double(top) / Double(height),
                      width: Double(right + 1 - left) / Double(width), height: Double(bottom + 1 - top) / Double(height))
    }

    /// The lower edge of the line, 1 at the bottom of the screen. The film is black, so the line is all
    /// there is to see. With the transport bar on the screen there is more, and it is looked at again.
    private func lineEnds(_ when: String, line: UInt = #line) throws -> Double {
        let end = Date().addingTimeInterval(20)
        var picture = XCUIScreen.main.screenshot(), seen: CGRect?
        while Date() < end {
            picture = XCUIScreen.main.screenshot()
            seen = try bright(picture)
            if let seen, seen.height < 0.09, seen.width < 0.5, abs(seen.midX - 0.5) < 0.05 { break }
            seen = nil
            usleep(300_000)
        }
        let shot = XCTAttachment(screenshot: picture)
        shot.name = when
        shot.lifetime = .keepAlways
        add(shot)
        return try XCTUnwrap(seen, "no line alone on the screen, \(when)", line: line).maxY
    }

    private func press(_ button: XCUIRemote.Button) {
        XCUIRemote.shared.press(button)
        usleep(600_000)
    }

    private var focused: String {
        app.descendants(matching: .any).matching(NSPredicate(format: "hasFocus == true")).firstMatch.label
    }

    func testTheLinesAreAtTheBottomAfterAChoiceAndASleep() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_LINES_PORT"] else {
            throw XCTSkip("Run UITests/verify-lines.py")
        }
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        XCTAssertTrue(film.hasFocus)
        press(.playPause)
        _ = try lineEnds("the film plays")

        // The transport bar, the button of the subtitles above it, and the second track.
        press(.select)
        press(.up)
        for way in [XCUIRemote.Button.left, .left, .right, .right] where !focused.hasPrefix("Subtitles") { press(way) }
        press(.select)
        for _ in 0..<5 where !focused.hasPrefix("English · Commentary") { press(.down) }
        XCTAssertTrue(focused.hasPrefix("English · Commentary"), "the focus is on \(focused)")
        press(.select)
        press(.playPause)
        let chosen = try lineEnds("after the choice")
        XCTAssertGreaterThan(chosen, 0.9, "without the bar the line is at the bottom")

        press(.home)
        sleep(2)
        app.activate()
        sleep(4)
        press(.playPause)
        // The bar of the wake has gone.
        sleep(6)
        XCTAssertEqual(try lineEnds("after the sleep"), chosen, accuracy: 0.03, "the line is where it was before the sleep")
    }
}
