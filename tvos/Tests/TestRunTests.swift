import XCTest
@testable import TVSession

final class TestRunTests: XCTestCase {
    func testViewerLaunchClearsThePreviousRunEvenAfterAnInterruptedTest() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let file = directory.appendingPathComponent("TestRun.json")
        for next in [nil, "", "not-a-uuid"] as [String?] {
            let run = UUID()
            let before = Int(Date().timeIntervalSince1970)
            try TVTestRun.record(in: directory, run: run.uuidString.lowercased(), build: "23")
            let value = try JSONDecoder().decode(TVTestRun.self, from: Data(contentsOf: file))
            XCTAssertEqual(value.version, 1)
            XCTAssertEqual(value.pid, ProcessInfo.processInfo.processIdentifier)
            XCTAssertEqual(value.run, run)
            XCTAssertEqual(value.build, 23)
            XCTAssertGreaterThanOrEqual(value.launchedAt, before)
            try TVTestRun.record(in: directory, run: next, build: "23")
            XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        }
    }
}
