import XCTest
@testable import TVSession

private final class MemoryStore: TVStore {
    var grant: TVGrant?
    var source: TVGrantSource = .keychain
    init(_ grant: TVGrant? = nil) { self.grant = grant }
    func save(_ grant: TVGrant?) throws { self.grant = grant }
    func load() throws -> TVGrant? { grant }
}

final class SessionTests: XCTestCase {
    private let fields = [
        "OKP_TV_SERVER_URL": "https://example.org/jf/",
        "OKP_TV_ACCESS_TOKEN": "example-grant",
        "OKP_TV_DEVICE_ID": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
        "OKP_TV_USER_ID": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "OKP_TV_SERVER_ID": "cccccccccccccccccccccccccccccccc",
    ]
    private let hidden = ["dddddddddddddddddddddddddddddddd"]
    private let root = TVItem(id: "root", title: "Music", kind: "CollectionFolder", folder: true, collection: "music")
    private let album = TVItem(id: "album", title: "Live", kind: "MusicAlbum", folder: true, collection: nil)

    func testEnrollmentRequiresSecureOriginAndValidIdentity() throws {
        for value in ["http://example.org", "https://name:pw@example.org", "https://example.org?a=b", "https://example.org/#a"] {
            var copy = fields
            copy["OKP_TV_SERVER_URL"] = value
            XCTAssertThrowsError(try TVGrant.enroll(copy))
        }
        for key in ["OKP_TV_ACCESS_TOKEN", "OKP_TV_DEVICE_ID", "OKP_TV_SERVER_ID", "OKP_TV_USER_ID", "OKP_TV_PRIVATE_LIBRARIES"] {
            var copy = fields
            copy[key] = "invalid\n"
            XCTAssertThrowsError(try TVGrant.enroll(copy))
        }
    }

    @MainActor func testAutomaticLaunchUsesRestoreThenProtectedViewsAndFirstPage() async throws {
        var json: [String: Any] = fields
        json["OKP_TV_PRIVATE_LIBRARIES"] = hidden
        let grant = try TVGrant.enroll(file: JSONSerialization.data(withJSONObject: json))
        XCTAssertEqual(grant.server, "https://example.org/jf")
        let payload = try XCTUnwrap(Data(base64Encoded: grant.credential))
        let record = try XCTUnwrap(JSONSerialization.jsonObject(with: payload) as? [String: Any])
        XCTAssertEqual(record["token"] as? String, fields["OKP_TV_ACCESS_TOKEN"])
        XCTAssertEqual(record["server_id"] as? String, fields["OKP_TV_SERVER_ID"])
        var actions = [String]()
        let session = TVSession(store: MemoryStore(grant)) { [self] request in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "restore":
                XCTAssertEqual(request["credential"] as? String, grant.credential)
                return TVReply(user: "Ada", verifiedLAN: true)
            case "visibility":
                XCTAssertEqual(request["private_libraries"] as? [String], hidden)
                XCTAssertEqual(request["show_adult"] as? Bool, false)
                XCTAssertEqual(request["libraries"] as? Bool, true)
                return TVReply(libraries: [root])
            case "children":
                XCTAssertEqual(request["root"] as? String, root.id)
                XCTAssertEqual(request["music"] as? Bool, true)
                return TVReply(entries: [album])
            default: XCTFail("Unexpected request"); return TVReply()
            }
        }
        await session.start()
        await session.start()
        XCTAssertEqual(actions, ["restore", "visibility", "children"])
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(session.entries, [album])
        XCTAssertTrue(session.verifiedLAN)
        XCTAssertEqual(session.connectivity.source, .keychain)
        XCTAssertTrue(session.connectivity.folderLoaded)
        let data = try JSONEncoder().encode(session.connectivity)
        let report = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(report.keys), Set(["source", "authenticated", "saved", "verifiedLAN",
                                              "libraries", "entries", "folderLoaded", "busy", "failed"]))
        XCTAssertEqual(report["entries"] as? Int, 1)
    }

    @MainActor func testUnavailableServerKeepsKeychainGrantAndExpiredSessionClearsIt() async throws {
        let store = MemoryStore(try TVGrant.enroll(fields))
        var expired = false
        let session = TVSession(store: store) { request in
            request["action"] as? String == "disconnect" ? TVReply() : TVReply(error: "Offline", expired: expired)
        }
        await session.start()
        XCTAssertNotNil(store.grant)
        XCTAssertNil(session.user)
        expired = true
        await session.retry()
        XCTAssertNil(store.grant)
        XCTAssertTrue(session.entries.isEmpty)
    }

    @MainActor func testDeniedChildClearsAllPriorGrants() async throws {
        let session = TVSession(store: MemoryStore(try TVGrant.enroll(fields))) { [self] request in
            switch request["action"] as? String {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [root])
            default:
                if request["parent"] as? String == root.id { return TVReply(entries: [album]) }
                return TVReply(error: "Access denied", accessDenied: true)
            }
        }
        await session.start()
        XCTAssertEqual(session.entries, [album])
        await session.open([root, album])
        XCTAssertEqual(session.error, "Access denied")
        XCTAssertTrue(session.connectivity.failed)
        XCTAssertFalse(session.connectivity.folderLoaded)
        XCTAssertTrue(session.path.isEmpty)
        XCTAssertTrue(session.libraries.isEmpty)
        XCTAssertTrue(session.entries.isEmpty)
    }

    @MainActor func testQuickConnectPersistsOnlyHTTPSAfterPolicyAndSignOutForgetsIt() async {
        for address in ["https://example.org", "http://example.org"] {
            var actions = [String]()
            let store = MemoryStore()
            let session = TVSession(store: store, address: address, waitForPoll: {}) { request in
                let action = request["action"] as? String ?? ""
                actions.append(action)
                switch action {
                case "connect": return TVReply(code: "123456")
                case "poll": return TVReply(user: "Ada")
                case "visibility": return TVReply(libraries: [])
                case "credential": return TVReply(server: address, credential: "opaque")
                default: return TVReply()
                }
            }
            await session.pair()
            let secure = address.hasPrefix("https://")
            XCTAssertEqual(actions, ["connect", "poll", "visibility"] + (secure ? ["credential"] : []))
            XCTAssertEqual(store.grant != nil, secure)
            XCTAssertNil(session.code)
            await session.signOut()
            XCTAssertNil(session.user)
            XCTAssertEqual(session.connectivity.source, .none)
            XCTAssertNil(store.grant)
        }
    }
}
