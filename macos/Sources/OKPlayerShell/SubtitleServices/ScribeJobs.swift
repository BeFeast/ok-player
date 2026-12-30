import COKPCore
import Foundation

/// Follows what was sent to Scribe for YouTube videos until the text is here, also after the
/// window, the video or the player was closed. The core keeps the list and the texts.
@MainActor
final class ScribeJobs {
    struct Reply: Decodable, Equatable, Sendable {
        struct Ended: Decodable, Equatable, Sendable {
            let video, message: String
        }
        struct Denied: Decodable, Equatable, Sendable {
            let server, message: String
        }
        var error, state, path, message: String?
        var job: UInt64?
        var waiting: Int?
        /// Jobs that ended without a text at this question.
        var ended: [Ended]?
        /// Servers that do not let the player in, and what they said.
        var denied: [Denied]?
    }
    /// Short enough for the one line of a toast. The window says what the server answered.
    static let refusedNotice = "Scribe denied access. Enter a token in Transcribe with Scribe."
    typealias Ask = @Sendable (Data) async -> Reply?

    /// Tokens that the viewer entered in this run. They are never written anywhere.
    var tokens: [String: String] = [:]
    /// The page of the YouTube video that is open, or nil.
    var video: () -> String? = { nil }
    var privateSession: () -> Bool = { true }
    var route: () -> ScribeRoute? = { nil }
    /// Adds a subtitle file to the open video.
    var attach: (URL) -> Bool = { _ in false }

    /// Tells the viewer that no text will come.
    var tell: (String) -> Void = { _ in }

    private let ask: Ask
    /// Stops the question that is being asked.
    private let stopAsking: @Sendable () -> Void
    private let pause: Duration
    private var following: Task<Void, Never>?
    /// The text that the open video has already in this playback. A new job has another one.
    private var served: String?
    /// What was told about a server, so that it is told once.
    private var told: [String: String] = [:]
    private var opened: String?

    init(pause: Duration = .seconds(10), stopAsking: @escaping @Sendable () -> Void = {}, ask: @escaping Ask) {
        self.pause = pause
        self.stopAsking = stopAsking
        self.ask = ask
    }

    convenience init(directory: String) {
        let running = Running()
        self.init(stopAsking: { running.stop() }) { request in
            await Task.detached(priority: .utility) {
                let token = running.begin()
                let raw = directory.withCString { directory in
                    String(decoding: request, as: UTF8.self).withCString { request in
                        token?.use { okp_scribe_jobs_request(directory, request, $0) }
                            ?? okp_scribe_jobs_request(directory, request, nil)
                    }
                }
                guard let raw else { return nil }
                defer { okp_string_free(raw) }
                return try? JSONDecoder().decode(Reply.self, from: Data(String(cString: raw).utf8))
            }.value
        }
    }

    /// After a start, after something was sent, and when a private session has ended. Ends by
    /// itself when no job waits for its text.
    func follow() {
        guard following == nil else { return }
        following = Task { [weak self] in
            while let self, !Task.isCancelled {
                if !self.privateSession() {
                    let asked = self.tokens
                    var request: [String: Any] = ["action": "follow", "tokens": asked]
                    if let route = self.route() {
                        request["trusted_server"] = route.server
                        request["trusted_ip"] = route.ip
                    }
                    // What is on this computer already does not wait for a server.
                    await self.offer()
                    let reply = await self.send(request)
                    let waiting = reply?.waiting
                    for ended in reply?.ended ?? [] { self.tell(ended.message) }
                    self.refused(reply?.denied ?? [], asked: asked)
                    await self.offer()
                    if waiting == 0 { break }
                }
                do { try await Task.sleep(for: self.pause) } catch { break }
            }
            self?.following = nil
        }
    }

    func stop() {
        following?.cancel()
        following = nil
    }

    /// The player has another state. A video that is opened gets the text it was sent for.
    func playbackChanged() {
        let video = video()
        guard video != opened else { return }
        opened = video
        served = nil
        if video != nil { Task { await offer() } }
    }

    /// The text goes only to its own video, once for each time it is opened.
    func offer() async {
        guard !privateSession(), let video = video(),
              let path = await send(["action": "of", "video": video])?.path, served != path,
              // The core took a moment. Meanwhile the viewer may have gone on.
              !privateSession(), self.video() == video else { return }
        if attach(URL(fileURLWithPath: path)) { served = path }
    }

    /// A token that was refused is not shown to the server again. What the server said is told once,
    /// until another token is entered. One that was entered after the question with `asked` went out
    /// was not refused: it stays, and the next question tells.
    private func refused(_ denied: [Reply.Denied], asked: [String: String]) {
        let slash = CharacterSet(charactersIn: "/").union(.whitespaces)
        for one in denied {
            let its = tokens.filter { $0.key.trimmingCharacters(in: slash).lowercased() == one.server }
            guard its.allSatisfy({ asked[$0.key] == $0.value }) else { continue }
            let before = tokens.count
            its.keys.forEach { tokens[$0] = nil }
            guard tokens.count < before || told[one.server] != one.message else { continue }
            told[one.server] = one.message
            tell(Self.refusedNotice)
        }
    }

    /// Remove what is known of one video, and its text. Scribe keeps its own.
    func forget(_ video: String) async -> Bool {
        let reply = await send(["action": "forget", "video": video])
        return reply != nil && reply?.error == nil
    }

    /// The history is cleared: the list of sent videos and their texts go too.
    func clear() async -> Bool {
        let reply = await send(["action": "clear"])
        return reply != nil && reply?.error == nil
    }

    private func send(_ request: [String: Any]) async -> Reply? {
        var request = request
        request["private"] = privateSession()
        guard let bytes = try? JSONSerialization.data(withJSONObject: request) else { return nil }
        // A private session that begins while the core asks stops the rest of it.
        let removes = request["action"] as? String == "forget" || request["action"] as? String == "clear"
        let watch = Task { [weak self] in
            while !removes, !Task.isCancelled, let self {
                if self.privateSession() {
                    self.stopAsking()
                    return
                }
                try? await Task.sleep(for: .milliseconds(100))
            }
        }
        defer { watch.cancel() }
        return await ask(bytes)
    }
}

/// The tokens of the questions that run now.
private final class Running: @unchecked Sendable {
    private struct Weak { weak var token: TranscriptionCancel? }
    private let lock = NSLock()
    private var tokens: [Weak] = []

    func begin() -> TranscriptionCancel? {
        let token = TranscriptionCancel()
        lock.withLock {
            tokens.removeAll { $0.token == nil }
            tokens.append(Weak(token: token))
        }
        return token
    }

    func stop() { lock.withLock { tokens.compactMap(\.token) }.forEach { $0.fire() } }
}
