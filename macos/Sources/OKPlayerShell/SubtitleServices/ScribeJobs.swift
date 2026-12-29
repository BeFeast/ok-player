import COKPCore
import Foundation

/// Follows what was sent to Scribe for YouTube videos until the text is here, also after the
/// window, the video or the player was closed. The core keeps the list and the texts.
@MainActor
final class ScribeJobs {
    struct Reply: Decodable, Equatable, Sendable {
        var error, state, path: String?
        var job: UInt64?
        var waiting: Int?
    }
    typealias Ask = @Sendable (Data) async -> Reply?

    /// Tokens that the viewer entered in this run. They are never written anywhere.
    var tokens: [String: String] = [:]
    /// The page of the YouTube video that is open, or nil.
    var video: () -> String? = { nil }
    var privateSession: () -> Bool = { true }
    var route: () -> ScribeRoute? = { nil }
    /// Adds a subtitle file to the open video.
    var attach: (URL) -> Bool = { _ in false }

    private let ask: Ask
    private let pause: Duration
    private var following: Task<Void, Never>?
    /// The video that has its text already in this playback.
    private var served: String?
    private var opened: String?

    init(pause: Duration = .seconds(10), ask: @escaping Ask) {
        self.pause = pause
        self.ask = ask
    }

    convenience init(directory: String) {
        self.init { request in
            await Task.detached(priority: .utility) {
                let raw = directory.withCString { directory in
                    String(decoding: request, as: UTF8.self).withCString { okp_scribe_jobs_request(directory, $0) }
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
                    var request: [String: Any] = ["action": "follow", "tokens": self.tokens]
                    if let route = self.route() {
                        request["trusted_server"] = route.server
                        request["trusted_ip"] = route.ip
                    }
                    let waiting = await self.send(request)?.waiting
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
        guard !privateSession(), let video = video(), served != video,
              let path = await send(["action": "of", "video": video])?.path,
              // The core took a moment. Meanwhile the viewer may have gone on.
              !privateSession(), self.video() == video, served != video else { return }
        if attach(URL(fileURLWithPath: path)) { served = video }
    }

    private func send(_ request: [String: Any]) async -> Reply? {
        var request = request
        request["private"] = privateSession()
        guard let bytes = try? JSONSerialization.data(withJSONObject: request) else { return nil }
        return await ask(bytes)
    }
}
