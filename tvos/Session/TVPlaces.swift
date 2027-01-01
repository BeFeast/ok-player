import Foundation

/// A second copy of the documents with the places in films, by the names of their files.
protocol TVPlaceCopy: Sendable {
    /// Nil: they are to be forgotten, and the files with them.
    func load() -> [String: Data]?
    func save(_ documents: [String: Data]?)
}

/// The settings of the app. tvOS keeps up to 500 KB of them, and unlike the Keychain they go
/// with the app. The documents name neither a film nor a server.
struct TVDefaultsPlaceCopy: TVPlaceCopy, @unchecked Sendable {
    var defaults = UserDefaults.standard
    private static let key = "JellyfinPlaces"

    /// One value, so that the documents go and the mark comes in one step.
    func load() -> [String: Data]? {
        guard let value = defaults.object(forKey: Self.key) else { return [:] }
        return value as? [String: Data]
    }

    func save(_ documents: [String: Data]?) {
        defaults.set(documents ?? "forget", forKey: Self.key)
    }
}

/// The folder where the core keeps the places in films on an Apple TV. The caches are the only
/// place where tvOS lets an app write files, and it may empty them while the app is closed. So
/// what the core has written is kept a second time, and put back before the core reads it.
final class TVPlaces: @unchecked Sendable {
    /// Below what the settings can hold. The document of an account is far smaller.
    static let limit = 300_000
    let directory: URL
    private let copy: TVPlaceCopy
    /// Files are read and written here only, never on the main thread.
    private let worker = DispatchQueue(label: "OKPlayer.PlaceCopy", qos: .userInitiated)

    init(directory: URL, copy: TVPlaceCopy) {
        self.directory = directory
        self.copy = copy
    }

    /// Puts back documents that are gone. One that is there is the core's affair, whatever is in it.
    func restore() async {
        await work { [self] in
            let files = FileManager.default
            guard let documents = copy.load() else { return clear() }
            try? files.createDirectory(at: directory, withIntermediateDirectories: true)
            for (name, data) in documents where Self.isDocument(name) {
                let file = directory.appendingPathComponent(name)
                guard !files.fileExists(atPath: file.path) else { continue }
                try? data.write(to: file, options: .atomic)
            }
        }
    }

    /// Called after the core has written. An emptied folder says nothing: see `forget`.
    func keep() async {
        await work { [self] in
            // Nil: the account is being signed out.
            guard let before = copy.load() else { return }
            var room = Self.limit
            var now: [String: Data] = [:]
            var hasRead = false
            // The account used last comes first, if there is ever more than one.
            for file in documents() {
                let name = file.lastPathComponent
                let read = (try? Data(contentsOf: file)).flatMap { Self.isWhole($0) ? $0 : nil }
                hasRead = hasRead || read != nil
                // One that is there and cannot be read keeps the copy it has.
                guard let data = read ?? before[name], data.count <= room else { continue }
                room -= data.count
                now[name] = data
            }
            guard hasRead, before != now else { return }
            copy.save(now)
        }
    }

    /// The copy goes first. If the app ends in between, the next `restore` does the rest and
    /// nothing brings back what was to go.
    func forget() async {
        await work { [self] in
            copy.save(nil)
            clear()
        }
    }

    /// One account of several has left. `name` is its document. Without one, as after an update, it is every
    /// document that belongs to none of the others, if all of theirs are known.
    func forget(_ name: String?, keeping others: [String?]) async {
        await work { [self] in
            let kept = Set(others.compactMap { $0 })
            guard name != nil || kept.count == others.count else { return }
            let goes = { (document: String) in name.map { $0 == document } ?? !kept.contains(document) }
            // The copy goes first, or the next `restore` would bring the file back.
            if let before = copy.load() {
                let after = before.filter { !goes($0.key) }
                if after != before { copy.save(after) }
            }
            for file in documents() where goes(file.lastPathComponent) { try? FileManager.default.removeItem(at: file) }
        }
    }

    private func clear() {
        for file in documents() {
            // It stays marked until all of them are gone.
            do { try FileManager.default.removeItem(at: file) } catch { return }
        }
        copy.save([:])
    }

    private func documents() -> [URL] {
        let found = try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: [.contentModificationDateKey])
        let changed = { (file: URL) in
            (try? file.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
        }
        return (found ?? []).filter { Self.isDocument($0.lastPathComponent) }.sorted { changed($0) > changed($1) }
    }

    /// As the core names them.
    private static func isDocument(_ name: String) -> Bool {
        name.hasPrefix("jellyfin-viewing-v1-") && name.hasSuffix(".json") && !name.contains("/")
    }

    private static func isWhole(_ data: Data) -> Bool {
        (try? JSONSerialization.jsonObject(with: data)) is [String: Any]
    }

    private func work(_ body: @escaping @Sendable () -> Void) async {
        await withCheckedContinuation { done in
            worker.async {
                body()
                done.resume()
            }
        }
    }
}
