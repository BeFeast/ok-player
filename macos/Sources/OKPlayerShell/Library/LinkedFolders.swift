import AppKit
import Observation

/// A symbolic link or Finder alias a scan met inside a library folder.
struct LocalLink: Decodable, Identifiable, Hashable {
    let path, name: String
    /// Where a symbolic link points, as written. Nil for a Finder alias.
    let target: String?
    /// When the link itself last changed. A retargeted alias differs only here.
    var stamp: UInt64? = nil
    var id: String { path }
}

struct LocalSubfolder: Decodable, Identifiable, Equatable {
    let path, name: String
    var id: String { path }
}

/// What the row shows for one link.
struct LinkCard: Identifiable, Equatable {
    enum State: Equatable { case checking, ready, offline, denied, missing }
    let link: LocalLink
    var state = State.checking
    /// "Media · NFS", from the mount table. Never asks the server.
    var place: String?
    var target: String?
    var isVideo = false
    var contents: String?
    /// The target already belongs to another library folder.
    var inLibrary = false
    var id: String { link.path }

    var caption: String {
        switch state {
        case .checking: [place, "Checking…"].compactMap { $0 }.joined(separator: " · ")
        case .offline: ["Not connected", place].compactMap { $0 }.joined(separator: " · ")
        case .denied: ["No access", place].compactMap { $0 }.joined(separator: " · ")
        case .missing: "Original not found"
        case .ready: [place, inLibrary ? "In Library" : contents].compactMap { $0 }.joined(separator: " · ")
        }
    }
}

/// Names the disk or server that holds a path. The mount table is already in
/// memory, so this answers at once even when the server is gone.
enum LinkPlace {
    struct Mount: Equatable { let point, source, type: String }

    static func mounts() -> [Mount] {
        var table: UnsafeMutablePointer<statfs>?
        let count = getmntinfo_r_np(&table, MNT_NOWAIT)
        guard count > 0, let table else { return [] }
        defer { free(table) }
        func text<T>(_ value: T) -> String {
            withUnsafeBytes(of: value) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
        }
        return (0..<Int(count)).map { index in
            Mount(point: text(table[index].f_mntonname), source: text(table[index].f_mntfromname),
                  type: text(table[index].f_fstypename))
        }
    }

    static func describe(_ path: String, mounts: [Mount]) -> (label: String, connected: Bool) {
        let mount = mounts.filter { path == $0.point || path.hasPrefix($0.point == "/" ? "/" : $0.point + "/") }
            .max { $0.point.count < $1.point.count }
        let parts = path.split(separator: "/").map(String.init)
        guard let mount, mount.point != "/", mount.point.hasPrefix("/Volumes/") else {
            if parts.count > 1, parts[0] == "Volumes" { return (parts[1], false) }
            return ("On this Mac", true)
        }
        // Taken from the text: a file URL would ask the server what the path is.
        let volume = mount.point.split(separator: "/").last.map(String.init) ?? mount.point
        switch mount.type {
        case "nfs":
            // server:/mnt/tank/films is the storage pool "tank" on that server.
            let export = mount.source.drop { $0 != ":" }.dropFirst().split(separator: "/").map(String.init)
            return ((export.count > 1 && export[0] == "mnt" ? export[1] : volume) + " · NFS", true)
        case "smbfs": return (volume + " · SMB", true)
        case "afpfs": return (volume + " · AFP", true)
        default: return (volume, true)
        }
    }
}

enum LinkTarget {
    /// The recorded location of an alias, without looking for the original.
    static func recorded(_ link: LocalLink) -> String? {
        if let target = link.target { return target }
        guard let data = try? URL.bookmarkData(withContentsOf: URL(fileURLWithPath: link.path, isDirectory: false)) else { return nil }
        return URL.resourceValues(forKeys: [.pathKey], fromBookmarkData: data)?.path
    }

    /// Follow the link. Can block while a server is away. Never mounts a disk
    /// or shows a dialog.
    static func resolve(_ link: LocalLink) -> String? {
        if let target = link.target { return target }
        return try? URL(resolvingAliasFileAt: URL(fileURLWithPath: link.path, isDirectory: false),
                        options: [.withoutUI, .withoutMounting]).path
    }
}

/// Follows links beside the scan, so a silent server never holds up the videos
/// that are on this Mac.
@Observable
final class LinkedFolders {
    typealias Browse = (String, @escaping (LocalCatalogReply) -> Void) -> Void
    /// One open folder. The stack is the way back to the row of links.
    struct Level: Equatable { let name, path: String }

    private(set) var cards: [LinkCard] = []
    private(set) var levels: [Level] = []
    private(set) var subfolders: [LocalSubfolder] = []
    private(set) var items: [LocalCatalogItem] = []
    private(set) var loading = false
    private(set) var problem: String?
    /// The open folder could not be read to the end.
    private(set) var partial = false
    private var openedID: String?
    /// Read from the row, so a folder added while it is open says so at once.
    var opened: LinkCard? { cards.first { $0.id == openedID } }
    /// The folder just left, so a long list can return to it.
    private(set) var landing: String?

    @ObservationIgnored private let browse: Browse
    @ObservationIgnored private let queue = DispatchQueue(label: "OKPlayer.LinkedFolders", qos: .utility, attributes: .concurrent)
    /// A call that has not returned yet is never repeated.
    @ObservationIgnored private var pending: Set<LocalLink> = []
    @ObservationIgnored private var listing: Set<String> = []
    @ObservationIgnored private var confirming: Set<String> = []
    /// The video the user asked for last. Moving on forgets it.
    @ObservationIgnored private var wanted: (path: String, perform: (MediaSource) -> Void)?
    private var grants: [String] = []
    @ObservationIgnored private var request = 0
    @ObservationIgnored var patience = 3.0
    @ObservationIgnored var mounts: () -> [LinkPlace.Mount] = LinkPlace.mounts
    @ObservationIgnored var recorded: (LocalLink) -> String? = LinkTarget.recorded
    @ObservationIgnored var resolve: (LocalLink) -> String? = LinkTarget.resolve
    @ObservationIgnored var itemsChanged: () -> Void = {}

    init(browse: @escaping Browse) { self.browse = browse }

    static let offlineHelp = "Not connected. Connect the drive or server, then try again."

    func update(_ links: [LocalLink], grants: [String]) {
        self.grants = grants
        let known = Dictionary(cards.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        cards = links.map { link in
            if let card = known[link.path], card.link == link { return card }
            return LinkCard(link: link)
        }
        links.forEach { check($0) }
    }

    /// `asked` leaves "Checking…" up long enough to be seen after a click.
    func check(_ link: LocalLink, asked: Bool = false) {
        if !pending.insert(link).inserted {
            guard asked else { return }
            change(link) { $0.state = .checking }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
                guard let self, pending.contains(link) else { return }
                change(link) { $0.state = .offline }
            }
            return
        }
        change(link) { if $0.state != .ready { $0.state = .checking } }
        let (mounts, recorded, resolve) = (self.mounts, self.recorded, self.resolve)
        queue.async { [weak self] in
            if asked { Thread.sleep(forTimeInterval: 0.5) }
            let written = recorded(link)
            let place = written.map { LinkPlace.describe($0, mounts: mounts()) }
            DispatchQueue.main.async {
                self?.change(link) {
                    $0.place = place?.label
                    if place?.connected == false { $0.state = .offline }
                }
            }
            // An alias whose folder is closed does not resolve. Its recorded
            // path lets the core say whether it is closed or gone.
            let target = resolve(link) ?? written
            DispatchQueue.main.async {
                guard let self else { return }
                let connected = place?.connected != false
                guard let target else { return self.finish(link, connected: connected, target: nil, reply: nil) }
                self.browse(target) { [weak self] reply in
                    self?.finish(link, connected: connected, target: target, reply: reply)
                }
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + patience) { [weak self] in
            guard let self, pending.contains(link) else { return }
            change(link) { $0.state = .offline }
        }
    }

    /// The core has already asked the file system. Asking again here, on the
    /// main thread, would freeze the window while a server is silent.
    private func finish(_ link: LocalLink, connected: Bool, target: String?, reply: LocalCatalogReply?) {
        pending.remove(link)
        guard let target, let reply else {
            return change(link) { $0.state = connected ? .missing : .offline }
        }
        if reply.error != nil {
            switch reply.reason {
            // A link to something other than a folder or a video is not ours to show.
            case "unsupported": cards.removeAll { $0.link == link }
            case "denied": change(link) { $0.state = .denied }
            case "missing": change(link) { $0.state = connected ? .missing : .offline }
            default: change(link) { $0.state = .offline }
            }
            return
        }
        let real = reply.target ?? target
        if let own = grants.first(where: { Self.holds($0, link.path) }), Self.holds(own, real) {
            cards.removeAll { $0.link == link }
            return
        }
        let place = LinkPlace.describe(real, mounts: mounts()).label
        change(link) {
            $0.state = .ready
            $0.target = real
            $0.place = place
            $0.isVideo = reply.directory == false
            $0.contents = $0.isVideo ? "Video" : Self.contents(folders: reply.subfolders?.count ?? 0, videos: reply.items?.count ?? 0)
            $0.inLibrary = self.inLibrary(real)
        }
    }

    private static func holds(_ grant: String, _ path: String) -> Bool { path == grant || path.hasPrefix(grant + "/") }

    func inLibrary(_ path: String) -> Bool { grants.contains { Self.holds($0, path) } }

    static func contents(folders: Int, videos: Int) -> String {
        var parts: [String] = []
        if folders > 0 { parts.append(folders == 1 ? "1 folder" : "\(folders) folders") }
        if videos > 0 { parts.append(videos == 1 ? "1 video" : "\(videos) videos") }
        return parts.isEmpty ? "No videos" : parts.joined(separator: ", ")
    }

    private func change(_ link: LocalLink, _ edit: (inout LinkCard) -> Void) {
        guard let index = cards.firstIndex(where: { $0.link == link }) else { return }
        var card = cards[index]
        edit(&card)
        if card != cards[index] { cards[index] = card }
    }

    func open(_ card: LinkCard) {
        guard card.state == .ready, !card.isVideo, let target = card.target else { return }
        openedID = card.id
        landing = nil
        levels = [Level(name: card.link.name, path: target)]
        load()
    }

    func open(_ folder: LocalSubfolder) {
        guard !levels.isEmpty else { return }
        landing = nil
        levels.append(Level(name: folder.name, path: folder.path))
        load()
    }

    func back() {
        guard !levels.isEmpty else { return }
        landing = levels.removeLast().path
        if levels.isEmpty { close() } else { load() }
    }

    func close() {
        request += 1
        wanted = nil
        levels = []
        openedID = nil
        landing = nil
        show(LocalCatalogReply())
    }

    func reload() { if !levels.isEmpty { load() } }

    private func show(_ reply: LocalCatalogReply) {
        loading = false
        problem = nil
        partial = reply.partial == true
        subfolders = reply.subfolders ?? []
        items = reply.items ?? []
        itemsChanged()
    }

    /// A path on a volume that is not mounted is away, not deleted.
    private func explain(_ reply: LocalCatalogReply, path: String) -> String? {
        guard let error = reply.error else { return nil }
        if reply.reason == "missing", !LinkPlace.describe(path, mounts: mounts()).connected { return Self.offlineHelp }
        return error
    }

    private func load() {
        guard let level = levels.last else { return }
        request += 1
        wanted = nil
        let current = request
        show(LocalCatalogReply())
        loading = true
        if listing.insert(level.path).inserted {
            browse(level.path) { [weak self] reply in
                guard let self else { return }
                listing.remove(level.path)
                guard loading, levels.last?.path == level.path else { return }
                show(reply)
                problem = explain(reply, path: level.path)
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + patience) { [weak self] in
            guard let self, request == current, loading else { return }
            problem = Self.offlineHelp
        }
    }

    /// Check a video just before it plays, without waiting on a lost server.
    /// An answer after the time limit no longer starts anything.
    func confirm(_ path: String, perform: @escaping (MediaSource) -> Void) {
        request += 1
        let current = request
        problem = nil
        wanted = (path, perform)
        if confirming.insert(path).inserted {
            browse(path) { [weak self] reply in
                guard let self else { return }
                confirming.remove(path)
                guard let wanted, wanted.path == path else { return }
                self.wanted = nil
                if reply.error == nil, reply.directory == false {
                    wanted.perform(MediaSource(kind: .local, location: reply.target ?? path))
                } else {
                    problem = explain(reply, path: path) ?? "This is no longer a video."
                }
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + patience) { [weak self] in
            guard let self, request == current, wanted != nil else { return }
            wanted = nil
            problem = Self.offlineHelp
        }
    }
}
