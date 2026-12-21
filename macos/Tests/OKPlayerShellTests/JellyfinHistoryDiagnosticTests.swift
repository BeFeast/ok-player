import XCTest
@testable import OKPlayerShell

final class JellyfinHistoryDiagnosticTests: XCTestCase {
    func testOnlyKnownErrorsReceiveSpecificCodes() {
        let transport = "Could not reach Jellyfin. Check the address, connection and TLS certificate."
        XCTAssertEqual(JellyfinHistoryDiagnostic.code(for: nil), "none")
        XCTAssertEqual(JellyfinHistoryDiagnostic.code(for: transport), "transport")
        XCTAssertEqual(JellyfinHistoryDiagnostic.code(for: "Could not read the library response."), "bridge")
        XCTAssertEqual(JellyfinHistoryDiagnostic.code(for: transport + " https://example.invalid/private"), "other")
        XCTAssertEqual(JellyfinHistoryDiagnostic.code(for: "Token=synthetic-credential"), "other")
    }
}
