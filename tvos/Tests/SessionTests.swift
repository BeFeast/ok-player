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

    @MainActor func testHomeWaitsForHiddenParentsAndDoesNotOpenAnUnfilteredPage() async {
        for state in ["ready", "later", "unknown"] {
            var polls = 0
            let session = TVSession(store: MemoryStore(), address: "https://example.org",
                                    device: TVDevice(opensHome: true), waitForPoll: {}) { [self] request in
                switch request["action"] as? String {
                case "connect": return TVReply(user: "Ada")
                case "visibility":
                    XCTAssertEqual(request["check_folders"] as? Bool, true)
                    return TVReply(libraries: [root])
                case "credential": return TVReply(server: "https://example.org", credential: "opaque")
                case "folders":
                    polls += 1
                    if polls == 1 { return TVReply(folders: "loading", hiddenSet: 0) }
                    return TVReply(folders: state, hiddenSet: state == "ready" ? 1 : 0)
                default: XCTFail("Home must not open the first library"); return TVReply()
                }
            }
            await session.pair()
            XCTAssertEqual(polls, 2)
            XCTAssertEqual(session.awaitingFolderIndex, state != "ready")
            XCTAssertEqual(session.libraries, state == "unknown" ? [] : [root])
            XCTAssertEqual(session.error == nil, state != "unknown")
        }
    }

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

    /// #1789: Refresh saves a sign-in whose first list did not come. After Sign Out nothing is saved.
    @MainActor func testASignInIsSavedWithTheFirstListThatComes() async {
        for signsOut in [false, true] {
            let store = MemoryStore()
            var isAway = true
            let session = TVSession(store: store, address: "https://example.org", waitForPoll: {}) { [self] request in
                switch request["action"] as? String ?? "" {
                case "connect": return TVReply(user: "Ada")
                case "visibility": return isAway ? TVReply(error: "Jellyfin does not answer.") : TVReply(libraries: [root])
                case "credential": return TVReply(server: "https://example.org", credential: "opaque")
                default: return TVReply(entries: [])
                }
            }
            await session.pair()
            XCTAssertEqual(session.user, "Ada")
            XCTAssertNil(store.grant, "no list has come")
            isAway = false
            if signsOut { await session.signOut() }
            await session.refresh()
            XCTAssertEqual(store.grant?.credential, signsOut ? nil : "opaque")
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

    private func folder(_ id: Int) -> TVItem {
        TVItem(id: String(id), title: String(id), kind: "Folder", folder: true, collection: nil)
    }

    @MainActor private func browsing(_ children: @escaping (String, Int) -> TVReply) async throws -> TVSession {
        let session = TVSession(store: MemoryStore(try TVGrant.enroll(fields))) { [self] request in
            switch request["action"] as? String {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [root])
            default: return children(request["parent"] as? String ?? "", request["offset"] as? Int ?? 0)
            }
        }
        await session.start()
        return session
    }

    @MainActor func testMissingNoticeFollowsTheFolderAcrossPages() async throws {
        let session = try await browsing { [self] parent, offset in
            guard parent == root.id else { return TVReply(entries: []) }
            if offset == 0 { return TVReply(entries: [folder(1)], nextOffset: 2, missing: "Unavailable") }
            return TVReply(entries: [folder(2)])
        }
        XCTAssertTrue(session.hasMissingItems)
        await session.open([root], offset: 2)
        XCTAssertTrue(session.hasMissingItems)
        await session.open([root, folder(1)])
        XCTAssertFalse(session.hasMissingItems)
    }

    @MainActor func testBackRestoresFolderOnThirdPage() async throws {
        let session = try await browsing { [self] parent, offset in
            guard parent == root.id else { return TVReply(entries: []) }
            return TVReply(entries: (offset..<(offset + 36)).map(folder), nextOffset: offset + 36)
        }
        await session.open([root], offset: 36)
        await session.open([root], offset: 72)
        await session.open([root, folder(89)])
        XCTAssertNil(session.returnFocusID)
        await session.open([root])
        XCTAssertEqual(session.returnFocusID, "89")
        XCTAssertEqual(session.entries.count, 108)
        XCTAssertEqual(session.nextOffset, 108)
        session.didFocusEntry("89")
        XCTAssertNil(session.returnFocusID, "scrolling later must not reclaim focus")
    }

    @MainActor func testLoadMoreGoesOnAtTheFirstNewRow() async throws {
        let song = TVItem(id: "song", title: "Song", kind: "Audio", folder: false, collection: nil)
        var next: Int? = 36
        let session = try await browsing { [self] _, offset in
            switch offset {
            case 0: return TVReply(entries: (0..<36).map(folder), nextOffset: 36)
            // One that is there already, and one that cannot be chosen.
            case 36: return TVReply(entries: [folder(35), song, folder(36), folder(37)], nextOffset: 40)
            case 40: return TVReply(entries: [folder(36), song], nextOffset: next)
            default: return TVReply(entries: [])
            }
        }
        XCTAssertNil(session.returnFocusID, "a library is chosen beside its list")
        await session.open([root], offset: 36)
        XCTAssertEqual(session.returnFocusID, "36")
        next = 44
        await session.open([root], offset: 40)
        XCTAssertNil(session.returnFocusID, "nothing new, and the button is still there")
        await session.open([root], offset: 44)
        XCTAssertNil(session.nextOffset)
        XCTAssertEqual(session.returnFocusID, "37", "the last row, when the button has gone")
    }

    @MainActor func testLoadMoreThatFailsCanBeTriedAgain() async throws {
        var offline = true
        var shown: [Int?] = []
        var session: TVSession!
        session = try await browsing { [self] parent, offset in
            guard parent == root.id else { return TVReply(entries: []) }
            if offset == 0 { return TVReply(entries: [folder(1), album], nextOffset: 2) }
            shown.append(session.nextOffset)
            return offline ? TVReply(error: "Offline") : TVReply(entries: [folder(3)])
        }
        await session.open([root], offset: 2)
        XCTAssertEqual(shown, [2], "the button stays while the page loads")
        XCTAssertEqual(session.error, "Offline")
        XCTAssertEqual(session.entries.count, 2)
        XCTAssertEqual(session.nextOffset, 2)
        XCTAssertNil(session.returnFocusID)
        await session.open([root, album])
        await session.open([root])
        XCTAssertEqual(session.returnFocusID, album.id, "the list still counts as listed")
        offline = false
        await session.open([root], offset: 2)
        XCTAssertNil(session.error)
        XCTAssertEqual(session.returnFocusID, "3")
    }

    @MainActor func testAnOpenedFolderStartsAtItsFirstRowThatCanBeChosen() async throws {
        let song = TVItem(id: "song", title: "Song", kind: "Audio", folder: false, collection: nil)
        var reply = TVReply(entries: [song, folder(1), folder(2)])
        let session = try await browsing { [self] parent, _ in
            parent == root.id ? TVReply(entries: [album]) : reply
        }
        await session.open([root, album])
        XCTAssertEqual(session.returnFocusID, "1")
        for empty in [TVReply(entries: []), TVReply(entries: [song]), TVReply(error: "Offline")] {
            await session.open([root])
            reply = empty
            await session.open([root, album])
            XCTAssertNil(session.returnFocusID)
        }
    }

    @MainActor func testRefusalRestoresFocusBesideClosedFolder() async throws {
        let session = try await browsing { [self] parent, _ in
            parent == root.id ? TVReply(entries: [folder(1), album, folder(2)])
                : TVReply(error: "Access denied", accessDenied: true)
        }
        await session.open([root, album])
        XCTAssertEqual(session.entries, [folder(1), folder(2)])
        XCTAssertEqual(session.returnFocusID, "2")
    }

    @MainActor func testRefusalSkipsDisabledRows() async throws {
        let unavailable = TVItem(id: "track", title: "Song", kind: "Audio", folder: false, collection: nil)
        let session = try await browsing { [self] parent, _ in
            parent == root.id ? TVReply(entries: [folder(1), album, unavailable])
                : TVReply(error: "Access denied", accessDenied: true)
        }
        await session.open([root, album])
        XCTAssertEqual(session.returnFocusID, "1")
    }

    @MainActor func testBackWhenLastFolderDisappearsUsesPreviousRow() async throws {
        var rows = [folder(1), folder(2), album]
        let session = try await browsing { [self] parent, _ in
            TVReply(entries: parent == root.id ? rows : [])
        }
        await session.open([root, album])
        rows.removeLast()
        await session.open([root])
        XCTAssertEqual(session.returnFocusID, "2")
    }

    @MainActor func testNestedFoldersRestoreTheirOwnRowsByID() async throws {
        var rows = [folder(1), album]
        let session = try await browsing { [self] parent, _ in
            TVReply(entries: parent == root.id ? rows : [folder(2), folder(3)])
        }
        await session.open([root, album])
        await session.open([root, album, folder(3)])
        await session.open([root, album])
        XCTAssertEqual(session.returnFocusID, "3")
        rows.reverse()
        await session.open([root])
        XCTAssertEqual(session.returnFocusID, album.id)
    }

    @MainActor func testARefusedFolderReturnsToTheOneAboveIt() async throws {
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
        XCTAssertEqual(session.path, [root])
        XCTAssertEqual(session.libraries, [root])
        XCTAssertTrue(session.entries.isEmpty, "the refused folder is closed")
    }

    /// Two libraries: `films`, which the server refuses while `reply` says so, and `root`.
    @MainActor private func twoLibraries(_ reply: @escaping (_ offset: Int) -> TVReply,
                                         asked: @escaping (String) -> Void = { _ in }) async throws -> TVSession {
        let films = TVItem(id: "films", title: "Films", kind: "CollectionFolder", folder: true, collection: "movies")
        let session = TVSession(store: MemoryStore(try TVGrant.enroll(fields))) { [self] request in
            switch request["action"] as? String {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [root, films])
            case "children":
                let parent = request["parent"] as? String ?? ""
                asked(parent)
                if parent == films.id { return reply(request["offset"] as? Int ?? 0) }
                return parent == root.id ? TVReply(entries: [album], nextOffset: 36) : TVReply(entries: [])
            default: return TVReply()
            }
        }
        await session.start()
        return session
    }

    @MainActor func testARefusedLibraryLeavesTheOtherOneOnScreenAndIsAskedForAgain() async throws {
        var asked = [String](), refused = true
        let movie = TVItem(id: "movie", title: "Example", kind: "Movie", folder: false, collection: nil,
                           video: TVVideo(id: "Movie"))
        let session = try await twoLibraries({ _ in
            refused ? TVReply(error: "Access denied", accessDenied: true,
                              closed: [TVClosedFolder(root: "films", id: "films")]) : TVReply(entries: [movie])
        }, asked: { asked.append($0) })
        let films = session.libraries[1]
        session.present(movie)
        let video = session.presentation?.id
        await session.open([films])
        XCTAssertEqual(session.error, "Access denied")
        XCTAssertEqual(session.libraries, [root, films])
        XCTAssertEqual(session.path, [root])
        XCTAssertEqual(session.entries, [album])
        XCTAssertEqual(session.nextOffset, 36)
        XCTAssertEqual(session.presentation?.id, video)
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(asked, ["root", "films"])
        refused = false
        await session.open([films])
        XCTAssertNil(session.error)
        XCTAssertEqual(session.path, [films])
        XCTAssertEqual(session.entries, [movie])
    }

    @MainActor func testASecondFailureHasItsOwnReason() async throws {
        var answer = TVReply(error: "Access denied", accessDenied: true)
        let session = try await twoLibraries { _ in answer }
        let films = session.libraries[1]
        await session.open([films])
        answer = TVReply(error: "Offline")
        await session.open([films])
        XCTAssertEqual(session.error, "Offline")
    }

    @MainActor func testARefusalFurtherDownALibraryClosesItsPage() async throws {
        let session = try await twoLibraries { offset in
            offset == 0 ? TVReply(entries: [], nextOffset: 36) : TVReply(error: "Access denied", accessDenied: true)
        }
        let films = session.libraries[1]
        await session.open([films])
        XCTAssertNil(session.error)
        await session.open([films], offset: 36)
        XCTAssertEqual(session.error, "Access denied")
        XCTAssertTrue(session.path.isEmpty)
        XCTAssertNil(session.nextOffset)
        XCTAssertEqual(session.libraries.count, 2)
    }

    @MainActor func testARefusedFolderThatWasOpenReadsTheOneAboveItAgain() async throws {
        var asked = [String]()
        let session = TVSession(store: MemoryStore(try TVGrant.enroll(fields))) { [self] request in
            switch request["action"] as? String {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [root])
            default:
                let parent = request["parent"] as? String ?? "", offset = request["offset"] as? Int ?? 0
                asked.append("\(parent) \(offset)")
                if parent == root.id { return TVReply(entries: [album]) }
                return offset == 0 ? TVReply(entries: [], nextOffset: 36)
                    : TVReply(error: "Access denied", accessDenied: true)
            }
        }
        await session.start()
        await session.open([root, album])
        await session.open([root, album], offset: 36)
        XCTAssertEqual(asked, ["root 0", "album 0", "album 36", "root 0"])
        XCTAssertEqual(session.path, [root])
        XCTAssertEqual(session.entries, [album])
        XCTAssertEqual(session.error, "Access denied")
    }

    @MainActor func testAPageThatWasStillOnItsWayIsReadAgain() async throws {
        var asked = [String](), chosen: [TVItem]?
        var session: TVSession!
        session = try await twoLibraries({ _ in TVReply(error: "Access denied", accessDenied: true) }, asked: { asked.append($0) })
        let films = session.libraries[1]
        let send = session.send
        let slow = TVSession(store: MemoryStore(try TVGrant.enroll(fields))) { request in
            if request["action"] as? String == "children", let other = chosen {
                chosen = nil
                await session.open(other) // before the answer
            }
            return await send(request)
        }
        session = slow
        await slow.start()
        asked = []
        chosen = [films]
        await slow.open([root])
        XCTAssertEqual(asked, ["films", "root", "root"])
        XCTAssertEqual(slow.path, [root])
        XCTAssertEqual(slow.entries, [album])
        XCTAssertEqual(slow.error, "Access denied")
    }

    /// Answers of the server that come when the test says so.
    @MainActor private final class Held {
        var asked = [String]()
        private var waiting = [String: CheckedContinuation<TVReply, Never>]()
        func wait(_ page: String) async -> TVReply { await withCheckedContinuation { waiting[page] = $0 } }
        func answer(_ page: String, _ reply: TVReply) async {
            await until(page) { self.waiting[page] != nil }
            waiting.removeValue(forKey: page)?.resume(returning: reply)
        }
        func isAsked(_ page: String) async { await until(page) { self.asked.last == page } }
        /// Never for ever: a session that goes wrong must fail the test, not hang it.
        private func until(_ page: String, _ ready: () -> Bool) async {
            for _ in 0..<100_000 where !ready() { await Task.yield() }
            if !ready() { XCTFail("nobody asks for \(page), but for \(asked)") }
        }
    }

    private let disc = TVItem(id: "disc", title: "One", kind: "Folder", folder: true, collection: nil)

    /// Only the first pages of root and album answer immediately.
    @MainActor private func heldLibraries(_ held: Held, rootFails: @escaping () -> Bool = { false }) async throws -> TVSession {
        let films = TVItem(id: "films", title: "Films", kind: "CollectionFolder", folder: true, collection: "movies")
        let session = TVSession(store: MemoryStore(try TVGrant.enroll(fields))) { [self] request in
            switch request["action"] as? String {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [root, films])
            case "children":
                let page = "\(request["parent"] as? String ?? "") \(request["offset"] as? Int ?? 0)"
                held.asked.append(page)
                switch page {
                case "root 0": return rootFails() ? TVReply(error: "Offline") : TVReply(entries: [album])
                case "album 0": return TVReply(entries: [disc], nextOffset: 36)
                case "films 0" where held.asked.filter({ $0 == page }).count == 2:
                    return await held.wait("second films")
                default: return await held.wait(page)
                }
            default: return TVReply()
            }
        }
        await session.start()
        await session.open([root, album])
        return session
    }

    private let refusal = TVReply(error: "Access denied", accessDenied: true)

    @MainActor func testChoosingARefusedLibraryTwiceReturnsToTheLastFolderRead() async throws {
        let held = Held(), session = try await heldLibraries(held)
        let films = session.libraries[1]
        let first = Task { await session.open([films]) }
        await held.isAsked("films 0")
        let second = Task { await session.open([films]) }
        await held.answer("second films", refusal)
        await second.value
        await held.answer("films 0", refusal)
        await first.value
        XCTAssertEqual(session.path, [root, album])
        XCTAssertEqual(session.entries, [disc])
        XCTAssertEqual(session.nextOffset, 36)
        XCTAssertEqual(session.error, "Access denied")
    }

    @MainActor func testOpeningAChildClosedByLoadMoreReturnsToTheLibraryWithTheRefusal() async throws {
        let held = Held(), session = try await heldLibraries(held)
        let more = Task { await session.open([root, album], offset: 36) }
        await held.isAsked("album 36")
        let child = try XCTUnwrap(session.entries.first)
        let chosen = Task { await session.open([root, album, child]) }
        await held.isAsked("disc 0")
        var denied = refusal
        denied.closed = [TVClosedFolder(root: root.id, id: disc.id)]
        await held.answer("album 36", denied)
        await more.value
        await held.answer("disc 0", TVReply(error: "Check the Jellyfin request and try again."))
        await chosen.value
        XCTAssertEqual(session.error, "Access denied")
        XCTAssertEqual(session.path, [root])
        XCTAssertEqual(session.entries, [album])
    }

    @MainActor func testARefusalThatCameTooLateIsNotForgotten() async throws {
        let held = Held(), session = try await heldLibraries(held)
        let late = Task { await session.open([root, album], offset: 36) }
        await held.isAsked("album 36")
        let films = Task { await session.open([session.libraries[1]]) }
        await held.isAsked("films 0")
        await held.answer("album 36", refusal)
        await late.value
        XCTAssertNil(session.error, "the viewer waits for something else")
        await held.answer("films 0", refusal)
        await films.value
        XCTAssertEqual(held.asked.last, "root 0", "the album is closed")
        XCTAssertEqual(session.path, [root])
        XCTAssertEqual(session.error, "Access denied")
    }

    @MainActor func testARefusalFromBeforeARefreshSaysNothingAboutTheNewList() async throws {
        let held = Held(), session = try await heldLibraries(held)
        let late = Task { await session.open([root, album], offset: 36) }
        await held.isAsked("album 36")
        await session.refresh()
        XCTAssertEqual(session.entries, [album])
        await held.answer("album 36", refusal)
        await late.value
        let films = Task { await session.open([session.libraries[1]]) }
        await held.answer("films 0", refusal)
        await films.value
        XCTAssertEqual(session.path, [root])
        XCTAssertEqual(session.entries, [album])
    }

    @MainActor func testAFolderThatIsListedAgainIsNotClosedAnyMore() async throws {
        let held = Held(), session = try await heldLibraries(held)
        let more = Task { await session.open([root, album], offset: 36) }
        await held.answer("album 36", refusal)
        await more.value
        XCTAssertEqual(session.entries, [album], "the library has listed it again")
        let films = Task { await session.open([session.libraries[1]]) }
        await held.answer("films 0", refusal)
        await films.value
        XCTAssertEqual(session.entries, [album])
    }

    @MainActor func testAnErrorOfTheFolderAboveIsNotHiddenByTheRefusal() async throws {
        var fails = false
        let held = Held(), session = try await heldLibraries(held, rootFails: { fails })
        fails = true
        let more = Task { await session.open([root, album], offset: 36) }
        await held.answer("album 36", refusal)
        await more.value
        XCTAssertEqual(session.path, [root])
        XCTAssertEqual(session.error, "Offline")
    }

    @MainActor func testAnOrdinaryErrorClosesNothing() async throws {
        let session = try await twoLibraries { _ in TVReply(error: "This account is closed now.") }
        let films = session.libraries[1]
        await session.open([films])
        XCTAssertEqual(session.error, "This account is closed now.")
        XCTAssertEqual(session.path, [films])
        XCTAssertEqual(session.libraries.count, 2)
        XCTAssertEqual(session.user, "Ada")
        await session.open([root])
        XCTAssertEqual(session.entries, [album])
    }

    @MainActor func testAnExpiredSignInStillClosesEverything() async throws {
        let session = try await twoLibraries { _ in TVReply(error: "Sign in again", expired: true) }
        await session.open([session.libraries[1]])
        XCTAssertNil(session.user)
        XCTAssertTrue(session.libraries.isEmpty && session.path.isEmpty && session.entries.isEmpty)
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

extension SessionTests {
    func testManifestCannotRedirectPlayerOffLoopbackOrCarryCredentials() {
        let local = "http://127.0.0.1:45678/record/master.m3u8"
        XCTAssertEqual(TVStream.manifest(local)?.absoluteString, local)
        for rejected in [
            "https://example.org:4810/master.m3u8", "http://127.0.0.1:81/track.mp4",
            "http://127.0.0.1:81@example.org/master.m3u8", "http://name@127.0.0.1:81/master.m3u8",
            local + "?api_key=example", local + "#extra", "file:///movie.m3u8",
        ] {
            XCTAssertNil(TVStream.manifest(rejected))
        }
    }

    @MainActor func testMovieRequiresManualSelectionAndUsesVideoGrantThenReturnsToSameFolder() async throws {
        let movie = TVItem(id: "movie", title: "Example", kind: "Movie", folder: false,
                           collection: nil, video: TVVideo(id: "ExactMovie"))
        let episode = TVItem(id: "episode", title: "Example", kind: "Episode", folder: false,
                             collection: nil, video: TVVideo(id: "ExactEpisode"))
        let view = TVItem(id: "view", title: "Films", kind: "CollectionFolder", folder: true, collection: "movies")
        let store = MemoryStore(try TVGrant.enroll(fields))
        var calls = [String]()
        let session = TVSession(store: store) { [self] request in
            let action = request["action"] as? String ?? ""
            calls.append(action)
            switch action {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [view])
            case "children": return TVReply(entries: [movie, episode, album])
            case "tvplay":
                XCTAssertEqual(request["id"] as? String, calls.contains("tvstop") ? "ExactEpisode" : "ExactMovie")
                return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8")
            case "tvstop": return TVReply()
            default: XCTFail("Unexpected request"); return TVReply()
            }
        }
        await session.start()
        XCTAssertEqual(calls, ["restore", "visibility", "children"])
        XCTAssertNil(session.presentation)
        session.play(album)
        var stale = movie
        stale.video = TVVideo(id: "Other")
        session.play(stale)
        XCTAssertNil(session.presentation)
        session.play(movie)
        let first = try XCTUnwrap(session.presentation)
        let url = await session.stream(first)
        XCTAssertNotNil(url)
        session.report(first, phase: .playing, seconds: 4, hasVideo: true)
        session.closeVideo(first)
        XCTAssertEqual(session.playback.phase, .stopped)
        XCTAssertEqual(session.playback.playedSeconds, 4)
        XCTAssertEqual(session.entries, [movie, episode, album])
        XCTAssertEqual(session.path, [view])
        session.play(episode)
        let second = try XCTUnwrap(session.presentation)
        let secondURL = await session.stream(second)
        XCTAssertNotNil(secondURL)
        XCTAssertEqual(Array(calls.suffix(3)), ["tvplay", "tvstop", "tvplay"])
        session.closeVideo(first)
        XCTAssertEqual(session.presentation?.id, second.id)
        session.closeVideo(second, phase: .ended)
        XCTAssertEqual(session.playback.phase, .ended)
        XCTAssertNotNil(store.grant)
    }

    @MainActor func testPlaybackErrorAllowsRetryAndRetainsAccount() async throws {
        let film = TVItem(id: "movie", title: "Film", kind: "Movie", folder: false,
                          collection: nil, video: TVVideo(id: "actual"))
        let store = MemoryStore(try TVGrant.enroll(fields))
        var retry = false
        let session = TVSession(store: store) { [self] request in
            switch request["action"] as? String {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [root])
            case "children": return TVReply(entries: [film])
            case "tvstop": retry = true; return TVReply()
            default:
                return retry ? TVReply(stream: "http://127.0.0.1:3999/a/master.m3u8") : TVReply(error: "Offline")
            }
        }
        await session.start()
        session.play(film)
        let request = try XCTUnwrap(session.presentation)
        let failed = await session.stream(request)
        XCTAssertNil(failed)
        XCTAssertEqual(session.playback.phase, .failed)
        session.releaseStream(request)
        let recovered = await session.stream(request)
        XCTAssertNotNil(recovered)
        session.closeVideo(request)
        XCTAssertNotNil(store.grant)
        XCTAssertEqual(session.user, "Ada")
    }

    func testReceiptProgressRequiresRealAdvancementAndVideo() throws {
        var progress = TVVideoProgress()
        for time in [0.0, 0.25, 0.5] {
            progress.observe(position: time, playing: true, displaying: false)
        }
        progress.observe(position: 1, playing: true, displaying: true)
        progress.observe(position: 20, playing: true, displaying: true)
        progress.observe(position: 20.25, playing: false, displaying: true)
        XCTAssertEqual(progress.seconds, 0)
        progress.observe(position: 20.25, playing: true, displaying: true)
        progress.observe(position: 20.5, playing: true, displaying: true)
        XCTAssertEqual(progress.seconds, 0.25)
        let data = try JSONEncoder().encode(TVPlayback(phase: .playing, playedSeconds: progress.seconds, hasVideo: true))
        let report = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(report.keys), Set(["phase", "playedSeconds", "hasVideo"]))
    }

    @MainActor func testFullScreenFailureRecordsOnlyStageAndCodesWithoutLibraryObserver() async throws {
        let film = TVItem(id: "movie", title: "Film", kind: "Movie", folder: false,
                          collection: nil, video: TVVideo(id: "actual"))
        let store = MemoryStore(try TVGrant.enroll(fields))
        var records = [TVPlayback]()
        let session = TVSession(store: store, recordPlayback: { state, playback in
            XCTAssertTrue(state.authenticated && state.folderLoaded)
            records.append(playback)
        }) { [self] request in
            switch request["action"] as? String {
            case "restore": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [root])
            case "children": return TVReply(entries: [film])
            default: return TVReply(stream: "http://127.0.0.1:3999/a/master.m3u8")
            }
        }
        await session.start()
        session.play(film)
        let request = try XCTUnwrap(session.presentation)
        _ = await session.stream(request)
        let underlying = NSError(domain: NSURLErrorDomain, code: -1004)
        let error = NSError(domain: "Player", code: -11800, userInfo: [
            NSUnderlyingErrorKey: underlying, NSLocalizedDescriptionKey: "private error text"
        ])
        session.reportFailure(request, at: .player, error: error, streamCode: 502)
        XCTAssertEqual(records.last?.phase, .failed)
        XCTAssertTrue(records.dropLast().allSatisfy { $0.phase == .loading }, "only the opening times change")
        let count = records.count
        let data = try JSONEncoder().encode(XCTUnwrap(records.last))
        let report = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(report.keys), Set(["phase", "playedSeconds", "hasVideo", "failureStage", "opening",
                                              "errorCode", "underlyingCode", "streamCode"]))
        XCTAssertEqual(report["failureStage"] as? String, "player")
        XCTAssertEqual(report["errorCode"] as? Int, -11800)
        XCTAssertEqual(report["underlyingCode"] as? Int, -1004)
        XCTAssertEqual(report["streamCode"] as? Int, 502)
        session.closeVideo(request)
        XCTAssertEqual(records.count, count)
    }
}
