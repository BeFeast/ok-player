import XCTest
@testable import OKPlayerShell

final class JellyfinKeychainStoreTests: XCTestCase {
    func testReplacementReopensAndDeletesOriginalProfileItem() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }

        // Model the pinned helper for one verified signing identity. Each
        // player instance must supply the same profile and account on disk.
        var items: [String: Data] = [:]
        let helper: JellyfinKeychainStore.Helper = { operation, request in
            guard request["operation"] == operation.rawValue,
                  let profile = request["profile"], profile.count == 64,
                  let account = request["account"], UUID(uuidString: account) != nil else { return .failed }
            let key = profile + account
            switch operation {
            case .save:
                guard let value = request["data"], let data = Data(base64Encoded: value),
                      items[key] == nil else { return .failed }
                items[key] = data
                return .success(Data())
            case .read:
                guard let data = items[key] else { return .missing }
                return .success(data)
            case .delete:
                guard items.removeValue(forKey: key) != nil else { return .missing }
                return .success(Data())
            }
        }
        func launch() -> JellyfinKeychainStore {
            JellyfinKeychainStore(directory: directory, bundleID: "uk.oklabs.ok-player", helper: helper)
        }

        let session = JellyfinSavedSession(server: "https://video.example.org", credential: "opaque-grant")
        let saved = expectation(description: "Saved by previous build")
        launch().save(session) { success in
            XCTAssertTrue(success)
            saved.fulfill()
        }
        wait(for: [saved], timeout: 3)
        XCTAssertEqual(items.count, 1)
        let files = try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
        XCTAssertEqual(files.count, 1)
        let reference = try String(contentsOf: XCTUnwrap(files.first), encoding: .utf8)
        XCTAssertNotNil(UUID(uuidString: reference))

        let replacement = launch()
        let read = expectation(description: "Same grant after replacement")
        replacement.read { result in
            let restored = try? result.get()
            XCTAssertEqual(restored?.server, session.server)
            XCTAssertEqual(restored?.credential, session.credential)
            read.fulfill()
        }
        wait(for: [read], timeout: 3)
        let deleted = expectation(description: "Removed by replacement")
        replacement.forget { success in
            XCTAssertTrue(success)
            deleted.fulfill()
        }
        wait(for: [deleted], timeout: 3)
        XCTAssertTrue(items.isEmpty)
        XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: directory.path).isEmpty)
    }
}
