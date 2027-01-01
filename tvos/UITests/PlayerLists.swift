import XCTest

/// The lists in the transport bar of the player. tvOS opens one as soon as the focus is on its button, and
/// puts the focus on a row, so the name of the button alone does not tell where the focus is.
extension XCTestCase {
    func pressRemote(_ button: XCUIRemote.Button) {
        XCUIRemote.shared.press(button)
        usleep(600_000)
    }

    /// The focus takes its time. Another press before it has moved would go one row too far.
    private func step(_ button: XCUIRemote.Button, in app: XCUIApplication) {
        let before = focus(in: app)
        XCUIRemote.shared.press(button)
        for _ in 0..<10 {
            usleep(200_000)
            if focus(in: app) != before { return }
        }
    }

    func focus(in app: XCUIApplication) -> String {
        app.descendants(matching: .any).matching(NSPredicate(format: "hasFocus == true")).firstMatch.label
    }

    func shows(_ label: String, in app: XCUIApplication) -> Bool {
        app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", label)).firstMatch.exists
    }

    func keepPicture(_ name: String) {
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    /// From the picture to the list of exactly this name, open. `row` is in this list and in no other one.
    /// `paused`: Select would start the film.
    func openList(_ name: String, with row: String, paused: Bool = false, in app: XCUIApplication, line: UInt = #line) {
        if !paused { pressRemote(.select) }
        pressRemote(.up)
        var seen: [String] = []
        for way in [nil] + Array(repeating: XCUIRemote.Button.right, count: 3) + Array(repeating: .left, count: 5) {
            if let way { pressRemote(way) }
            // A paused film hides its buttons after a while.
            if focus(in: app).isEmpty { pressRemote(.up) }
            let at = focus(in: app)
            seen.append(at)
            if at == name, !shows(row, in: app) { pressRemote(.select) }
            if shows(name, in: app), shows(row, in: app) { return }
        }
        keepPicture("no list \(name)")
        XCTFail("no list \(name) with \(row), the focus went over \(seen)", line: line)
    }

    /// The one of `rows` that has the focus. A row that is on, or loads, says more than its name, and one name can
    /// be the beginning of another.
    private func focused(_ rows: [String], in app: XCUIApplication) -> String? {
        let label = focus(in: app)
        return rows.filter { label.contains($0) }.max { $0.count < $1.count }
    }

    /// `rows` of the open list from the top.
    func chooseRow(_ row: String, of rows: [String], in app: XCUIApplication, line: UInt = #line) {
        for name in rows { XCTAssertTrue(shows(name, in: app), name, line: line) }
        for _ in rows where focused(rows, in: app) != rows[0] { step(.up, in: app) }
        for _ in rows where focused(rows, in: app) != row { step(.down, in: app) }
        XCTAssertEqual(focused(rows, in: app), row, "the focus is on \(focus(in: app))", line: line)
        pressRemote(.select)
    }

    /// What is bright on the screen, in parts of its width and height. Nil: nothing is.
    func bright(_ picture: XCUIScreenshot) throws -> CGRect? {
        let (width, height) = (960, 540)
        var pixels = [UInt8](repeating: 0, count: width * height)
        let context = try XCTUnwrap(CGContext(data: &pixels, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
                                              space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue))
        context.draw(try XCTUnwrap(picture.image.cgImage), in: CGRect(x: 0, y: 0, width: width, height: height))
        var (left, right, top, bottom) = (width, -1, height, -1)
        for y in 0..<height {
            for x in 0..<width where pixels[y * width + x] > 110 {
                (left, right, top, bottom) = (min(left, x), max(right, x), min(top, y), max(bottom, y))
            }
        }
        guard bottom >= 0 else { return nil }
        return CGRect(x: Double(left) / Double(width), y: Double(top) / Double(height),
                      width: Double(right + 1 - left) / Double(width), height: Double(bottom + 1 - top) / Double(height))
    }

    /// The lower edge of the line, 1 at the bottom of the screen. The film is black, so the line is all there is to
    /// see: a loading mark or the transport bar makes it more, and it is looked at again. A mark alone is too narrow
    /// for a line.
    func lineAlone(_ when: String, line: UInt = #line) throws -> Double {
        let end = Date().addingTimeInterval(20)
        var picture = XCUIScreen.main.screenshot(), seen: CGRect?
        while Date() < end {
            picture = XCUIScreen.main.screenshot()
            seen = try bright(picture)
            if let seen, seen.height < 0.09, (0.06..<0.5).contains(seen.width), abs(seen.midX - 0.5) < 0.05 { break }
            seen = nil
            usleep(300_000)
        }
        let shot = XCTAttachment(screenshot: picture)
        shot.name = when
        shot.lifetime = .keepAlways
        add(shot)
        return try XCTUnwrap(seen, "no line alone on the screen, \(when)", line: line).maxY
    }
}
