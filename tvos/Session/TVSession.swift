import Foundation
import Observation

struct TVItem: Decodable, Identifiable, Equatable {
    let id: String
    let title: String
    let kind: String
    let folder: Bool
    let collection: String?
    var video: TVVideo?
    var artworkTag: String?
}

/// A folder that a refusal has closed, under the library that listed it.
struct TVClosedFolder: Decodable, Hashable {
    let root, id: String
}

/// A library that can be shown on a device that shows only chosen ones.
struct TVLibraryChoice: Decodable, Identifiable, Equatable {
    let id: String
    let title: String
    var collection: String?
    let shown: Bool
}

/// What a device is called, and what it does with a library that is its own.
struct TVDevice {
    /// Set on a device that keeps places and shows chosen libraries only. An Apple TV shows all.
    struct Own {
        /// The folder for the places. They leave neither the device nor that folder.
        var places: URL
    }
    var name = "Apple TV"
    var own: Own?
    /// Where an Apple TV keeps places. Nil: it keeps none.
    var places: TVPlaces?
    /// Home mixes entries from different libraries. Check their parents before showing anything.
    var opensHome = false
}

struct TVReply: Decodable {
    var error: String?
    var expired: Bool?
    var accessDenied: Bool?
    var policyRefusal: Bool?
    var closed: [TVClosedFolder]?
    var code: String?
    var user: String?
    var verifiedLAN: Bool?
    var libraries: [TVItem]?
    var entries: [TVItem]?
    var nextOffset: Int?
    var missing: String?
    var server: String?
    var credential: String?
    var stream: String?
    var items: [TVRow]?
    var copied: Bool?
    var times: TVServerTimes?
    var choices: [TVLibraryChoice]?
    var fileRevision: String?
    var place: String?
    /// The file with the places of this account.
    var document: String?
    /// Whether the server may hear of the places of this account, and whether that can be changed.
    var sync: Bool?
    var writable: Bool?
    /// A no that could not be written. The core keeps to it until it ends.
    var revokePending: Bool?
    var start: Double?
    var captions: TVCaptions?
    var sounds: Int?
    var tracks: TVTracks?
    /// The server may still copy a film that was closed.
    var ending: Bool?
    var folders: String?
    var hiddenSet: UInt64?
}

/// The button over the opening titles. Another id each time it comes, so that a press from a phone that is
/// late finds nothing.
struct TVSkipIntro {
    let id = String(format: "%016llx", UInt64.random(in: 0...UInt64.max))
    /// Whether it was still there.
    let press: @MainActor () -> Bool
}

/// Only presentation lives here. The production Jellyfin client owns network
/// access, policy, pairing, navigation grants and response validation.
@MainActor @Observable
final class TVSession {
    typealias Send = ([String: Any]) async -> TVReply

    let send: Send
    let device: TVDevice
    private let recordPlayback: ((TVConnectivity, TVPlayback) -> Void)?
    private let store: TVStore
    private let waitForPoll: () async throws -> Void
    private var source = TVGrantSource.none
    private var epoch = 0
    private var signOuts = 0
    @ObservationIgnored private var viewerChose = false

    /// A deliberate action takes precedence over the one-shot launch request.
    func cancelUpdateRestore() { viewerChose = true }
    private var privateLibraries: [String] = []
    private(set) var started = false
    private(set) var user: String?
    private(set) var verifiedLAN = false
    private(set) var code: String?
    private(set) var status: String?
    private(set) var error: String?
    private(set) var streamRefusal: String?
    private(set) var warning: String?
    private(set) var saved = false
    private(set) var libraries: [TVItem] = []
    private(set) var path: [TVItem] = []
    private(set) var entries: [TVItem] = []
    private(set) var awaitingFolderIndex = false
    private(set) var hasMissingItems = false
    private(set) var nextOffset: Int?
    /// The row that the focus belongs on after a load, unless the viewer has moved it meanwhile.
    private(set) var returnFocusID: String?
    private struct FolderChoice {
        let id: String
        let index: Int
        let pages: Int
    }
    private var folderChoices: [[String]: FolderChoice] = [:]
    private var pages = 0

    /// Whether `entries` are what the server listed for `path`.
    private var loaded = false
    private typealias Page = (path: [TVItem], entries: [TVItem], next: Int?, loaded: Bool, missing: Bool)
    /// A repeated choice must not replace the original page with its loading screen.
    private var returnPage: Page?
    /// What refusals have closed since the libraries were loaded, until it is listed again. The core
    /// names a folder only once, also when nobody waits for that answer any more.
    private var refused: [TVClosedFolder: String] = [:]
    /// Another account or a new list of libraries. An older answer says nothing about it.
    private var policy = 0
    /// Every library there is to choose from, on a device that shows only chosen ones.
    private(set) var choices: [TVLibraryChoice] = []
    /// The chosen ones. Nil until somebody was asked.
    private(set) var allowed: [String]?
    /// The chosen libraries are in force. Before that, nothing of the library may be shown.
    private(set) var isOpen = false
    /// Grows with every change of what may be shown. An answer to an older question is void.
    private(set) var policies = 0
    private(set) var privateSession = false
    /// Whether the server hears of the places in films, as this user has chosen. Nil: there is no
    /// choice, because this device tells no server or has nowhere to keep the answer.
    private(set) var sharesPlaces: Bool?
    /// Somebody signed in, and that is not in the store yet.
    @ObservationIgnored private var unsaved = false
    private(set) var presentation: TVPresentation? {
        didSet {
            guard presentation?.id != oldValue?.id else { return }
            opens &+= 1
            transport = nil
            fileRevision = nil
            afterUpdate = nil
            resumed = false
            lacks = TVLacks()
            (tracks, subtitlesOn, trackProblem, soundChange) = (nil, TVSubtitlesOn(), nil, nil)
            (openAnew, showSubtitles) = (nil, nil)
            onPlaybackChange?()
        }
    }
    /// Counts every video that opens or closes.
    private(set) var opens: UInt64 = 0
    /// The player on screen, once it has a stream.
    @ObservationIgnored private(set) var transport: TVTransport?
    @ObservationIgnored private(set) var fileRevision: String?
    @ObservationIgnored private var afterUpdate: ((String, Double, Double) -> Bool)?
    /// Whether this Apple TV and its screen show HDR.
    @ObservationIgnored var showsHDR: () -> Bool = { false }
    /// How the current video opened. Every report of its playback carries it.
    @ObservationIgnored private(set) var opening = TVOpening()
    /// What the times of `opening` count from: the choice of the viewer, or a later attempt.
    @ObservationIgnored private var countsFrom = ContinuousClock.now
    /// The next stream is an attempt of its own: after a sleep, a lost stream or a failure that was told.
    @ObservationIgnored private var countsAnew = false
    @ObservationIgnored var clock: () -> ContinuousClock.Instant = { .now }
    /// Where the current video opens, now and after a failure: the resume point until there
    /// is a picture, then the last position.
    @ObservationIgnored private(set) var place = 0.0
    /// The app is off the screen, or the Apple TV sleeps.
    private(set) var asleep = false
    /// The video opens paused, because it was on when the app left the screen.
    @ObservationIgnored private(set) var holds = false
    /// How long opening a video again after sleep is tried, and the pause between attempts.
    @ObservationIgnored var retryLimit = Duration.seconds(15)
    @ObservationIgnored var retryPause = Duration.seconds(1)
    @ObservationIgnored var onPlaybackChange: (() -> Void)?
    // The library's SwiftUI observers can be suspended under a full-screen player.
    private(set) var playback = TVPlayback() {
        didSet {
            guard playback != oldValue else { return }
            recordPlayback?(connectivity, playback)
            onPlaybackChange?()
        }
    }
    @ObservationIgnored private var streamOwner: UUID?
    /// The core has said where the current video goes on.
    @ObservationIgnored private var resumed = false
    /// What the place of the open stream is kept under. Nil on an Apple TV and in a private session.
    @ObservationIgnored private var keeper: String?
    @ObservationIgnored private var length: Double?
    @ObservationIgnored private var samples: Task<Void, Never>?
    /// When the places were last copied, and what the core was last told on an Apple TV.
    @ObservationIgnored private lazy var copied = clock()
    @ObservationIgnored private lazy var told = (playing: false, at: clock())
    /// What the open video has and this device does not play yet.
    private(set) var lacks = TVLacks()
    @ObservationIgnored private var stopping: Task<Void, Never>?
    /// Only in memory: until the app ends, somebody signs out or a private session begins or ends.
    @ObservationIgnored private var chosenSubtitles: [String: TVSubtitleChoice] = [:]
    /// The sounds, by their ids and for as long as the subtitles.
    @ObservationIgnored private var chosenSounds: [String: String] = [:]
    /// The tracks of the stream that was opened last.
    private(set) var tracks: TVTracks?
    private(set) var subtitlesOn = TVSubtitlesOn() {
        didSet { if subtitlesOn != oldValue { onPlaybackChange?() } }
    }
    /// "Skip intro", while it is on the screen.
    @ObservationIgnored var skipIntro: TVSkipIntro? {
        didSet { if skipIntro?.id != oldValue?.id { onPlaybackChange?() } }
    }
    /// One sentence for a while after a sound that did not open.
    private(set) var trackProblem: String?
    /// Another sound is another stream. This is there from the choice until the picture is back.
    struct SoundChange: Equatable {
        /// What was chosen before. Nil: nothing.
        var before: String?
        var length: Double?
        /// The new one. Nil: it did not open, and the one from before comes back.
        var wanted: String?
    }
    @ObservationIgnored private(set) var soundChange: SoundChange?
    /// The screen of the video opens its stream once more, or changes its subtitles.
    @ObservationIgnored var openAnew: (() -> Void)?
    @ObservationIgnored var showSubtitles: ((TVSubtitleChoice) -> Void)?
    @ObservationIgnored var problemTime = Duration.seconds(10)
    var address: String
    var allowHTTP = false

    init(store: TVStore, address: String = "", device: TVDevice = TVDevice(),
         waitForPoll: @escaping () async throws -> Void = { try await Task.sleep(for: .seconds(5)) },
         recordPlayback: ((TVConnectivity, TVPlayback) -> Void)? = nil,
         send: @escaping Send) {
        self.store = store
        self.recordPlayback = recordPlayback
        self.address = address
        self.device = device
        self.waitForPoll = waitForPoll
        self.send = send
    }

    func start() async {
        guard !started else { return }
        started = true
        do {
            guard let grant = try store.load() else { return }
            saved = true
            source = store.source
            address = grant.server
            privateLibraries = grant.privateLibraries
            allowed = grant.allowedLibraries
            let current = begin("Checking server and account…")
            var request: [String: Any] = [
                "action": "restore", "server": grant.server, "credential": grant.credential,
            ]
            if let route = grant.route { request["route"] = route }
            let reply = await send(request)
            guard accept(reply, current) else { return }
            await signedIn(reply, remember: false)
        } catch {
            self.error = "Could not read the secure sign-in. Retry or use Quick Connect."
        }
    }

    func retry() async {
        let current = begin("Reconnecting…")
        _ = await send(["action": "disconnect"])
        guard current == epoch else { return }
        clearAccount()
        status = nil
        started = false
        await start()
    }

    func pair() async {
        source = .quickConnect
        let current = begin("Requesting a code…")
        var reply = await send(["action": "connect", "server": address, "allow_lan_http": allowHTTP])
        for _ in 0..<36 {
            guard accept(reply, current) else { return }
            if reply.user != nil {
                code = nil
                await signedIn(reply, remember: true)
                return
            }
            guard let digits = reply.code else { break }
            code = digits
            status = "Waiting for approval…"
            do { try await waitForPoll() } catch { break }
            guard current == epoch else { return }
            reply = await send(["action": "poll"])
        }
        guard current == epoch else { return }
        if reply.user != nil {
            code = nil
            await signedIn(reply, remember: true)
            return
        }
        await signOut()
        error = "Quick Connect timed out. Request another code."
    }

    func signOut() async {
        signOuts &+= 1
        (chosenSubtitles, chosenSounds) = ([:], [:])
        let current = begin("Signing out…")
        if device.own != nil || device.places != nil {
            close()
            // The core forgets the places with the account. The last one has to be there first.
            if let presentation { closeVideo(presentation) }
            await samples?.value
            await forgetPlaces()
            guard current == epoch else { return }
        }
        clearAccount()
        do {
            try store.save(nil)
            saved = false
        } catch {
            warning = "Could not remove the saved account from Keychain."
        }
        _ = await send(["action": "logout"])
        guard current == epoch else { return }
        status = nil
    }

    /// An Apple TV is shared by a household. Nothing of what was watched by somebody who has left stays on
    /// it, and nothing is lost of those who stay.
    private func forgetPlaces() async {
        guard let places = device.places else { return }
        guard let users, !users.list.isEmpty else { return await places.forget() }
        // Nobody leaves who has not come yet.
        guard let leaving = users.current else { return }
        let others = users.list.filter { $0.id != leaving.id }
        guard !others.isEmpty else { return await places.forget() }
        await places.forget(users.document(of: leaving.id), keeping: others.map { users.document(of: $0.id) })
    }

    /// Everybody who has signed in, on a device that knows several.
    var users: TVUsers? { store as? TVUsers }

    /// Another device shows this code, and the one who is signed in here lets it in.
    func approve(_ code: String) async -> Bool {
        guard user != nil else { return false }
        return await send(["action": "approve", "code": code]).error == nil
    }

    /// Somebody else goes on here, who has signed in before. Nobody is signed out.
    func use(_ id: String) async {
        guard let users, users.isAdding || users.currentID != id || (user == nil && status == nil),
              users.list.contains(where: { $0.id == id }) else { return }
        var unkept = false
        do { try users.choose(id) } catch { unkept = true }
        await openChosen()
        if unkept, users.currentID == id, warning == nil { warning = "Could not save this choice. The next start opens the one from before." }
    }

    /// The form for one more sign-in. The one in use stays signed in on the server and in the store.
    func addUser() async {
        guard let users else { return }
        users.beginAdding()
        guard await leave("Closing this library…") else { return }
        privateLibraries = []
        started = true
    }

    /// Back to the one from before.
    func cancelAdding() async {
        guard let users, users.isAdding else { return }
        users.cancelAdding()
        await openChosen()
    }

    private func openChosen() async {
        guard await leave("Opening the library…") else { return }
        started = false
        await start()
    }

    /// Nothing of the one in use stays on the screen, and no later answer of theirs counts. The server is
    /// not told, so their sign-in stays good.
    private func leave(_ message: String) async -> Bool {
        signOuts &+= 1
        (chosenSubtitles, chosenSounds) = ([:], [:])
        let current = begin(message)
        clearAccount()
        saved = false
        // The last place belongs to the one who leaves. The core has to have it first.
        await samples?.value
        guard current == epoch else { return false }
        _ = await send(["action": "disconnect"])
        guard current == epoch else { return false }
        status = nil
        return true
    }

    private func clearAccount() {
        if let presentation { closeVideo(presentation) }
        playback = TVPlayback()
        opening = TVOpening()
        source = .none
        user = nil
        verifiedLAN = false
        code = nil
        warning = nil
        libraries = []
        path = []
        entries = []
        hasMissingItems = false
        nextOffset = nil
        loaded = false
        choices = []
        allowed = nil
        sharesPlaces = nil
        unsaved = false
        close()
        resetNavigation()
    }

    /// Nothing of the library may be shown until a policy is in force again.
    private func close() {
        isOpen = false
        policies &+= 1
    }

    private func resetNavigation() {
        folderChoices = [:]
        returnFocusID = nil
        pages = 0
        forgetRefusals()
    }

    private func forgetRefusals() {
        returnPage = nil
        refused = [:]
        policy &+= 1
    }

    private func signedIn(_ reply: TVReply, remember: Bool) async {
        guard let name = reply.user else {
            status = nil
            error = "Jellyfin did not provide a user."
            return
        }
        user = name
        store.signedIn(as: name)
        verifiedLAN = reply.verifiedLAN == true
        unsaved = remember
        await refresh(remember: remember)
    }

    func refresh(remember: Bool = false) async {
        let current = begin("Loading libraries…")
        let selected = path.first?.id
        libraries = []
        path = []
        entries = []
        hasMissingItems = false
        nextOffset = nil
        loaded = false
        resetNavigation()
        var policy: [String: Any] = [
            "action": "visibility", "private_libraries": privateLibraries,
            "show_adult": false, "libraries": true,
        ]
        if let places = device.places {
            await samples?.value
            await places.restore()
            guard current == epoch else { return }
            policy["viewing"] = ["directory": places.directory.path]
        }
        if let own = device.own {
            close()
            // The core ends the stream with the old policy. Its place has to be there first.
            if let presentation { closeVideo(presentation) }
            await samples?.value
            guard current == epoch else { return }
            policy["allowed_libraries"] = allowed ?? []
            policy["private_session"] = privateSession
            policy["viewing"] = ["directory": own.places.path]
        }
        if device.opensHome { policy["check_folders"] = true }
        let result = await send(policy)
        guard accept(result, current) else { return }
        guard let roots = result.libraries else {
            error = "Jellyfin did not return a library list."
            return
        }
        choices = result.choices ?? []
        if let document = result.document { store.keepsPlaces(in: document) }
        sharesPlaces = device.places != nil && result.writable == true ? result.sync == true && result.revokePending != true : nil
        // The first load may have failed, and this is the one after it.
        if remember || unsaved, !address.lowercased().hasPrefix("http://") {
            status = "Saving this account…"
            let grant = await send(["action": "credential"])
            guard current == epoch else { return }
            do {
                guard let origin = grant.server, let data = grant.credential else { throw TVFailure.storage }
                try store.save(TVGrant(server: origin, credential: data, privateLibraries: privateLibraries,
                                       allowedLibraries: allowed))
                saved = true
                unsaved = false
            } catch {
                warning = "Could not save this connection. Sign in again next time."
            }
            status = nil
        }
        if device.opensHome {
            // During the first scan the core has no answer. After a failure it verifies
            // each offered item instead, keeping unverified titles out of every list.
            let deadline = ContinuousClock.now + .seconds(15)
            awaitingFolderIndex = true
            status = "Checking libraries…"
            while current == epoch {
                let reply = await send(["action": "folders"])
                guard current == epoch else { return }
                if reply.error != nil { _ = accept(reply, current); return }
                if reply.folders == "later" { break }
                if reply.folders == "ready", (reply.hiddenSet ?? 0) > 0 {
                    awaitingFolderIndex = false
                    break
                }
                guard reply.folders == "loading", !Task.isCancelled, ContinuousClock.now < deadline else {
                    status = nil
                    error = "Could not check library folders. Try again shortly."
                    return
                }
                try? await Task.sleep(for: .milliseconds(250))
            }
            guard current == epoch else { return }
            status = nil
            libraries = roots
            return
        }
        libraries = roots
        guard device.own == nil else {
            isOpen = allowed != nil
            return // Its lists come from the core as a phone gets them.
        }
        if let root = roots.first(where: { $0.id == selected }) ?? roots.first {
            await open([root])
        }
    }

    /// The core's lists were refused. When that was because Jellyfin has ended the sign-in, the core
    /// says so to any request, without asking a server.
    func checkSignIn() async {
        guard user != nil, status == nil else { return }
        let current = epoch
        let reply = await send(["action": "tvtimes"])
        if reply.expired == true { _ = accept(reply, current) }
    }

    /// Show these libraries and no others. One that comes to the server later is not among them.
    func show(_ libraries: [String]) async {
        allowed = libraries
        warning = nil
        do {
            if var grant = try store.load() {
                grant.allowedLibraries = libraries
                try store.save(grant)
            }
        } catch {
            warning = "Could not save the choice of libraries."
        }
        await refresh()
    }

    /// From now on. A film that is open is told of when it is opened again.
    func setSharesPlaces(_ on: Bool) async {
        guard let before = sharesPlaces, before != on else { return }
        let current = epoch
        warning = nil
        sharesPlaces = on
        let reply = await send(["action": "consent", "enabled": on])
        // The answer is in the document. An older copy of that must not bring back the other one.
        await device.places?.keep()
        guard current == epoch else { return }
        sharesPlaces = reply.sync == true && reply.revokePending != true
        if reply.error != nil || sharesPlaces != on {
            warning = "Could not save the choice about playback progress."
        }
    }

    /// Nothing that is watched in a private session is kept, and nothing kept is shown.
    func setPrivate(_ on: Bool) async {
        guard on != privateSession else { return }
        if let presentation { closeVideo(presentation) }
        // Nor does a report say how long such a film took.
        opening = TVOpening()
        privateSession = on
        (chosenSubtitles, chosenSounds) = ([:], [:])
        if user != nil { await refresh() }
    }

    func open(_ destination: [TVItem], offset: Int = 0) async {
        returnFocusID = nil
        if loaded, destination.dropLast().elementsEqual(path), let child = destination.last,
           let index = entries.firstIndex(of: child) {
            folderChoices[path.map(\.id)] = FolderChoice(id: child.id, index: index, pages: pages)
        }
        let listed = entries.count
        guard await load(destination, offset: offset) else { return }

        // A refusal can land us several levels above the requested folder.
        let current = path.map(\.id)
        let choice = folderChoices[current]
        folderChoices = folderChoices.filter { $0.key.count < current.count && current.starts(with: $0.key) }
        guard loaded else { return }
        let selectable = { [self] in entries.indices.filter { entries[$0].folder || entries[$0].video != nil } }
        guard let choice else {
            let rows = selectable()
            var target: Int?
            if offset > 0 {
                // Without a new row the button keeps the focus, for as long as it is there.
                target = rows.first { $0 >= listed } ?? (nextOffset == nil ? rows.last : nil)
            } else if path.count > 1 {
                target = rows.first // A library is chosen beside its list, and leaves the focus there.
            }
            returnFocusID = target.map { entries[$0].id }
            return
        }

        // Back reloads page one. Follow fresh cursors only as far as the old list.
        // A refused child already restored the parent's rows and error in goBack.
        while error == nil, pages < choice.pages, let next = nextOffset, next > 0,
              !entries.contains(where: { $0.id == choice.id }) {
            guard await load(path, offset: next), path.map(\.id) == current else { return }
        }
        let rows = selectable()
        let target = rows.first { entries[$0].id == choice.id }
            ?? rows.min { abs($0 - choice.index) < abs($1 - choice.index) }
        returnFocusID = target.map { entries[$0].id }
    }

    func didFocusEntry(_ id: String) {
        if returnFocusID == id { returnFocusID = nil }
    }

    /// Returns whether nothing else was asked for in the meantime.
    private func load(_ destination: [TVItem], offset: Int) async -> Bool {
        guard let root = destination.first, let parent = destination.last,
              libraries.contains(root), parent.folder else { return false }
        let asked = policy
        let folder = TVClosedFolder(root: root.id, id: parent.id)
        let alreadyClosed = refused[folder] != nil
        let previous = (destination == path ? returnPage : nil)
            ?? (path: path, entries: entries, next: nextOffset, loaded: loaded, missing: hasMissingItems)
        returnPage = previous
        let current = begin("Loading \(parent.title)…")
        let music = root.collection?.lowercased() == "music"
        path = destination
        if offset == 0 {
            entries = []
            hasMissingItems = false
            nextOffset = nil // The rest of a list stays on offer while it loads, and holds the focus.
        }
        loaded = false
        let reply = await send([
            "action": "children", "root": root.id, "parent": parent.id,
            "offset": offset, "music": music,
        ])
        if asked == policy, reply.accessDenied == true, reply.expired != true, let message = reply.error {
            for closed in (reply.closed ?? []) + [folder] { refused[closed] = message }
        }
        guard current == epoch else { return false }
        returnPage = nil
        guard accept(reply, current) else {
            // An overtaken parent request can close this child while it loads.
            guard reply.accessDenied == true || !alreadyClosed, let message = refused[folder] else {
                if offset > 0, user != nil { loaded = previous.loaded }
                return true
            }
            error = message
            return await goBack(to: previous, message: message)
        }
        guard let page = reply.entries else {
            error = "Jellyfin did not return the folder contents."
            if offset > 0 { loaded = previous.loaded }
            return true
        }
        for item in page + [parent] { refused[TVClosedFolder(root: root.id, id: item.id)] = nil }
        var seen = Set(entries.map(\.id))
        entries.append(contentsOf: page.filter { seen.insert($0.id).inserted })
        pages = offset == 0 ? 1 : pages + 1
        hasMissingItems = hasMissingItems || reply.missing != nil
        nextOffset = reply.nextOffset
        loaded = true
        return true
    }

    /// The server refused a folder. Only what the core has closed with it goes. The viewer is again
    /// where they chose it, and the library is asked for again when it is opened.
    private func goBack(to page: Page, message: String) async -> Bool {
        let root = page.path.first?.id ?? ""
        let gone = { (item: TVItem) in self.refused[TVClosedFolder(root: root, id: item.id)] != nil }
        let open = Array(page.path.prefix { !gone($0) })
        if open.count == page.path.count, page.loaded || open.isEmpty {
            path = open
            entries = page.entries.filter { !$0.folder || !gone($0) }
            hasMissingItems = page.missing
            nextOffset = page.next
            loaded = page.loaded
            return true
        }
        path = open
        entries = []
        hasMissingItems = false
        nextOffset = nil
        guard !open.isEmpty else { return true }
        guard await load(open, offset: 0) else { return false }
        // The page above can have an error of its own.
        if user != nil, error == nil { error = message }
        return true
    }

    private func begin(_ message: String) -> Int {
        epoch &+= 1
        error = nil
        status = message
        return epoch
    }

    private func accept(_ reply: TVReply, _ current: Int) -> Bool {
        guard epoch == current else { return false }
        status = nil
        guard let message = reply.error else { return true }
        code = nil
        if reply.expired == true {
            clearAccount()
            do {
                try store.save(nil)
                saved = false
            } catch {
                warning = "Could not remove the expired connection."
            }
        }
        error = message
        return false
    }
}

/// The only fields that can be written to the local connectivity receipt.
/// Never include account, server, library, content or exception text here.
struct TVConnectivity: Codable, Equatable {
    let source: TVGrantSource
    let authenticated: Bool
    let saved: Bool
    let verifiedLAN: Bool
    let libraries: Int
    let entries: Int
    let folderLoaded: Bool
    let busy: Bool
    let failed: Bool
}

extension TVSession {
    var connectivity: TVConnectivity {
        TVConnectivity(source: source, authenticated: user != nil, saved: saved,
                       verifiedLAN: verifiedLAN, libraries: libraries.count, entries: entries.count,
                       folderLoaded: !path.isEmpty && status == nil && error == nil,
                       busy: status != nil, failed: error != nil)
    }
}

extension TVSession {
    func play(_ item: TVItem) {
        guard user != nil, status == nil, presentation == nil, !item.folder,
              item.video != nil, entries.contains(item) else { return }
        present(item)
    }

    /// Replaces the video on screen, if there is one.
    func present(_ item: TVItem, from start: Double = 0, resumes: Bool = false, edition: String? = nil,
                 asked: ContinuousClock.Instant = .now) {
        if let presentation { closeVideo(presentation) }
        opening = TVOpening()
        countsFrom = asked
        countsAnew = false
        place = start
        holds = asleep
        playback = TVPlayback(phase: .loading)
        presentation = TVPresentation(item: item, start: start, resumes: resumes, edition: edition, asked: asked)
    }

    enum OpeningStage { case url, ready, picture }

    /// Keeps the first time of each stage.
    func reached(_ stage: OpeningStage, _ request: TVPresentation) {
        guard presentation?.id == request.id else { return }
        let passed = countsFrom.duration(to: clock()).components
        let time = Int(passed.seconds) * 1000 + Int(passed.attoseconds / 1_000_000_000_000_000)
        switch stage {
        case .url: opening.url = opening.url ?? time
        case .ready: opening.ready = opening.ready ?? time
        case .picture:
            guard opening.picture == nil else { return }
            opening.picture = time
            soundIsOn()
            Task { [send] in
                let times = await send(["action": "tvtimes"]).times
                guard presentation?.id == request.id else { return }
                opening.server = times
                playback.opening = opening
            }
        }
        playback.opening = opening
    }

    /// What the core knows about the subtitles of the video that plays.
    /// Passes the real player playback position (not prefetched video segments) so Range extraction
    /// stays anchored to what the viewer is watching.
    func captions(_ request: TVPresentation, at position: Double? = nil) async -> TVCaptions? {
        guard presentation?.id == request.id else { return nil }
        var body: [String: Any] = ["action": "tvtimes"]
        if let position, position.isFinite, position >= 0 { body["position"] = position }
        let captions = await send(body).captions
        return presentation?.id == request.id ? captions : nil
    }

    /// The viewer chose a track. A text that was refused just now is asked for again at once.
    func askAgainForCaptions(_ request: TVPresentation) async {
        guard presentation?.id == request.id else { return }
        _ = await send(["action": "tvtext"])
    }

    /// The subtitles that the viewer chose for this film. Nil: the settings of the device decide.
    /// They come back with the next stream of it, after sleep or when it is opened again.
    func subtitles(of request: TVPresentation) -> TVSubtitleChoice? { chosenSubtitles[request.item.id] }

    func keepSubtitles(_ choice: TVSubtitleChoice?, of request: TVPresentation) {
        guard presentation?.id == request.id else { return }
        chosenSubtitles[request.item.id] = choice
    }

    /// Called while the video plays. A player that has failed no longer knows its position,
    /// and before the first picture it knows none.
    func rememberPlace(_ request: TVPresentation) {
        guard presentation?.id == request.id, opening.picture != nil,
              let position = transport?.position, position > 0 else { return }
        place = position
        length = transport?.duration ?? length
    }

    /// Tell the core where the video is. Only a device that keeps places has a name for one.
    func keepPlace(playing: Bool, stopped: Bool = false, finished: Bool = false, away: Bool = false) {
        guard let keeper, let length, length > 0, opening.picture != nil else { return }
        var sample: [String: Any] = [
            "action": "observe", "stream": keeper, "position": finished ? length : min(place, length),
            "duration": length, "playing": playing, "stopped": stopped, "finished": finished,
        ]
        if away { sample["away"] = true }
        let earlier = samples
        let copies = !playing || copied.duration(to: clock()) >= .seconds(60)
        if copies { copied = clock() }
        samples = Task { [send, places = device.places] in
            await earlier?.value
            _ = await send(sample)
            if copies { await places?.keep() }
        }
    }

    /// For an Apple TV, whose player asks often: at every change between playing and paused, and
    /// every few seconds while it plays.
    func keepPlaceInTurn(_ request: TVPresentation, playing: Bool) {
        guard device.places != nil, presentation?.id == request.id, keeper != nil, opening.picture != nil else { return }
        guard playing != told.playing || (playing && told.at.duration(to: clock()) >= .seconds(5)) else { return }
        told = (playing, clock())
        keepPlace(playing: playing)
    }

    /// The last place has reached the core. A list that is read before shows the one from before.
    func placeIsKept() async { await samples?.value }

    /// The address of the stream went while the app was suspended. The same video opens again at
    /// its place, and paused if it was.
    func lostStream(_ request: TVPresentation) {
        guard presentation?.id == request.id else { return }
        rememberPlace(request)
        holds = (opening.picture == nil ? transport?.pausedByViewer : transport?.paused) ?? holds
        releaseStream(request)
        opening = TVOpening()
        countsAnew = true
    }

    /// tvOS may suspend the app and close its loopback server at any time from here on. The
    /// stream is given back, and on return the screen opens the video at its place, paused.
    func setAsleep(_ value: Bool) {
        guard value != asleep else { return }
        asleep = value
        if value { afterUpdate = nil }
        // What did not get through before the app left.
        if !value, sharesPlaces == true { Task { [send] in _ = await send(["action": "shareplaces"]) } }
        guard value, let presentation else { return }
        rememberPlace(presentation)
        holds = true
        transport?.setPaused(true)
        releaseStream(presentation)
        opening = TVOpening()
        countsAnew = true
    }

    /// The viewer wants it to play.
    func release() {
        afterUpdate = nil
        holds = false
    }

    /// Recheck the current account's library policy before opening an item that may
    /// never be on Home. Start paused until the engine confirms the actual file.
    func restoreUpdate(item: String, position: Double, tracks: TVKeptTracks? = nil, wanted: () -> Bool,
                       active: () -> Bool = { true }, sameAccount: () -> Bool = { true },
                       playOn: @escaping (String, Double, Double) -> Bool) async {
        let initialSignOuts = signOuts
        func eligible() -> Bool {
            !viewerChose && !Task.isCancelled && wanted() && signOuts == initialSignOuts &&
                !privateSession && presentation == nil && opens == 0 && (user == nil || sameAccount())
        }
        var first = true
        while eligible() {
            if !first {
                do { try await Task.sleep(for: retryPause) } catch { return }
                guard eligible() else { return }
            }
            first = false
            guard active(), !asleep, status == nil else { continue }
            if user == nil {
                // Only reconnect an existing saved grant. Never begin pairing or
                // replace a sign-in the viewer started while the app was opening.
                guard saved else { continue }
                await retry()
                guard eligible(), active(), !asleep, user != nil, status == nil else { continue }
            }
            let policy = policies
            let reply = await send(["action": "tvrestore", "id": item])
            guard eligible() else { return }
            guard policies == policy else { continue }
            guard reply.expired != true, reply.policyRefusal != true, reply.accessDenied != true else { return }
            guard active(), !asleep, user != nil, status == nil, reply.error == nil else { continue }
            guard let row = reply.items?.first, row.id == item else { return }
            if let tracks { keep(tracks, of: row.item) }
            present(row.item, from: position)
            holds = true
            afterUpdate = playOn
            return
        }
    }

    func checkUpdateAtPicture(_ request: TVPresentation) {
        guard let decision = afterUpdate, presentation?.id == request.id else { return }
        afterUpdate = nil
        guard holds, !asleep, !privateSession, let transport, let duration = transport.duration,
              let fileRevision, decision(fileRevision, transport.position, duration) else { return }
        release()
        transport.setPaused(false)
    }

    /// The Siri Remote's button while a video opens paused. Once there is a picture, the
    /// player answers it.
    func playPressed() {
        guard holds, !asleep, opening.picture == nil else { return }
        release()
        transport?.setPaused(false)
    }

    enum FailureAnswer { case ignore, encode, earlierSound, tell }

    /// A copied stream that shows nothing is asked for once more, encoded. What the old
    /// player still reports after the app has left the screen means nothing. A sound that does
    /// not open gives way to the one before it.
    func answer(_ stage: TVPlayback.FailureStage, _ request: TVPresentation, safe: Bool) -> FailureAnswer {
        guard presentation?.id == request.id, !asleep else { return .ignore }
        guard opening.picture == nil, stage != .audioSession else { return .tell }
        if opening.copied, !safe { return .encode }
        return takeBackSound(request) ? .earlierSound : .tell
    }

    /// Moves the player. The place is kept even if the video fails before it gets there.
    func seek(_ transport: TVTransport, to seconds: Double) {
        place = seconds
        transport.seek(to: seconds)
    }

    /// `nil` when the player of `request` is gone.
    func attach(_ transport: TVTransport?, for request: TVPresentation) {
        guard presentation?.id == request.id else { return }
        self.transport = transport
        transport?.setPaused(holds)
        onPlaybackChange?()
    }

    /// `safe` asks for the encoded stream after a copied one has failed. `current` turns false when
    /// the screen has begun another attempt.
    func stream(_ request: TVPresentation, safe: Bool = false, current: () -> Bool = { true }) async -> URL? {
        let begun = clock()
        await stopping?.value
        guard presentation?.id == request.id, !Task.isCancelled, !asleep, streamOwner == nil, current(),
              let video = request.item.video else { return nil }
        streamOwner = request.id
        if countsAnew { (countsFrom, countsAnew) = (begun, false) }
        opening = TVOpening(retried: safe)
        playback = TVPlayback(phase: .loading, opening: opening)
        var play: [String: Any] = [
            "action": "tvplay", "id": video.id, "start": place, "hdr": showsHDR(), "safe": safe,
        ]
        if case .picture(let index) = subtitles(of: request) { play["picture"] = index }
        let sound = chosenSounds[request.item.id]
        if let sound { play["audio"] = sound }
        if device.own != nil {
            play["iphone"] = true
            play["resume"] = request.resumes && !resumed
        } else if request.resumes, !resumed {
            // The list can be old. The core asks the server, and takes the last place it knows.
            var listed: [String: Any] = ["position": place]
            listed["edition"] = request.edition
            play["phoneResume"] = listed
        }
        await samples?.value
        // The network can take a while to return after sleep.
        streamRefusal = nil
        // A sound that does not open has another one to give way to, at once.
        let patient = holds && soundChange?.wanted == nil
        let deadline = ContinuousClock.now + retryLimit
        var reply = await send(play)
        while patient, reply.error != nil, reply.expired != true, reply.accessDenied != true,
              reply.policyRefusal != true, .now + retryPause < deadline {
            do { try await Task.sleep(for: retryPause) } catch { return nil }
            guard presentation?.id == request.id, streamOwner == request.id, !asleep, current() else { return nil }
            reply = await send(play)
        }
        guard presentation?.id == request.id, !asleep, !Task.isCancelled, current() else { return nil }
        if reply.expired == true || reply.accessDenied == true {
            reportFailure(request, at: .openStream)
            closeVideo(request, phase: .failed)
            _ = accept(reply, epoch)
            return nil
        }
        guard reply.error == nil, let url = TVStream.manifest(reply.stream) else {
            if reply.policyRefusal == true { streamRefusal = reply.error }
            reportFailure(request, at: .openStream)
            return nil
        }
        fileRevision = reply.fileRevision
        opening.copied = reply.copied == true
        if let start = reply.start { place = start }
        resumed = true
        tracks = reply.tracks
        if let sound, let tracks, tracks.audioOn != sound {
            // Another file plays than the one it was chosen in.
            chosenSounds[request.item.id] = nil
            soundChange?.wanted = nil
            trackProblem = Self.soundIsGone
        }
        keeper = device.own != nil || device.places != nil ? reply.place : nil
        if device.own != nil {
            lacks = TVLacks(captions: reply.captions, sounds: (reply.sounds ?? 0) > 1)
        }
        reached(.url, request)
        return url
    }

    func report(_ request: TVPresentation, phase: TVPlayback.Phase, seconds: Double, hasVideo: Bool) {
        guard presentation?.id == request.id else { return }
        playback = TVPlayback(phase: phase, playedSeconds: seconds, hasVideo: hasVideo, opening: opening)
    }

    func reportFailure(_ request: TVPresentation, at stage: TVPlayback.FailureStage,
                       error: Error? = nil, streamCode: Int? = nil) {
        guard presentation?.id == request.id else { return }
        // The viewer is told, and has to ask for another attempt. A copy that fails is not told.
        countsAnew = true
        let cause = error as NSError?
        let underlying = cause?.userInfo[NSUnderlyingErrorKey] as? NSError
        playback = TVPlayback(phase: .failed, playedSeconds: playback.playedSeconds,
                              hasVideo: playback.hasVideo, failureStage: stage,
                              errorCode: cause?.code, underlyingCode: underlying?.code,
                              streamCode: streamCode, opening: opening)
    }

    /// `closed`: the viewer is done with the film. Otherwise it opens again, as after a sleep or with another sound.
    func releaseStream(_ request: TVPresentation, finished: Bool = false, closed: Bool = false) {
        guard presentation?.id == request.id, streamOwner == request.id else { return }
        streamOwner = nil
        keepPlace(playing: false, stopped: true, finished: finished, away: !closed)
        keeper = nil
        length = nil
        let previous = stopping
        let last = samples
        stopping = Task { [send] in
            await previous?.value
            await last?.value
            _ = await send(["action": "tvstop"])
        }
    }

    /// The last place and the end of the stream have reached the core, and the server has heard of the
    /// end too. For an app that is about to sleep. A server that does not answer is given three
    /// seconds, and nothing else waits for it.
    func settled() async {
        await samples?.value
        await stopping?.value
        for _ in 0..<60 {
            guard await send(["action": "tvtimes"]).ending == true else { return }
            try? await Task.sleep(for: .milliseconds(50))
        }
    }

    func closeVideo(_ request: TVPresentation, phase: TVPlayback.Phase = .stopped) {
        guard presentation?.id == request.id else { return }
        releaseStream(request, finished: phase == .ended, closed: true)
        if playback.phase != .failed { playback.phase = phase }
        presentation = nil
    }
}

// The tracks of the open film, for the menu on the screen and for a phone.
extension TVSession {
    static let soundIsGone = "This audio track is no longer there."
    static let soundFailed = "The audio track did not open. The one from before plays on."

    /// The choice of the viewer by the id of the track. An id of another film is not in the lists.
    func choose(track id: String) -> Bool {
        guard let presentation, !asleep, playback.phase != .failed, let tracks else { return false }
        if let at = tracks.subtitles.firstIndex(where: { $0.id == id }) {
            let choice = at == 0 ? TVSubtitleChoice.off : .track(tracks.subtitles[at].name)
            keepSubtitles(choice, of: presentation)
            showSubtitles?(choice)
            return true
        }
        guard tracks.audio.contains(where: { $0.id == id }) else { return false }
        trackProblem = nil
        // The stream of a change that runs is not the one that `tracks` is about.
        guard id != (soundChange == nil ? tracks.audioOn : soundChange?.wanted) else { return true }
        let item = presentation.item.id
        soundChange = SoundChange(before: soundChange == nil ? chosenSounds[item] : soundChange?.before,
                                  length: soundChange?.length ?? transport?.duration, wanted: id)
        chosenSounds[item] = id
        onPlaybackChange?()
        openAnew?()
        return true
    }

    /// Whether there is a sound to go back to. The next stream has it.
    func takeBackSound(_ request: TVPresentation) -> Bool {
        guard presentation?.id == request.id, let change = soundChange, change.wanted != nil else { return false }
        chosenSounds[request.item.id] = change.before
        soundChange?.wanted = nil
        trackProblem = Self.soundFailed
        onPlaybackChange?()
        return true
    }

    /// For an update, which ends the app in the middle of a film. Not in a private session.
    func keptTracks(of request: TVPresentation) -> TVKeptTracks? {
        guard !privateSession else { return nil }
        var kept = TVKeptTracks(sound: chosenSounds[request.item.id])
        switch chosenSubtitles[request.item.id] {
        case .off: kept.subtitles = ""
        case .track(let name): kept.subtitles = name
        case .picture, nil: break
        }
        return kept == TVKeptTracks() ? nil : kept
    }

    private func keep(_ tracks: TVKeptTracks, of item: TVItem) {
        chosenSounds[item.id] = tracks.sound
        chosenSubtitles[item.id] = tracks.subtitles.map { $0.isEmpty ? .off : .track($0) }
    }

    private func soundIsOn() {
        soundChange = nil
        guard let problem = trackProblem else { return }
        // Only now is there somebody to read it.
        Task { [problemTime, opens] in
            try? await Task.sleep(for: problemTime)
            guard trackProblem == problem, opens == self.opens else { return }
            trackProblem = nil
            onPlaybackChange?()
        }
    }

    /// The player says what it has on.
    func shows(_ subtitles: TVSubtitlesOn, _ request: TVPresentation) {
        guard presentation?.id == request.id, subtitlesOn != subtitles else { return }
        subtitlesOn = subtitles
    }
}
