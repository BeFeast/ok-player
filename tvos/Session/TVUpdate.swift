import Foundation

/// Only the installer can write into this app's container. An incoming URL is never an update.
struct TVUpdateRequest: Codable, Equatable {
    let version: Int
    let id: UUID
    let build: Int
    let createdAt: Int

    func valid(at now: Int, installed: Int) -> Bool {
        version == 1 && build > installed && createdAt <= now && createdAt >= now - 120
    }
}

struct TVUpdateResponse: Codable {
    enum Status: String, Codable { case shown, cancelled, go, expired, failed }
    let version: Int
    let id: UUID
    let build: Int
    let pid: Int32
    let at: Int
    let status: Status
    var retryAt: Int?
    var readyUntil: Int?
    var playOn: Int?
}

/// Keep the restoration point separate from the installer response. Never store a grant,
/// title, media URL, or permission to start playback.
struct TVUpdatePlace: Codable, Equatable {
    let id: UUID
    let build: Int
    let at: Int
    let account: String
    let item: String
    let revision: String
    let position: Double
    /// Whose film it was, when it was not that of the household.
    var user: String?
    /// Missing in a place that an older version has left.
    var tracks: TVKeptTracks?

    func matches(launch: UUID?, installed: Int, account: String) -> Bool {
        id == launch && installed == build && self.account == account &&
            position.isFinite && position >= 0 && !revision.isEmpty && !item.isEmpty
    }
}

struct TVUpdateMailbox {
    let directory: URL
    let defaults: UserDefaults
    let installed: Int
    private let placeKey = "Update.Place"
    private let retryKey = "Update.RetryAt"
    private let handledKey = "Update.Handled"

    private var requestFile: URL { directory.appendingPathComponent("request.json") }
    var responseFile: URL { directory.appendingPathComponent("response.json") }

    func create() throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    func request() -> TVUpdateRequest? {
        guard let data = try? Data(contentsOf: requestFile), data.count <= 2048 else { return nil }
        return try? JSONDecoder().decode(TVUpdateRequest.self, from: data)
    }

    func next(at now: Int) throws -> TVUpdateRequest? {
        guard let current = request() else { return nil }
        guard current.valid(at: now, installed: installed) else {
            if request() == current { try? FileManager.default.removeItem(at: requestFile) }
            return nil
        }
        guard defaults.dictionary(forKey: handledKey)?[current.id.uuidString] == nil else { return nil }
        let retry = defaults.integer(forKey: retryKey)
        if retry > now {
            try answer(current, .cancelled, at: now, retryAt: retry)
            return nil
        }
        return current
    }

    func answer(_ current: TVUpdateRequest, _ status: TVUpdateResponse.Status, at now: Int,
                retryAt: Int? = nil, playing: Bool = false) throws {
        guard request() == current else { throw TVFailure.storage }
        let until = status == .cancelled ? retryAt ?? now + 3600 : nil
        if let until { defaults.set(until, forKey: retryKey) }
        let response = TVUpdateResponse(version: 1, id: current.id, build: current.build,
                                        pid: ProcessInfo.processInfo.processIdentifier, at: now,
                                        status: status, retryAt: until,
                                        readyUntil: status == .go ? now + 30 : nil,
                                        playOn: status == .go && playing ? now : nil)
        var handled = (defaults.dictionary(forKey: handledKey) as? [String: Int] ?? [:])
            .filter { $0.value >= now - 120 }
        handled[current.id.uuidString] = now
        defaults.set(handled, forKey: handledKey)
        // A process may be stopped as soon as the installer reads the answer.
        guard defaults.synchronize() else { throw TVFailure.storage }
        try JSONEncoder().encode(response).write(to: responseFile, options: .atomic)
    }

    func save(_ place: TVUpdatePlace?) throws {
        guard let place else { defaults.removeObject(forKey: placeKey); return }
        defaults.set(try JSONEncoder().encode(place), forKey: placeKey)
        guard defaults.synchronize() else { throw TVFailure.storage }
    }

    /// Consume on every launch, including a normal one and a failed replacement.
    func take() -> TVUpdatePlace? {
        guard let data = defaults.data(forKey: placeKey) else { return nil }
        defaults.removeObject(forKey: placeKey)
        guard defaults.synchronize() else { return nil }
        return try? JSONDecoder().decode(TVUpdatePlace.self, from: data)
    }
}
