import AppKit
import XCTest
@testable import OKPlayerShell

final class TestBuildTests: XCTestCase {
    private func bundle(_ extra: [String: Any]) throws -> Bundle {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        let app = root.appendingPathComponent("Example.app")
        let contents = app.appendingPathComponent("Contents")
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        let plist: [String: Any] = [
            "CFBundleIdentifier": "invalid.example.\(UUID().uuidString)", "CFBundlePackageType": "APPL",
            "CFBundleVersion": "42.7", "CFBundleShortVersionString": "0.11.0", "OKPReleaseChannel": "Beta",
        ].merging(extra) { $1 }
        try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            .write(to: contents.appendingPathComponent("Info.plist"))
        return try XCTUnwrap(Bundle(url: app))
    }

    private func texts(in view: NSView) -> [String] {
        ((view as? NSTextField).map { [$0.stringValue] } ?? []) + view.subviews.flatMap { texts(in: $0) }
    }

    @MainActor
    func testATestBuildNamesItselfAndWhatItCarriesInAbout() throws {
        let app = try bundle(["OKPReleaseChannel": "Test build", "OKPTestBase": "main 42 (01234567)",
                              "OKPTestRepairs": ["#7", "card 3"]])
        let about = AboutDiagnostics(bundle: app, runtime: nil)
        XCTAssertEqual(about.app.first { $0.name == "Channel" }?.value, "Test build")
        XCTAssertEqual(about.app.first { $0.name == "Based on" }?.value, "main 42 (01234567)")
        XCTAssertEqual(about.app.first { $0.name == "Repairs" }?.value, "#7, card 3")
        let shown = texts(in: AboutPane(diagnostics: about))
        XCTAssertTrue(shown.contains("Test build"))
        XCTAssertTrue(shown.contains("main 42 (01234567) + #7 + card 3"))
    }

    @MainActor
    func testAPublishedBuildShowsNoMark() throws {
        let about = AboutDiagnostics(bundle: try bundle([:]), runtime: nil)
        XCTAssertNil(about.testBuild)
        XCTAssertNil(about.app.first { $0.name == "Based on" || $0.name == "Repairs" })
        XCTAssertFalse(texts(in: AboutPane(diagnostics: about)).contains("Test build"))
    }
}
