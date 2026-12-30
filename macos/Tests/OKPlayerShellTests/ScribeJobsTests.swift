import XCTest
@testable import OKPlayerShell

@MainActor
final class ScribeJobsTests: XCTestCase {
    private let video = "https://www.youtube.com/watch?v=fixture0001"
    private let other = "https://www.youtube.com/watch?v=fixture0002"

    /// The core as a script: how many jobs wait at each question, and which video has its text.
    private actor Core {
        var waiting: [Int]
        var texts: [String: String]
        private(set) var asked: [[String: String]] = []

        init(waiting: [Int], texts: [String: String] = [:]) { (self.waiting, self.texts) = (waiting, texts) }

        func finish(_ video: String, _ path: String) { texts[video] = path }

        func answer(_ bytes: Data) -> ScribeJobs.Reply? {
            let request = (try? JSONSerialization.jsonObject(with: bytes)) as? [String: Any] ?? [:]
            asked.append(request.compactMapValues { $0 as? String })
            if request["private"] as? Bool != false { return .init(error: "private") }
            if request["action"] as? String == "follow" {
                return .init(waiting: waiting.count > 1 ? waiting.removeFirst() : waiting[0])
            }
            return .init(path: texts[request["video"] as? String ?? ""])
        }
    }

    private func wait(_ what: String, _ done: () async -> Bool) async {
        for _ in 0..<400 {
            if await done() { return }
            try? await Task.sleep(for: .milliseconds(5))
        }
        XCTFail(what)
    }

    func testTheTextComesToItsVideoAndToNoOther() async {
        let core = Core(waiting: [1, 1, 0])
        let jobs = ScribeJobs(pause: .milliseconds(5)) { await core.answer($0) }
        var open: String? = other
        var attached: [String] = []
        jobs.privateSession = { false }
        jobs.video = { open }
        jobs.attach = { attached.append($0.path); return true }
        jobs.playbackChanged()
        await core.finish(video, "/texts/a.srt")
        jobs.follow()
        await wait("the core is asked until nothing waits") { await core.asked.filter { $0["action"] == "follow" }.count == 3 }
        XCTAssertEqual(attached, [], "another video is open")

        open = video
        jobs.playbackChanged()
        await wait("the video is opened again") { attached == ["/texts/a.srt"] }
        jobs.playbackChanged()
        await jobs.offer()
        XCTAssertEqual(attached.count, 1, "once for each time it is opened")
        // Forgotten and sent again in the same playback: another job, another text.
        await core.finish(video, "/texts/b.srt")
        await jobs.offer()
        XCTAssertEqual(attached.last, "/texts/b.srt")
        attached.removeLast()
        await core.finish(video, "/texts/a.srt")
        open = nil
        jobs.playbackChanged()
        open = video
        jobs.playbackChanged()
        await wait("and the next time") { attached.count == 2 }
    }

    func testAVideoThatIsLeftWhileTheCoreAnswersGetsNothing() async {
        var open: String? = video
        var attached = 0
        let jobs = ScribeJobs { _ in
            await MainActor.run { open = nil }
            return .init(path: "/texts/a.srt")
        }
        jobs.privateSession = { false }
        jobs.video = { open }
        jobs.attach = { _ in attached += 1; return true }
        await jobs.offer()
        XCTAssertEqual(attached, 0)
    }

    func testAPrivateSessionAsksNothingAndTheJobIsFollowedAfterIt() async throws {
        let core = Core(waiting: [0], texts: [video: "/texts/a.srt"])
        let jobs = ScribeJobs(pause: .milliseconds(5)) { await core.answer($0) }
        var isPrivate = true
        var attached = 0
        jobs.privateSession = { isPrivate }
        jobs.video = { self.video }
        jobs.attach = { _ in attached += 1; return true }
        jobs.playbackChanged()
        jobs.follow()
        try await Task.sleep(for: .milliseconds(60))
        let asked = await core.asked.count
        XCTAssertEqual([asked, attached], [0, 0])
        isPrivate = false
        await wait("after the private session") { attached == 1 }
        jobs.stop()
    }

    func testAJobWithoutATextIsToldAndAPrivateSessionStopsTheRunningQuestion() async {
        let stopped = expectation(description: "the running question is stopped")
        stopped.assertForOverFulfill = false
        var isPrivate = false
        let jobs = ScribeJobs(pause: .milliseconds(5), stopAsking: { stopped.fulfill() }) { request in
            let ask = (try? JSONSerialization.jsonObject(with: request)) as? [String: Any]
            guard ask?["action"] as? String == "follow" else { return .init() }
            await MainActor.run { isPrivate = true }
            try? await Task.sleep(for: .milliseconds(400))
            return .init(waiting: 0, ended: [.init(video: "a", message: "Scribe found no speech in this video.")])
        }
        var told: [String] = []
        jobs.privateSession = { isPrivate }
        jobs.tell = { told.append($0) }
        jobs.follow()
        await fulfillment(of: [stopped], timeout: 3)
        await wait("the reason reaches the viewer") { told == ["Scribe found no speech in this video."] }
        jobs.stop()
    }

    func testForgettingAndClearingGoToTheCore() async {
        let core = Core(waiting: [0])
        let jobs = ScribeJobs { await core.answer($0) }
        jobs.privateSession = { false }
        let done = [await jobs.forget(video), await jobs.clear()]
        XCTAssertEqual(done, [true, true])
        let asked = await core.asked
        XCTAssertEqual(asked, [["action": "forget", "video": video], ["action": "clear"]])
    }

    func testATokenEnteredWhileTheOldOneIsRefusedStays() async {
        let server = "https://scribe.example.test"
        var jobs: ScribeJobs!
        var asked: [String] = []
        jobs = ScribeJobs(pause: .milliseconds(5)) { request in
            let ask = (try? JSONSerialization.jsonObject(with: request)) as? [String: Any]
            guard ask?["action"] as? String == "follow" else { return .init() }
            let token = (ask?["tokens"] as? [String: String])?[server] ?? ""
            return await MainActor.run {
                asked.append(token)
                // The viewer enters it while the question with the old one is on its way.
                if token == "old" { jobs.tokens[server] = "new" }
                return token == "new" ? .init(waiting: 0)
                    : .init(waiting: 1, denied: [.init(server: server, message: "Scribe denied access.")])
            }
        }
        var told: [String] = []
        jobs.privateSession = { false }
        jobs.tell = { told.append($0) }
        jobs.tokens = [server: "old"]
        jobs.follow()
        await wait("another question goes out") { asked.count > 1 }
        XCTAssertEqual(asked, ["old", "new"])
        XCTAssertEqual(jobs.tokens, [server: "new"])
        XCTAssertEqual(told, [])
        jobs.stop()
    }

    func testARefusedTokenIsToldOnceAndNotShownAgain() async {
        let jobs = ScribeJobs(pause: .milliseconds(5)) { request in
            let ask = (try? JSONSerialization.jsonObject(with: request)) as? [String: Any]
            guard ask?["action"] as? String == "follow" else { return .init() }
            let tokens = ask?["tokens"] as? [String: String] ?? [:]
            return tokens.count == 2 ? .init(waiting: 1, denied: [.init(server: "https://scribe.example.test", message: "Scribe denied access. Check the token and transcript owner.")]) : .init(waiting: 0)
        }
        var told: [String] = []
        jobs.privateSession = { false }
        jobs.tell = { told.append($0) }
        jobs.tokens = ["https://Scribe.example.test/": "wrong", "https://other.example.test": "right"]
        jobs.follow()
        await wait("the token goes") { jobs.tokens.count == 1 && told.count == 1 }
        // The toast is one line and cuts what does not fit out of its middle.
        let view = ToastView(frame: NSRect(x: 0, y: 0, width: 900, height: 60))
        view.show(told.first)
        view.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(view.label.frame.width, 0)
        XCTAssertGreaterThanOrEqual(view.label.frame.width + 1, view.label.intrinsicContentSize.width, "the whole sentence can be read")
        XCTAssertEqual(jobs.tokens["https://other.example.test"], "right")
        jobs.stop()
    }
}
