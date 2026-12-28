import AppKit
import COKPCore
import Darwin
import Dispatch
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// Whatever reads the videos themselves. Each volume has threads of its own, so one that does
/// not answer keeps no picture of the others back. Bound libmpv instances per profile. Serialize
/// only matching revisions so the second request can reuse the first one's PNG on either surface.
final class PosterDecodes: @unchecked Sendable {
    private struct Lane {
        let files: DispatchQueue
        let workers: OperationQueue
    }
    private let queue: DispatchQueue?
    /// Tells the volumes of any number of paths, from what is mounted when it is asked for.
    private let volumes: @Sendable () -> (String) -> String
    private var lanes: [String: Lane] = [:]
    private let lock = NSLock()
    private var latest: [String: BlockOperation] = [:]
    /// When each decoder at work has begun, for all volumes together.
    private var busy: [UUID: Date] = [:]
    private let ended = NSCondition()
    private let patience: TimeInterval
    /// The number the system gave a network volume as it was mounted, and none for a local one.
    let network: @Sendable (String) -> Int64?
    private let isMounted: @Sendable (String) -> Bool
    /// Whether a film from a network volume opens or plays. Only under `ended`.
    private var filmComesFirst = false

    init(queue: DispatchQueue?, patience: TimeInterval, volumes: @escaping @Sendable () -> (String) -> String,
         network: @escaping @Sendable (String) -> Int64?, isMounted: @escaping @Sendable (String) -> Bool) {
        self.queue = queue
        self.isMounted = isMounted
        self.patience = patience
        self.volumes = volumes
        self.network = network
    }

    /// The film that opens or plays. The volumes of one server can look like different ones,
    /// so from any network volume it comes before the pictures of them all.
    func setFilm(_ path: String?) -> Bool {
        let first = path.map { network(volumes()($0)) != nil } ?? false
        ended.withLock {
            filmComesFirst = first
            ended.broadcast()
        }
        return first
    }

    func isOnNetwork(_ path: String) -> Bool { networkNumber(of: path) != nil }

    func networkNumber(of path: String) -> Int64? { network(volumes()(path)) }

    /// Like that, and 0, which no mount has, for a volume that is not there now.
    func mountNumber(of path: String) -> Int64? {
        let volume = volumes()(path)
        return network(volume) ?? (isMounted(volume) ? nil : 0)
    }

    @Sendable static func isMounted(_ volume: String) -> Bool {
        volume == "/" || !Set(mounts()).isDisjoint(with: [volume, "/System/Volumes/Data" + volume])
    }

    private func lane(_ volume: String) -> Lane {
        lock.withLock {
            if let lane = lanes[volume] { return lane }
            let workers = OperationQueue()
            workers.name = "uk.oklabs.ok-player.poster-decodes"
            workers.maxConcurrentOperationCount = 2
            workers.qualityOfService = .userInitiated
            if let queue { workers.underlyingQueue = queue }
            let lane = Lane(files: DispatchQueue(label: "uk.oklabs.ok-player.poster-files", qos: .userInitiated),
                            workers: workers)
            lanes[volume] = lane
            return lane
        }
    }

    /// Look at the file `path` in turn with the others of its volume. A link is not followed:
    /// the core makes no picture through one.
    func look(at path: String, work: @escaping @Sendable (String) -> Void) {
        look(at: [path]) { _, place in work(place) }
    }

    /// The same for many files, with one look at what is mounted. `work` gets each path and its volume.
    func look(at paths: [String], work: @escaping @Sendable (String, String) -> Void) {
        let volume = volumes()
        for path in paths {
            let place = volume(path)
            lane(place).files.async { work(path, place) }
        }
    }

    @Sendable static func mountedVolumes() -> (String) -> String {
        let mounts = mounts()
        return { volume(of: $0, mounts: mounts) }
    }

    /// The volume of `path`, wherever it is mounted. The session tells them apart in the same way.
    @Sendable static func volume(of path: String) -> String { volume(of: path, mounts: mounts()) }

    /// By names alone, which asks no disk: one of `mounts`, one below `/Volumes`, or the one the system is on.
    static func volume(of path: String, mounts: [String]) -> String {
        // The volume with the viewer's files is shown as a part of the system's.
        let files = "/System/Volumes/Data"
        // What is mounted on it can be reached by both paths.
        let places = mounts.flatMap { $0.hasPrefix(files + "/") ? [$0, String($0.dropFirst(files.count))] : [$0] }
        let mounted = places.filter { $0 != "/" && $0 != files && (path == $0 || path.hasPrefix($0 + "/")) }
        if let place = mounted.max(by: { $0.utf8.count < $1.utf8.count }) { return place }
        let names = path.split(separator: "/")
        return names.first == "Volumes" ? "/" + names.prefix(2).joined(separator: "/") : "/"
    }

    @Sendable static func isOnNetwork(_ path: String) -> Bool { networkNumber(volume(of: path)) != nil }

    @Sendable static func networkNumber(_ volume: String) -> Int64? { networkNumber(volume, mounts: mountTable()) }

    static func networkNumber(_ volume: String, mounts: [statfs]) -> Int64? {
        let mount = mounts.last { [volume, "/System/Volumes/Data" + volume].contains(name(of: $0)) }
        guard let mount, mount.f_flags & UInt32(MNT_LOCAL) == 0 else { return nil }
        return Int64(mount.f_fsid.val.0) << 32 | Int64(UInt32(bitPattern: mount.f_fsid.val.1))
    }

    static func mounts() -> [String] { mountTable().map(name) }

    private static func name(of mount: statfs) -> String {
        withUnsafeBytes(of: mount.f_mntonname) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
    }

    /// What the kernel remembers of its mounts: with `MNT_NOWAIT` no disk is asked.
    static func mountTable() -> [statfs] {
        let room = Int(max(0, getfsstat(nil, 0, MNT_NOWAIT))) + 8 // another one may be mounted in between
        return Array(unsafeUninitializedCapacity: room) { mounts, count in
            count = Int(max(0, getfsstat(mounts.baseAddress, Int32(room * MemoryLayout<statfs>.stride), MNT_NOWAIT)))
        }
    }

    /// Read a video. Two at a time do, whatever the volumes, but one that has not come back for
    /// a while waits for its disk and gives its place to the others. On a network volume it
    /// waits for the film that opens or plays from one.
    func heavy<T>(on volume: String, _ work: () -> T) -> T {
        let id = UUID(), far = network(volume) != nil
        ended.withLock {
            while true {
                if far, filmComesFirst {
                    ended.wait()
                    continue
                }
                let expired = Date().addingTimeInterval(-patience)
                let begun = busy.values.filter { $0 > expired }
                if begun.count < 2 { break }
                _ = ended.wait(until: begun.min()!.addingTimeInterval(patience))
            }
            busy[id] = Date()
        }
        defer {
            ended.withLock {
                busy[id] = nil
                ended.broadcast()
            }
        }
        return work()
    }

    func submit(key: String, on place: String, work: @escaping @Sendable () -> Void) {
        let workers = lane(place).workers
        workers.maxConcurrentOperationCount = network(place) == nil ? 2 : 1
        let operation = BlockOperation(block: work)
        operation.completionBlock = { [weak self, weak operation] in
            guard let self, let operation else { return }
            self.lock.withLock {
                if self.latest[key] === operation { self.latest[key] = nil }
            }
        }
        lock.withLock {
            if let previous = latest[key] { operation.addDependency(previous) }
            latest[key] = operation
        }
        workers.addOperation(operation)
    }
}

/// What came of an attempt to make a picture of a video.
enum PosterSample {
    case picture(CGImage)
    /// The video was read and has no usable frame.
    case nothing
    /// It could not be read now.
    case unanswered
}

/// History (including Now Playing) and Library share work within a profile.
/// Each owns its references, so clearing one leaves the other intact.
final class HistoryPosters: @unchecked Sendable {
    weak var library: JellyfinLibrary?
    private let queue: DispatchQueue
    private let decodes: PosterDecodes
    private let sample: @Sendable (String, Double) -> PosterSample
    private let isTurned: @Sendable (String) -> Bool?
    private let fingerprint: @Sendable (String) -> String?
    /// Saved pictures only. Nothing here may touch a video, whose volume can be silent.
    private let lookupQueue: DispatchQueue
    private weak var peer: HistoryPosters?
    private let images = NSCache<NSString, CGImage>()
    private let retryAfter = NSCache<NSString, NSDate>()
    /// A video on a network volume that gave no picture, and until when it is left alone.
    private struct Miss {
        let key: String
        /// The number of its volume: another one means that it was mounted again.
        let mount: Int64
        let tries: Int
        let until: Date
    }
    private var misses: [String: Miss] = [:] // Only under `lock`.
    private let pauses: (first: TimeInterval, later: TimeInterval)
    /// Cards that wait to ask a volume again. Only under `lock`.
    private var sleepers: [UUID: AsyncStream<Void>.Continuation] = [:]
    private let mounts: NotificationCenter
    private var mountObserver: NSObjectProtocol?
    private let lock = NSLock()
    private var isPrivate = false
    private var generation: UInt64 = 0
    /// How often each picture was thrown away. That ends the work on it and on no other.
    private var evictions: [String: UInt64] = [:]
    /// What a piece of work began under. It counts for nothing once that has changed.
    private struct Revision: Sendable {
        let generation: UInt64
        var path: String?
        var evictions: UInt64 = 0
    }
    private let directory: URL?
    private let peerDirectory: URL?
    /// The session's cache directory, under which the URL posters live.
    private let urlPosterRoot: URL?
    private let canDecode: Bool
    /// How many bytes of pictures are kept, those that were shown last. A picture goes with its
    /// entry of History, and the limit is for what that leaves behind.
    private let diskLimit: Int?
    private var writesUntilTrim = 0 // Lookup queue only.
    private var lookedInto: Set<String> = [] // Lookup queue only.
    // lookupQueue only. Visible URL cards share one descriptor per profile.
    private var urlChanges: DispatchSourceFileSystemObject?
    private var waiting: [UUID: AsyncStream<Void>.Continuation] = [:]

    init(directory: URL? = nil, urlPosterRoot: URL? = nil, canDecode: Bool = true,
         diskLimit: Int? = nil, queue: DispatchQueue? = nil,
         decoder: (@Sendable (String, Double) -> CGImage?)? = nil,
         sampler: @escaping @Sendable (String, Double) -> PosterSample = HistoryPosters.sampleFrame,
         sharing history: HistoryPosters? = nil,
         isTurned: @escaping @Sendable (String) -> Bool? = UprightPicture.isTurned,
         fingerprint: @escaping @Sendable (String) -> String? = HistoryPosters.fingerprint,
         volumes: @escaping @Sendable () -> (String) -> String = PosterDecodes.mountedVolumes,
         network: @escaping @Sendable (String) -> Int64? = PosterDecodes.networkNumber,
         isMounted: @escaping @Sendable (String) -> Bool = PosterDecodes.isMounted, patience: TimeInterval = 5,
         pauses: (first: TimeInterval, later: TimeInterval) = (60, 600),
         mounts: NotificationCenter = NSWorkspace.shared.notificationCenter) {
        let sibling: URL? = directory.flatMap { folder in
            let other: String
            switch folder.lastPathComponent {
            case "local-posters-v1": other = "history-posters-v1"
            case "history-posters-v1": other = "local-posters-v1"
            default: return nil
            }
            return folder.deletingLastPathComponent().appendingPathComponent(other, isDirectory: true)
        }
        let shared = sibling != nil && history?.directory?.path == sibling?.path ? history : nil
        self.queue = shared?.queue ?? queue ?? DispatchQueue(label: "uk.oklabs.ok-player.history-posters", qos: .utility)
        self.decodes = shared?.decodes ?? PosterDecodes(queue: queue, patience: patience, volumes: volumes, network: network,
                                                        isMounted: isMounted)
        self.isTurned = isTurned
        self.fingerprint = fingerprint
        self.pauses = pauses
        self.mounts = mounts
        if let decoder {
            self.sample = { path, duration in
                guard let image = decoder(path, duration) else { return .nothing }
                return .picture(image)
            }
        } else {
            self.sample = sampler
        }
        self.lookupQueue = shared?.lookupQueue ?? DispatchQueue(label: "uk.oklabs.ok-player.poster-lookup", qos: .userInitiated)
        self.directory = directory
        self.peerDirectory = sibling
        self.urlPosterRoot = urlPosterRoot
        self.canDecode = canDecode
        self.diskLimit = diskLimit ?? directory.flatMap { Self.limits[$0.lastPathComponent] }
        images.totalCostLimit = 24 * 1024 * 1024
        retryAfter.countLimit = 128
        self.peer = shared
        shared?.peer = self
        mountObserver = mounts.addObserver(forName: NSWorkspace.didMountNotification, object: nil, queue: nil) { [weak self] _ in
            self?.wake()
        }
    }

    deinit { if let mountObserver { mounts.removeObserver(mountObserver) } }

    static let limits = ["history-posters-v1": 1_000_000_000, "local-posters-v1": 500_000_000]

    func setPrivate(_ value: Bool) {
        let changed = lock.withLock {
            guard value != isPrivate else { return false }
            isPrivate = value
            generation &+= 1
            images.removeAllObjects()
            retryAfter.removeAllObjects()
            misses = [:]
            return true
        }
        if changed && value {
            lookupQueue.async { [self] in
                for id in Array(waiting.keys) { stopWaiting(id) }
            }
        }
    }

    /// The state to begin work under, on the picture of the local file `path` or an online one.
    private func revision(of path: String? = nil) -> Revision? {
        lock.withLock {
            isPrivate ? nil : Revision(generation: generation, path: path, evictions: path.flatMap { evictions[$0] } ?? 0)
        }
    }

    private func current(_ revision: Revision) -> Bool { lock.withLock { holds(revision) } }

    /// Only under `lock`.
    private func holds(_ revision: Revision) -> Bool {
        !isPrivate && revision.generation == generation
            && (revision.path.flatMap { evictions[$0] } ?? 0) == revision.evictions
    }

    func evict(path: String) {
        evict(paths: [path])
    }

    func evict(paths: [String]) {
        lock.withLock {
            for path in paths {
                evictions[path, default: 0] &+= 1
                misses[path] = nil
            }
        }
        // The video can be gone, or its volume away: then only the files can tell.
        lookupQueue.async { [self] in
            guard let directory, Self.fileType(directory) == .typeDirectory,
                  let files = try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
            else { return }
            let gone = Set(paths.map(PosterFile.name))
            for file in files where Self.isPoster(file) && PosterFile.video(of: file).map(gone.contains) == true {
                let key = file.deletingPathExtension().lastPathComponent as NSString
                images.removeObject(forKey: key)
                retryAfter.removeObject(forKey: key)
                unlink(file.path)
            }
        }
        // A picture of an older release that was not shown since does not know its video.
        decodes.look(at: paths) { [self] path, _ in
            guard let key = fingerprint(path) else { return }
            lookupQueue.sync {
                images.removeObject(forKey: key as NSString)
                retryAfter.removeObject(forKey: key as NSString)
                guard let directory, Self.fileType(directory) == .typeDirectory else { return }
                unlink(directory.appendingPathComponent(key + ".png").path)
            }
        }
    }

    func clear(removeFiles: Bool = true) {
        lock.withLock {
            generation &+= 1
            images.removeAllObjects()
            retryAfter.removeAllObjects()
            misses = [:]
        }
        guard removeFiles else { return }
        lookupQueue.async { [directory] in
            guard let directory, Self.fileType(directory) == .typeDirectory,
                  let items = try? FileManager.default.contentsOfDirectory(at: directory,
                                                                           includingPropertiesForKeys: nil) else {
                return
            }
            for item in items where Self.isPoster(item) {
                unlink(item.path)
            }
        }
    }

    private static func fileType(_ url: URL) -> FileAttributeType? {
        let attributes = try? FileManager.default.attributesOfItem(atPath: url.path)
        return attributes?[.type] as? FileAttributeType
    }

    private static func isPoster(_ url: URL) -> Bool {
        let key = url.deletingPathExtension().lastPathComponent
        return ["png", "none"].contains(url.pathExtension) && key.count == 16 && key.allSatisfy(\.isHexDigit)
    }

    @Sendable static func fingerprint(_ path: String) -> String? {
        var key = [CChar](repeating: 0, count: 17)
        let length = UInt(key.count)
        guard path.withCString({ okp_history_poster_key($0, &key, length) }) else { return nil }
        return String(cString: key)
    }

    /// The mounted grid and detail card share a still. Revalidate it off the
    /// main thread, without waiting for unrelated video decodes to finish.
    func cachedPreview(path: String, mounted: (key: String, image: CGImage)?)
        async -> (key: String, image: CGImage?)? {
        await preview(path: path, mounted: mounted).map { ($0.key, $0.image) }
    }

    private func preview(path: String, mounted: (key: String, image: CGImage)?)
        async -> (key: String, image: CGImage?, volume: String)? {
        guard !Task.isCancelled, canDecode, let revision = revision(of: path) else { return nil }
        return await withCheckedContinuation { reply in
            decodes.look(at: path) { [self] volume in
                guard current(revision), let key = fingerprint(path) else {
                    reply.resume(returning: nil)
                    return
                }
                // A tile can outlive both the memory and disk cache entries.
                // Trust its copy only while the file revision still matches.
                let image = mounted?.key == key ? mounted?.image :
                    lookupQueue.sync { cachedImage(path: path, key: key, volume: volume, revision: revision) }
                let same = image == nil || mounted?.key == key || fingerprint(path) == key
                reply.resume(returning: current(revision) ? (key, same ? image : nil, volume) : nil)
            }
        }
    }

    private static func readPoster(_ file: URL, maxDimension: Int = 384) -> CGImage? {
        guard fileType(file.deletingLastPathComponent()) == .typeDirectory,
              fileType(file) == .typeRegular else { return nil }
        let fd = open(file.path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)
        guard fd != -1 else { return nil }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        let maximum = 2 * 1024 * 1024
        guard let data = try? handle.read(upToCount: maximum), data.count < maximum,
              let source = CGImageSourceCreateWithData(data as CFData, nil),
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int,
              let height = properties[kCGImagePropertyPixelHeight] as? Int,
              (1...maxDimension).contains(width), (1...maxDimension).contains(height),
              CGImageSourceGetStatusAtIndex(source, 0) == .statusComplete else { return nil }
        return CGImageSourceCreateImageAtIndex(source, 0, nil)
    }

    /// Called on lookupQueue, including the last cache check before a slow
    /// decode. A second surface that arrived mid-decode gets the first result.
    /// The caller looks whether the video is still the one of `key`.
    private func cachedImage(path: String, key: String, volume: String, revision: Revision) -> CGImage? {
        guard current(revision) else { return nil }
        let identity = key as NSString
        if let cached = images.object(forKey: identity) { return cached }
        guard let directory else { return nil }
        let file = directory.appendingPathComponent(key + ".png")
        let other = peerDirectory?.appendingPathComponent(key + ".png")
        let warm = peer?.images.object(forKey: identity)
        let own = warm == nil ? Self.readPoster(file) : nil
        guard let cached = warm ?? own ?? other.flatMap({ Self.readPoster($0) }) else { return nil }
        var linked = false
        let result: CGImage? = lock.withLock {
            guard holds(revision) else { return nil }
            // Keep one immutable PNG with independent owners. A clear or an
            // eviction unlinks only the name belonging to that surface.
            if own == nil, let other, let peerDirectory, Self.fileType(peerDirectory) == .typeDirectory,
               Self.fileType(other) == .typeRegular {
                try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                linked = Self.fileType(directory) == .typeDirectory && link(other.path, file.path) == 0
            }
            images.setObject(cached, forKey: identity, cost: cached.bytesPerRow * cached.height)
            if own != nil || linked {
                PosterFile.setVideo(path, of: file)
                PosterFile.touch(file)
            }
            return cached
        }
        if linked, let diskLimit { trimPosters(in: directory, limit: diskLimit) }
        if result != nil, warm == nil, let shown = own == nil ? other : file,
           UprightPicture.isUnchecked(shown, of: path), lookedInto.insert(key).inserted {
            decodes.submit(key: key, on: volume) { [weak self] in self?.renewTurned(path: path, key: key, volume: volume, revision: revision) }
        }
        return result
    }

    /// Make the saved picture of a turned video again, for both surfaces: either would link
    /// the old one back. It goes on showing until then, and stays if the new one fails.
    private func renewTurned(path: String, key: String, volume: String, revision: Revision) {
        let saved = [directory, peerDirectory].compactMap { $0?.appendingPathComponent(key + ".png") }
        // Making the picture again takes no more from a network volume than asking for the turn.
        let far = decodes.network(volume) != nil
        guard current(revision), saved.contains(where: { UprightPicture.isUnchecked($0, of: path) }),
              let turned = far ? true : decodes.heavy(on: volume, { current(revision) ? isTurned(path) : nil }),
              current(revision) else { return }
        var image: CGImage?
        if turned, case .picture(let made)? = decodes.heavy(on: volume, { current(revision) ? sample(path, 0) : nil }) {
            image = made
        }
        let png = image.flatMap(pngData)
        guard !turned || png != nil, fingerprint(path) == key else { return }
        lookupQueue.sync {
            lock.withLock {
                guard holds(revision) else { return }
                for file in saved where Self.fileType(file.deletingLastPathComponent()) == .typeDirectory
                    && Self.fileType(file) == .typeRegular {
                    if let png, (try? png.write(to: file, options: .atomic)) == nil { continue }
                    UprightPicture.markChecked(file)
                    PosterFile.setVideo(path, of: file)
                }
                guard let image else { return }
                images.setObject(image, forKey: key as NSString, cost: image.bytesPerRow * image.height)
                peer?.images.removeObject(forKey: key as NSString)
            }
        }
    }

    func image(for entry: HistoryEntry, privateSession: Bool) async -> CGImage? {
        guard entry.isAvailable, !privateSession, entry.remoteId == nil, !lock.withLock({ isPrivate }) else { return nil }
        switch entry.source.kind {
        case .local:
            return await image(path: entry.source.location, duration: entry.duration, privateSession: privateSession)
        case .url:
            return await urlImage(entry.source.location)
        }
    }

    /// The poster the session cached for an online source (the page thumbnail, or a frame
    /// captured while it played). Lookup only: the shell never fetches it.
    func urlImage(_ url: String) async -> CGImage? {
        guard !Task.isCancelled, let root = urlPosterRoot, root.isFileURL,
              let revision = revision(),
              let relative = urlPosterPath(url) else { return nil }
        // A profile can have a long queue of local decodes. Reading an
        // existing remote thumbnail must not wait behind those requests.
        let reader = directory == nil ? queue : lookupQueue
        return await withCheckedContinuation { reply in
            reader.async {
                guard self.current(revision) else {
                    reply.resume(returning: nil)
                    return
                }
                // The session replaces a dim frame by a better one and deletes the poster
                // with its History entry, so a cached image belongs to one written file.
                let file = root.appendingPathComponent(relative)
                let written = try? FileManager.default.attributesOfItem(atPath: file.path)[.modificationDate] as? Date
                let identity = "\(relative)#\(written?.timeIntervalSince1970 ?? 0)" as NSString
                if let cached = self.images.object(forKey: identity) {
                    reply.resume(returning: cached)
                    return
                }
                // Older releases keyed the JPEG by the exact URL. Only the core
                // decides which other paths describe this same video.
                var candidate = Self.readPoster(file, maxDimension: 640)
                var index: UInt32 = 1
                while candidate == nil, self.current(revision),
                      let old = self.urlPosterPath(url, index: index) {
                    candidate = Self.readPoster(root.appendingPathComponent(old), maxDimension: 640)
                    index += 1
                }
                guard let image = candidate else {
                    reply.resume(returning: nil)
                    return
                }
                let result: CGImage? = self.lock.withLock {
                    guard self.holds(revision) else { return nil }
                    self.images.setObject(image, forKey: identity, cost: image.bytesPerRow * image.height)
                    return image
                }
                reply.resume(returning: result)
            }
        }
    }

    /// Where the poster of `url` is cached, relative to the session's cache directory.
    func urlPosterPath(_ url: String, index: UInt32 = 0) -> String? {
        var path = [CChar](repeating: 0, count: 99)
        let length = UInt(path.count)
        guard url.withCString({ okp_history_url_poster_path_at($0, index, &path, length) }) else { return nil }
        return String(cString: path)
    }

    func displayedImage(for entry: HistoryEntry, privateSession: Bool) async -> CGImage? {
        guard !privateSession, entry.isAvailable, entry.remoteId == nil else { return nil }
        if entry.source.kind == .url {
            return await displayedURLImage(entry.source.location, privateSession: privateSession)
        }
        guard let revision = revision(of: entry.source.location) else { return nil }
        while true {
            let result = await image(for: entry, privateSession: privateSession)
            // The card is still there when a server has found its disks.
            guard result == nil, current(revision), await waitForNextTry(entry.source.location) else {
                return current(revision) ? result : nil
            }
        }
    }

    /// A visible History card or Now Playing can precede the session's
    /// thumbnail write. Both share the profile's cache and directory watch.
    func displayedURLImage(_ url: String, privateSession: Bool) async -> CGImage? {
        guard !privateSession, !Task.isCancelled,
              let revision = revision() else { return nil }
        if let ready = await urlImage(url) {
            return current(revision) ? ready : nil
        }
        guard !Task.isCancelled, current(revision), let root = urlPosterRoot, root.isFileURL,
              let path = urlPosterPath(url) else { return nil }
        let folder = root.appendingPathComponent(path).deletingLastPathComponent()
        let id = UUID()
        let (events, signal) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
        lookupQueue.async { [self] in
            guard current(revision) else { signal.finish(); return }
            waiting[id] = signal
            if urlChanges != nil {
                signal.yield() // Close the gap between the miss and subscribing.
            } else if !watchPosters(in: folder) {
                // On first use the session may not have created its folder
                // yet. Stop these local retries as soon as a watch is active.
                for delay in [250, 1000, 3000, 6000] {
                    lookupQueue.asyncAfter(deadline: .now() + .milliseconds(delay)) { [weak self] in
                        guard let self, let listener = self.waiting[id], self.urlChanges == nil,
                              self.current(revision) else { return }
                        if !self.watchPosters(in: folder) { listener.yield() }
                    }
                }
            }
            // The session's thumbnail request times out after ten seconds.
            lookupQueue.asyncAfter(deadline: .now() + .seconds(11)) { [weak self] in
                self?.waiting[id]?.yield()
                self?.stopWaiting(id)
            }
        }
        defer { lookupQueue.async { [self] in stopWaiting(id) } }
        for await _ in events {
            guard !Task.isCancelled, current(revision) else { break }
            if let image = await urlImage(url) {
                return current(revision) ? image : nil
            }
        }
        return nil
    }

    private func watchPosters(in folder: URL) -> Bool {
        let fd = open(folder.path, O_EVTONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd != -1 else { return false }
        let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: fd, eventMask: .write, queue: lookupQueue)
        let notify: @Sendable () -> Void = { [weak self] in
            guard let self else { return }
            for listener in self.waiting.values { listener.yield() }
        }
        source.setRegistrationHandler(handler: notify)
        source.setEventHandler(handler: notify)
        source.setCancelHandler { _ = close(fd) }
        urlChanges = source
        source.activate()
        return true
    }

    private func stopWaiting(_ id: UUID) {
        waiting.removeValue(forKey: id)?.finish()
        if waiting.isEmpty {
            urlChanges?.cancel()
            urlChanges = nil
        }
    }

    /// The poster of a local video: the history shelf's entries and the Now Playing artwork
    /// of the open file share the decoder and the cache.
    func image(path: String, duration: Double, privateSession: Bool, retry: Bool = false) async -> CGImage? {
        guard !Task.isCancelled, !privateSession, canDecode, let allowed = revision(of: path) else { return nil }
        let cached = await preview(path: path, mounted: nil)
        var image = cached?.image
        if let cached, image == nil {
            image = await make(path: path, cached, duration: duration, revision: allowed, retry: retry)
        }
        if image == nil, !Task.isCancelled { putOff(path, key: cached?.key, revision: allowed) }
        return current(allowed) ? image : nil
    }

    private func make(path: String, _ cached: (key: String, image: CGImage?, volume: String), duration: Double,
                      revision allowed: Revision, retry: Bool) async -> CGImage? {
        guard !Task.isCancelled, current(allowed) else { return nil }
        let cancelled = PosterCancellation()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { reply in
                decodes.submit(key: cached.key, on: cached.volume) {
                    let image = cancelled.isCancelled ? nil : self.resolve(
                        path: path, key: cached.key, volume: cached.volume, duration: duration, revision: allowed,
                        cancelled: cancelled, retry: retry)
                    reply.resume(returning: !cancelled.isCancelled && self.current(allowed) ? image : nil)
                }
            }
        } onCancel: {
            cancelled.cancel()
        }
    }

    private func resolve(path: String, key: String, volume: String, duration: Double, revision: Revision,
                         cancelled: PosterCancellation, retry: Bool) -> CGImage? {
        guard current(revision), fingerprint(path) == key else { return nil }
        let identity = key as NSString
        if let cached = lookupQueue.sync(execute: {
            cachedImage(path: path, key: key, volume: volume, revision: revision)
        }) {
            return !cancelled.isCancelled && fingerprint(path) == key ? cached : nil
        }
        let url = directory?.appendingPathComponent(key).appendingPathExtension("png")
        let mount = decodes.network(volume)
        let retryDate = retryAfter.object(forKey: identity).map { $0 as Date } ?? .distantPast
        guard current(revision), !cancelled.isCancelled, retry || retryDate < Date(),
              retry || mount == nil || !isMissed(path, key: key, mount: mount!) else {
            return nil
        }
        // The place can come long after it was asked for.
        let sampled = decodes.heavy(on: volume) {
            current(revision) && !cancelled.isCancelled ? sample(path, duration) : nil
        }
        guard case .picture(let decoded)? = sampled else {
            if let mount, let sampled {
                miss(path, key: key, mount: mount, sampled, revision: revision)
                return nil
            }
            lock.withLock {
                if holds(revision), !cancelled.isCancelled {
                    retryAfter.setObject(Date().addingTimeInterval(15) as NSDate, forKey: identity)
                }
            }
            return nil
        }
        // A tile disappearing cancels delivery, not a completed frame. A
        // privacy switch, clear or grant removal still invalidates the write.
        guard current(revision), fingerprint(path) == key else { return nil }
        let png = url == nil ? nil : pngData(decoded)
        return lookupQueue.sync {
            let result: CGImage? = lock.withLock {
                guard holds(revision) else { return nil }
                if let directory, let url, let png {
                    try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                    if Self.fileType(directory) == .typeDirectory, (try? png.write(to: url, options: .atomic)) != nil {
                        UprightPicture.markChecked(url)
                        PosterFile.setVideo(path, of: url)
                    }
                }
                images.setObject(decoded, forKey: identity, cost: decoded.bytesPerRow * decoded.height)
                misses[path] = nil
                for mark in marks(key) { unlink(mark.path) }
                return decoded
            }
            if result != nil, let directory, let diskLimit {
                trimPosters(in: directory, limit: diskLimit)
            }
            return result
        }
    }

    /// Where it is written that the video of `key` has no picture.
    private func marks(_ key: String) -> [URL] {
        [directory, peerDirectory].compactMap { $0?.appendingPathComponent(key + ".none") }
    }

    /// Whether the video on a network volume is left alone for now, or until it changes.
    private func isMissed(_ path: String, key: String, mount: Int64) -> Bool {
        if marks(key).contains(where: { Self.fileType($0) == .typeRegular }) {
            // Another surface may have found that out while this one waited to ask again.
            lock.withLock { misses[path] = Miss(key: key, mount: mount, tries: 1, until: .distantFuture) }
            return true
        }
        return lock.withLock {
            guard let miss = misses[path], miss.key == key, miss.mount == mount else { return false }
            return miss.until > Date()
        }
    }

    /// Remember that a network volume gave no picture. Its disks may only be starting, so
    /// it is asked again soon, and then seldom.
    private func miss(_ path: String, key: String, mount: Int64, _ sample: PosterSample, revision: Revision) {
        // A volume that has gone meanwhile says nothing about the video.
        var none = false
        if case .nothing = sample { none = fingerprint(path) == key }
        lock.withLock {
            guard holds(revision) else { return }
            let last = misses[path].flatMap { $0.key == key && $0.mount == mount ? $0.tries : nil } ?? 0
            let pause = last == 0 ? pauses.first : pauses.later
            misses[path] = Miss(key: key, mount: mount, tries: last + 1,
                                until: none ? .distantFuture : Date().addingTimeInterval(pause))
            // A retry that got no answer takes back what an earlier read has found.
            if !none { for mark in marks(key) { unlink(mark.path) } }
            guard none, let directory else { return }
            try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            guard Self.fileType(directory) == .typeDirectory else { return }
            let mark = directory.appendingPathComponent(key + ".none")
            try? Data().write(to: mark, options: .withoutOverwriting)
            PosterFile.setVideo(path, of: mark)
        }
    }

    /// After any attempt without a picture of a video on a network volume the next one has a
    /// time to come. The attempt may never have got to the video: it can have gone with its
    /// volume, or be different each time because it is still being copied.
    private func putOff(_ path: String, key: String?, revision: Revision) {
        let mount = decodes.mountNumber(of: path)
        lock.withLock {
            guard holds(revision) else { return }
            var last = misses[path]
            // By its name a server mounted in a folder of the viewer is on the system's volume
            // while it is away. Only a file that is there is known to be a local one.
            if mount == nil, key != nil || last?.mount == 0 { last = nil }
            guard let mount = mount ?? last?.mount else { return misses[path] = nil }
            // That there is no picture was said of another version of the file.
            if let key, last?.until == .distantFuture, last?.key != key { last = nil }
            guard (last?.until ?? .distantPast) <= Date() else { return }
            let tries = last?.tries ?? 0
            misses[path] = Miss(key: last?.key ?? "", mount: last?.mount ?? mount, tries: tries + 1,
                                until: Date().addingTimeInterval(tries == 0 ? pauses.first : pauses.later))
        }
    }

    /// Wait until a video that gave no picture may be asked again, or a volume is mounted.
    /// Returns false when it is not to be asked, or nobody waits any more.
    func waitForNextTry(_ path: String) async -> Bool {
        guard let next = nextTry(path) else { return false }
        let id = UUID(), pause = max(min(pauses.first, 1), next.timeIntervalSinceNow)
        let (events, signal) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
        lock.withLock { sleepers[id] = signal }
        let timer = Task {
            guard (try? await Task.sleep(for: .seconds(pause))) != nil else { return }
            signal.yield()
        }
        defer {
            timer.cancel()
            lock.withLock { sleepers[id] = nil }
        }
        for await _ in events { return !Task.isCancelled }
        return false
    }

    private func wake() {
        for sleeper in lock.withLock({ Array(sleepers.values) }) { sleeper.yield() }
    }

    /// When a video on a network volume that did not answer may be asked again.
    func nextTry(_ path: String) -> Date? {
        lock.withLock { misses[path]?.until }.flatMap { $0 == .distantFuture ? nil : $0 }
    }

    /// The film that opens or plays, which comes before the pictures of network volumes.
    /// Returns whether they wait for it.
    func setFilm(_ path: String?) -> Bool { decodes.setFilm(path) }

    func isOnNetwork(_ path: String) -> Bool { decodes.isOnNetwork(path) }

    // Called serially after the first write and every 16 writes thereafter.
    // Keep directory enumeration and file removal outside the privacy lock.
    private func trimPosters(in directory: URL, limit: Int) {
        guard Self.fileType(directory) == .typeDirectory else { return }
        guard writesUntilTrim == 0 else { writesUntilTrim -= 1; return }
        writesUntilTrim = 15
        let keys: Set<URLResourceKey> = [.contentModificationDateKey, .isRegularFileKey, .fileSizeKey]
        guard let files = try? FileManager.default.contentsOfDirectory(
            at: directory, includingPropertiesForKeys: Array(keys)) else { return }
        let entries: [(url: URL, date: Date, size: Int)] = files.compactMap { url in
            guard Self.isPoster(url),
                  let values = try? url.resourceValues(forKeys: keys), values.isRegularFile == true
            else { return nil }
            return (url, values.contentModificationDate ?? .distantPast, values.fileSize ?? 0)
        }
        var kept = 0
        for entry in entries.sorted(by: { $0.date > $1.date }) {
            kept += entry.size
            if kept > limit { unlink(entry.url.path) }
        }
    }

    @Sendable static func sampleFrame(path: String, duration: Double) -> PosterSample {
        let width = 384
        let height = 216
        var pixels = Data(count: width * height * 4)
        let count = UInt(pixels.count)
        let sampled = path.withCString { path in
            pixels.withUnsafeMutableBytes { buffer in
                okp_history_poster_sample(path, duration, buffer.bindMemory(to: UInt8.self).baseAddress, count)
            }
        }
        guard sampled == 1, let provider = CGDataProvider(data: pixels as CFData),
              let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) else { return sampled == 0 ? .nothing : .unanswered }
        let format = CGBitmapInfo.byteOrder32Little.union(CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue))
        let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32,
                            bytesPerRow: width * 4, space: colorSpace, bitmapInfo: format, provider: provider,
                            decode: nil, shouldInterpolate: true, intent: .defaultIntent)
        return image.map(PosterSample.picture) ?? .unanswered
    }

    private func pngData(_ image: CGImage) -> Data? {
        let data = NSMutableData()
        guard let writer = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(writer, image, nil)
        return CGImageDestinationFinalize(writer) ? data as Data : nil
    }
}

private final class PosterCancellation: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false

    var isCancelled: Bool { lock.withLock { cancelled } }
    func cancel() { lock.withLock { cancelled = true } }
}

struct HistoryPoster: View {
    let entry: HistoryEntry
    let posters: HistoryPosters
    let privateSession: Bool
    let width: CGFloat
    let height: CGFloat
    var spotlight = false
    var showsProgress = true
    @State private var loaded: (key: Artwork, image: CGImage)?
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var scheme
    @AppStorage(Riviera.key) private var themed = false

    private struct Artwork: Equatable {
        let id: String
        let revision: Int64
        let available: Bool
    }

    private struct Request: Equatable {
        let artwork: Artwork
        let privateSession: Bool
    }

    @ViewBuilder
    private func display(_ image: Image, size: CGSize) -> some View {
        if spotlight, size.width > 0, size.height > 0 {
            // Preserve the top third on a wide, shallow canvas. Give a
            // vertical cover its own space rather than magnifying a strip.
            let portrait = size.height > size.width
            // Keep the centre of the image clear of the light title wash.
            let fraction: CGFloat = themed ? (scheme == .light ? 0.74 : 0.91) : (width > height * 2.3 ? 0.84 : 1)
            let span = portrait ? min(width * 0.46, height * size.width / size.height) : width * fraction
            let excess = max(0, span * size.height / size.width - height)
            image.resizable().scaledToFill()
                .frame(width: span, height: height, alignment: .top)
                .offset(y: -excess / 3)
                .clipped()
                .mask(LinearGradient(stops: [.init(color: .clear, location: 0),
                                             .init(color: .white, location: 0.25)],
                                     startPoint: .leading, endPoint: .trailing))
                .frame(width: width, height: height, alignment: .trailing)
                .background(PaletteRole.canvas.swiftUI)
        } else {
            image.resizable().scaledToFill()
        }
    }

    var body: some View {
        // Remote artwork stays in the active profile's in-memory cache.
        let library = posters.library
        let remote = privateSession ? nil : entry.remoteId.flatMap { library?.remoteViewing($0) }
        let series = spotlight || remote?.kind != "Episode" ? nil : remote?.seriesPoster.flatMap { library?.posters[$0.id] }
        let illustration = series ?? remote.flatMap { library?.backdrops[$0.id] ?? library?.posters[$0.shelfCover.id] }
        let artwork = Artwork(id: entry.id, revision: entry.updatedAtUnix, available: entry.isAvailable)
        let picture = !privateSession && loaded?.key == artwork ? loaded?.image : nil
        let edgeToEdge = spotlight && themed
        let mask = RoundedRectangle(cornerRadius: spotlight ? (themed ? 0 : 16) : width > 85 ? 10 : 6, style: .continuous)
        Color.clear
            .frame(width: width, height: height)
            .overlay {
                if let series {
                    // The whole cover, for its name is what tells the series.
                    Image(nsImage: series).resizable().scaledToFill()
                        .frame(width: width, height: height).clipped()
                        .blur(radius: height / 7, opaque: true).opacity(0.6)
                    Image(nsImage: series).resizable().scaledToFit()
                        .historyBounds("poster:\(entry.id)")
                } else if let illustration {
                    display(Image(nsImage: illustration), size: illustration.size)
                        .historyBounds("poster:\(entry.id)")
                } else if let picture {
                    display(Image(decorative: picture, scale: 1),
                            size: CGSize(width: picture.width, height: picture.height))
                        .opacity(!themed && entry.state == .finished ? 0.68 : 1)
                        .historyBounds("poster:\(entry.id)")
                } else {
                    LinearGradient(colors: [(themed ? Riviera.accent : Color.accentColor).opacity(0.17), Color.primary.opacity(0.06)],
                                   startPoint: .topLeading, endPoint: .bottomTrailing)
                    Image(systemName: entry.isAvailable ? (entry.hasKaraoke ? "music.mic" : "film") : "exclamationmark.triangle")
                        .font(.system(size: spotlight ? 40 : width >= 100 ? 22 : 12, weight: .light))
                        .foregroundStyle(.secondary)
                        .offset(x: spotlight ? width * 0.29 : 0)
                }
            }
            .overlay(alignment: .bottom) {
                if showsProgress && entry.state == .progress {
                    WatchedBar(fraction: entry.progress)
                        .historyBounds("progress:\(entry.id)")
                        .padding(.horizontal, spotlight ? 14 : 6)
                        .padding(.bottom, spotlight ? 7 : WatchedBar.inset)
                        .shadow(color: .black.opacity(0.3), radius: 1)
                }
            }
            .clipShape(mask)
            .overlay(mask.strokeBorder(.primary.opacity(edgeToEdge ? 0 : 0.09), lineWidth: 0.5))
            .background {
                // Diffuse light from the same decoded still. No extra media read,
                // no stored image and no crossfade from a previous session.
                if spotlight, !themed, !privateSession, !reduceTransparency, let picture {
                    Image(decorative: picture, scale: 1)
                        .resizable()
                        .saturation(1.6)
                        .blur(radius: 32)
                        .opacity(scheme == .dark ? 0.6 : 0.42)
                        .offset(y: 7)
                        .allowsHitTesting(false)
                }
            }
            .accessibilityHidden(true)
            .jellyfinHistoryPoster(library, item: remote)
            .task(id: Request(artwork: artwork, privateSession: privateSession)) {
                if let remote {
                    if spotlight { library?.loadBackdrop(remote) }
                    return
                }
                let resolved = await posters.displayedImage(for: entry, privateSession: privateSession)
                guard !Task.isCancelled else { return }
                loaded = resolved.map { (key: artwork, image: $0) }
            }
    }
}
