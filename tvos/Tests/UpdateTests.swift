import XCTest
@testable import TVSession

final class UpdateTests: XCTestCase {
    private func withMailbox(_ run: (TVUpdateMailbox, URL) throws -> Void) throws {
        let name = UUID().uuidString
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(name)
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer {
            defaults.removePersistentDomain(forName: name)
            try? FileManager.default.removeItem(at: directory)
        }
        let box = TVUpdateMailbox(directory: directory, defaults: defaults, installed: 21)
        try box.create()
        try run(box, directory.appendingPathComponent("request.json"))
    }

    func testAStaleFutureOrWrongBuildRequestDoesNotShow() throws {
        try withMailbox { box, url in
            for (time, build) in [(879, 22), (1001, 22), (999, 21), (999, 20)] {
                let request = TVUpdateRequest(version: 1, id: UUID(), build: build, createdAt: time)
                try JSONEncoder().encode(request).write(to: url)
                XCTAssertNil(try box.next(at: 1000))
                XCTAssertNil(box.request())
            }
            try Data("{".utf8).write(to: url)
            XCTAssertNil(try box.next(at: 1000))
        }
    }

    func testCancelDefersEvenANewerBuildForAnHour() throws {
        try withMailbox { box, url in
            let first = TVUpdateRequest(version: 1, id: UUID(), build: 22, createdAt: 1000)
            try JSONEncoder().encode(first).write(to: url)
            XCTAssertEqual(try box.next(at: 1000), first)
            try box.answer(first, .cancelled, at: 1001)
            let newer = TVUpdateRequest(version: 1, id: UUID(), build: 23, createdAt: 4600)
            try JSONEncoder().encode(newer).write(to: url)
            XCTAssertNil(try box.next(at: 4600))
            let response = try JSONDecoder().decode(TVUpdateResponse.self, from: Data(contentsOf: box.responseFile))
            XCTAssertEqual(response.retryAt, 4601)
            XCTAssertEqual(response.id, newer.id)
            XCTAssertEqual(response.status, .cancelled)
            XCTAssertThrowsError(try box.answer(first, .go, at: 4600))
            let fresh = TVUpdateRequest(version: 1, id: UUID(), build: 23, createdAt: 4601)
            try JSONEncoder().encode(fresh).write(to: url)
            XCTAssertEqual(try box.next(at: 4601), fresh)
        }
    }

    func testOnlyThePlayingUpdateGetsAnArgumentAndThePlaceIsTakenOnce() throws {
        try withMailbox { box, url in
            for playing in [false, true] {
                let request = TVUpdateRequest(version: 1, id: UUID(), build: 22, createdAt: 1000)
                try JSONEncoder().encode(request).write(to: url)
                try box.answer(request, .go, at: 1015, playing: playing)
                let answer = try JSONDecoder().decode(TVUpdateResponse.self, from: Data(contentsOf: box.responseFile))
                XCTAssertEqual(answer.playOn, playing ? 1015 : nil)
                XCTAssertEqual(answer.readyUntil, 1045)
                XCTAssertNil(try box.next(at: 1016))
                let place = TVUpdatePlace(id: request.id, build: 22, at: 1015, account: "a", item: "e",
                                          revision: "f", position: 60)
                try box.save(place)
                XCTAssertEqual(box.take(), place)
                XCTAssertNil(box.take())
                XCTAssertTrue(place.matches(launch: request.id, installed: 22, account: "a"))
                XCTAssertFalse(place.matches(launch: UUID(), installed: 22, account: "a"))
                XCTAssertFalse(place.matches(launch: request.id, installed: 21, account: "a"))
                XCTAssertFalse(place.matches(launch: request.id, installed: 22, account: "b"))
            }
        }
    }
}
