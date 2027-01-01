import AVFoundation
import SwiftUI

private extension Color {
    init(_ role: PaletteRole) {
        let value = role.srgb.dark
        self.init(.sRGB, red: Double(value >> 16) / 255,
                  green: Double(value >> 8 & 255) / 255, blue: Double(value & 255) / 255)
    }
}

@main
@MainActor
struct OKPlayerTV: App {
    @State private var session: TVSession
    @State private var household: TVHousehold
    @State private var confirmingSignOut = false
    @State private var confirmingSharing = false
    @State private var libraries = false
    @FocusState private var libraryButtonFocused: Bool
    @State private var waitingForFirstCard = false
    @State private var videoDismissals = 0
    @State private var updates = TVUpdateController()
    @State private var showingRemote = false
    @State private var remote = TVRemoteModel()
    @Environment(\.scenePhase) private var phase
    private let connection: TVConnection

    init() {
        let connection = TVConnection(keepsPlaces: true)
        self.connection = connection
        let config = Bundle.main.url(forResource: "Server", withExtension: "plist")
            .flatMap { try? Data(contentsOf: $0) }
            .flatMap { try? PropertyListDecoder().decode([String: String].self, from: $0) }
        let users = TVUsers(items: TVKeychainItems(service: "com.befeast.okplayer.tv.jellyfin"), isShared: true, handedOver: TVEnrollment().take)
        let session = TVSession(store: users, address: config?["Server"] ?? "",
                                               device: TVDevice(places: Self.places(), opensHome: true), recordPlayback: TVReceipt.record,
                                               send: connection.send)
        _session = State(initialValue: session)
        _household = State(initialValue: TVHousehold(session: session))
    }

    private static func places() -> TVPlaces {
        let root = URL.cachesDirectory.appending(path: "Places", directoryHint: .isDirectory)
        #if OKP_UPDATE_TEST && targetEnvironment(simulator)
        if let name = ProcessInfo.processInfo.environment["OKP_UPDATE_SUITE"], let defaults = UserDefaults(suiteName: name) {
            return TVPlaces(directory: root.appendingPathComponent(name), copy: TVDefaultsPlaceCopy(defaults: defaults))
        }
        #endif
        return TVPlaces(directory: root, copy: TVDefaultsPlaceCopy())
    }

    var body: some Scene {
        WindowGroup {
            VStack(spacing: 34) {
                header.focusSection().zIndex(1)
                if let warning = session.warning {
                    Text(warning).font(.caption).foregroundStyle(Color(.warning)).zIndex(1)
                }
                if showingRemote {
                    TVRemoteScreen(model: remote) { showingRemote = false }
                } else if session.user != nil {
                    if session.libraries.isEmpty {
                        if let status = session.status {
                            ProgressView(status)
                        } else {
                            Text(session.error ?? "No visible libraries for this account.")
                            Button("Try Again") { session.cancelUpdateRestore(); Task { await session.refresh() } }.systemLabel()
                        }
                        Spacer()
                    } else {
                        TVHome(session: session, connection: connection, libraries: $libraries,
                               videoDismissals: videoDismissals,
                               mayFocusFirstCard: { waitingForFirstCard && libraryButtonFocused }) {
                            libraryButtonFocused = true
                        }
                            .id(session.policies)
                    }
                } else {
                    SignInScreen(session: session)
                }
            }
            .padding(.horizontal, 70)
            .padding(.vertical, 38)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .foregroundStyle(Color(.text))
            .background(Color(.canvas).ignoresSafeArea())
            .preferredColorScheme(.dark)
            .pairingCode(remote)
            .onChange(of: session.user) { _, user in
                libraries = false
                waitingForFirstCard = user != nil
                libraryButtonFocused = user != nil
            }
            .onChange(of: session.libraries.isEmpty) { _, empty in
                if empty && session.user != nil && !showingRemote && !libraries {
                    waitingForFirstCard = true
                    libraryButtonFocused = true
                }
            }
            .onChange(of: libraryButtonFocused) { _, focused in
                if !focused { waitingForFirstCard = false }
            }
            .task {
                session.showsHDR = { AVPlayer.eligibleForHDRPlayback }
                remote.connect(session, household: household, connection: connection)
                defer { updates.start(session, household: household) }
                #if targetEnvironment(simulator)
                if let server = UserDefaults.standard.string(forKey: "OKPTestServer") {
                    session.address = server
                    session.allowHTTP = true
                    await session.pair()
                    return
                }
                #endif
                await session.start()
            }
            .onChange(of: phase) { _, phase in
                if phase != .active { updates.resignActive() }
                session.setAsleep(phase == .background)
                if phase == .background { TVLastErrand.run { [session] in await session.settled() } }
                remote.setAsleep(phase == .background)
            }
            // A question left open would keep the video off the screen.
            .onChange(of: session.opens) { (confirmingSignOut, confirmingSharing) = (false, false) }
            .onChange(of: session.user) { confirmingSharing = false }
            .onChange(of: session.connectivity, initial: true) { _, snapshot in
                TVReceipt.record(snapshot, playback: session.playback)
            }
            // One cover for all videos: one that replaces another swaps inside it.
            .fullScreenCover(isPresented: Binding(get: { session.presentation != nil }, set: { shown in
                if !shown, let current = session.presentation { session.closeVideo(current) }
            }), onDismiss: { videoDismissals += 1 }) {
                if let request = session.presentation {
                    TVVideoScreen(session: session, request: request)
                        .id(request.id)
                        .pairingCode(remote)
                }
            }
            .alert("Share playback progress with Jellyfin?", isPresented: $confirmingSharing) {
                // The focus begins on the default button. Who presses twice by habit has agreed to nothing.
                Button("Cancel", role: .cancel) {}.keyboardShortcut(.defaultAction)
                Button("Allow") { Task { await session.setSharesPlaces(true) } }
            } message: {
                Text("When \(session.user ?? "this user") pauses or stops a film, OK Player sends the position and watched status to this Jellyfin profile, so that it goes on there on other devices. Films with several versions and short replays are excluded.")
            }
            .alert("Sign out \(session.user ?? "") on this Apple TV?", isPresented: $confirmingSignOut) {
                Button("Cancel", role: .cancel) {}
                Button("Sign Out", role: .destructive) {
                    change {
                        await session.signOut()
                        // The household goes on with its own user.
                        if let next = session.users?.primary { await session.use(next.id) }
                    }
                }
            } message: {
                Text((session.users?.list.count ?? 0) > 1 ? "Their sign-in and their places in films go from this Apple TV. The other users stay."
                     : "This removes the saved account from this Apple TV.")
            }
        }
    }

    /// Somebody else watches from now on. Home begins anew with their libraries.
    private func change(_ work: @escaping () async -> Void) {
        session.cancelUpdateRestore()
        household.viewerChose()
        libraries = false
        Task { await work() }
    }

    private var header: some View {
        HStack(spacing: 24) {
            Image("PlayerMark").resizable().frame(width: 105, height: 63)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 13))
                .accessibilityHidden(true)
            Text("OK Player").font(.headline)
            if !showingRemote, session.user != nil {
                Button(libraries ? "Home" : "Libraries") {
                    waitingForFirstCard = false
                    session.cancelUpdateRestore()
                    libraries.toggle()
                }
                    .systemLabel().focused($libraryButtonFocused)
            }
            Spacer()
            // The page has its own way out, and its switch must get the focus.
            if !showingRemote { Button("Phone Remote") { session.cancelUpdateRestore(); showingRemote = true }.systemLabel() }
            if !showingRemote, let user = session.user {
                Menu {
                    if let users = session.users {
                        Section("Jellyfin user") {
                            ForEach(users.list) { other in
                                Button { change { await session.use(other.id) } } label: {
                                    if other.id == users.current?.id { Label(other.name, systemImage: "checkmark") } else { Text(other.name) }
                                }
                            }
                            Button("Add User", systemImage: "person.badge.plus") { change { await session.addUser() } }
                            if let current = users.current, current.id != users.primaryID {
                                Button("Always Start with \(current.name)", systemImage: "house") { try? users.startWith(current.id) }
                            }
                        }
                    }
                    if let shares = session.sharesPlaces {
                        Toggle("Sync playback progress", isOn: Binding(get: { shares }, set: { on in
                            session.cancelUpdateRestore()
                            if on { confirmingSharing = true } else { Task { await session.setSharesPlaces(false) } }
                        }))
                        .disabled(session.status != nil)
                    }
                    Button("Refresh") { session.cancelUpdateRestore(); Task { await session.refresh() } }
                        .disabled(session.status != nil)
                    Button("Sign Out", role: .destructive) { session.cancelUpdateRestore(); confirmingSignOut = true }
                } label: {
                    Label(user, systemImage: "person.crop.circle").lineLimit(1)
                }.systemLabel()
            }
        }
    }
}

extension View {
    /// A plain control turns light in focus and its label dark, but not a label that has the
    /// colour of the page. The rows and libraries keep that one.
    func systemLabel() -> some View { foregroundStyle(Color.primary) }
}

private struct SignInScreen: View {
    @Bindable var session: TVSession
    private var users: TVUsers? { session.users }

    var body: some View {
        VStack(spacing: 34) {
            if let code = session.code {
                Text("Quick Connect").font(.title)
                Text(code).font(.system(size: 110, weight: .semibold, design: .monospaced))
                    .tracking(16).foregroundStyle(Color(.focus))
                Text("In Jellyfin, open your profile and enter this code under Quick Connect.")
                Button("Cancel") { Task { await session.signOut() } }.systemLabel()
            } else if let status = session.status {
                ProgressView()
                Text(status).font(.title3)
            } else {
                Text(users?.isAdding == true ? "Add a Jellyfin user" : "Connect to Jellyfin").font(.title)
                if let message = session.error {
                    Text(message).foregroundStyle(Color(.warning))
                        .multilineTextAlignment(.center)
                }
                if let users, !users.isAdding {
                    // One of them cannot be opened now, or has signed out.
                    ForEach(users.list.filter { $0.id != users.current?.id }) { user in
                        Button(user.name, systemImage: "person.crop.circle") {
                            session.cancelUpdateRestore()
                            Task { await session.use(user.id) }
                        }.systemLabel()
                    }
                }
                if session.saved || (session.error != nil && users?.isAdding != true) {
                    Button("Try Again") { session.cancelUpdateRestore(); Task { await session.retry() } }.systemLabel()
                }
                if session.saved {
                    Button("Forget This Account") { Task { await session.signOut() } }.systemLabel()
                } else {
                    TextField("Server address", text: Binding(get: { session.address }, set: { value in
                        session.cancelUpdateRestore()
                        session.address = value
                    }))
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .systemLabel()
                    if session.address.lowercased().hasPrefix("http://") {
                        Toggle("Allow unencrypted Quick Connect on this LAN for this session",
                               isOn: $session.allowHTTP)
                            .systemLabel()
                    }
                    Button("Quick Connect") { session.cancelUpdateRestore(); Task { await session.pair() } }
                        .disabled(session.address.isEmpty)
                        .systemLabel()
                    if users?.isAdding == true {
                        Button("Cancel") { Task { await session.cancelAdding() } }.systemLabel()
                            .accessibilityIdentifier("cancel-adding")
                    }
                }
            }
        }
        .frame(maxWidth: 1160, maxHeight: .infinity)
    }
}

struct LibraryScreen: View {
    let artwork: TVArtwork
    let inspect: (TVCard) -> Void
    let playNow: (TVCard) -> Void
    let inspecting: Bool
    let videoDismissals: Int
    @Binding var libraries: Bool
    let session: TVSession
    private enum Spot: Hashable {
        case row(String), library(String), back, more, loading
    }
    @FocusState private var focus: Spot?
    @Namespace private var gridScope
    /// Where a choice leaves the focus until its page has loaded. It is only moved on from there:
    /// once the viewer has gone elsewhere meanwhile, it is theirs.
    @State private var left: Spot?
    /// Whether it got there. A quick answer comes first.
    @State private var arrived = false
    /// The row that gets the focus. A distant one exists only after the list has scrolled to it.
    @State private var target: String?
    @State private var beforeMore: String?

    var body: some View {
        HStack(alignment: .top, spacing: 52) {
            if !episodes {
                VStack(alignment: .leading, spacing: 22) {
                    Text("Libraries · \(session.libraries.count)").font(.headline)
                    ScrollViewReader { proxy in
                        ScrollView {
                            LazyVStack(spacing: 20) {
                                ForEach(session.libraries) { library in
                                    Button {
                                        open([library], from: .library(library.id))
                                    } label: {
                                        HStack {
                                            Image(systemName: symbol(library))
                                                .frame(width: 46)
                                            Text(library.title).lineLimit(1)
                                            Spacer()
                                            if library.id == session.path.first?.id {
                                                Image(systemName: "checkmark")
                                            }
                                        }
                                        .font(.callout)
                                        .padding(.horizontal, 16)
                                        .frame(maxWidth: .infinity, minHeight: 72)
                                        .background(Color(library.id == session.path.first?.id ? .accent : .surfaceRaised))
                                    }
                                    .buttonStyle(.card)
                                    .focused($focus, equals: .library(library.id))
                                    .id(library.id)
                                }
                            }
                            .padding(.horizontal, 30).padding(.vertical, 24)
                        }
                        // Left needs a live button even when the user scrolled the
                        // current library off screen before opening a folder.
                        .onChange(of: session.status != nil, initial: true) { _, loading in
                            guard loading, left == .loading, let root = session.path.first else { return }
                            proxy.scrollTo(root.id)
                        }
                    }
                }
                .frame(width: 511)
                .focusSection()
            }
            VStack(alignment: .leading, spacing: 18) {
                HStack {
                    if session.path.count > 1 {
                        Button("Back") { back() }
                            .systemLabel()
                            .focused($focus, equals: .back)
                    }
                    Text(session.path.last?.title ?? "Jellyfin").font(.title2).lineLimit(1)
                    Spacer()
                }
                if loadsMore {
                    // Told beside the button.
                } else if let error = session.error {
                    Text(error).foregroundStyle(Color(.warning))
                    Button("Try Again") { session.cancelUpdateRestore(); Task { await session.refresh() } }.systemLabel()
                } else if let status = session.status {
                    HStack { ProgressView(); Text(status) }
                        // The rows are gone, and the focus would jump to the libraries.
                        .focusable(left == .loading)
                        .focused($focus, equals: .loading)
                        .onMoveCommand { direction in
                            // While the grid is empty there may be no library
                            // aligned with the loading indicator.
                            if direction == .left, let root = session.path.first {
                                arrived = true
                                focus = .library(root.id)
                            } else if direction == .up, session.path.count > 1 {
                                focus = .back
                            }
                        }
                        .onChange(of: left, initial: true) { _, left in
                            if left == .loading { focus = .loading }
                        }
                } else if session.entries.isEmpty {
                    Text(session.libraries.isEmpty ? "No visible libraries for this account." :
                            (session.nextOffset == nil ? "No visible items here." : "No visible items on this page."))
                }
                if episodes, let activeEpisode {
                    VStack(alignment: .leading, spacing: 12) {
                        Text(activeEpisode.video?.series ?? "").font(.title2)
                        Text(activeEpisode.title).font(.system(size: 60, weight: .bold)).lineLimit(1)
                        Text(card(activeEpisode).subtitle ?? "").font(.headline)
                    }
                    .shadow(color: .black, radius: 6)
                    .frame(maxWidth: .infinity, minHeight: 190, alignment: .leading)
                }
                contents
                if session.hasMissingItems {
                    Text("Some items could not be checked. Reopen this library to try again.")
                        .font(.caption).foregroundStyle(Color(.warning))
                } else if session.entries.contains(where: { $0.video != nil }) {
                    Label("Select for details   ·   Play/Pause to watch", systemImage: "play.circle")
                        .font(.caption).foregroundStyle(Color(.textMuted))
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background {
            if episodes, let activeEpisode {
                TVPicture(artwork: artwork, id: activeEpisode.id, wide: true)
                    .overlay(LinearGradient(colors: [.black.opacity(0.82), .black.opacity(0.22)],
                                            startPoint: .leading, endPoint: .trailing))
                    .tvBackdrop()
            }
        }
        .task {
            if session.path.isEmpty, let first = session.libraries.first {
                await session.open([first])
            }
        }
        .focusScope(gridScope)
        .modifier(FolderExit(enabled: !inspecting && session.presentation == nil) {
            if session.path.count > 1 { back() } else { libraries = false }
        })
        .onChange(of: session.path.last?.id) { _, folder in
            episodeArtwork.update(folder: folder, episodeIndex: nil)
        }
        .onChange(of: focus) { old, focus in
            if case let .row(id) = focus, episodes {
                episodeArtwork.update(folder: session.path.last?.id,
                                      episodeIndex: session.entries.firstIndex { $0.id == id })
            }
            if focus == .more, case let .row(id) = old { beforeMore = id }
            if focus == left { arrived = true }
        }
        .onChange(of: session.status) { _, status in
            // Nothing to select in the folder, or it did not open.
            if status == nil, left == .loading, mayMoveFocus, session.path.count > 1,
               !session.entries.contains(where: { $0.folder || $0.video != nil }) {
                focus = .back
            }
        }
    }

    @State private var lastPlayed: String?

    private var contents: some View {
        ScrollViewReader { proxy in
            rows
                .onChange(of: videoDismissals) { _, _ in
                    restoreCard(using: proxy)
                }
                .onChange(of: inspecting) { _, visible in
                    if !visible { restoreCard(using: proxy) }
                }
                .onChange(of: session.returnFocusID, initial: true) { _, id in
                    guard let id else { return }
                    session.didFocusEntry(id)
                    guard mayMoveFocus else { return }
                    target = id
                    scrollToEntry(id, using: proxy)
                }
        }
        .id(session.path.last?.id)
        .focusSection()
    }

    // The cover owns focus until onDismiss. Scroll first so even a distant
    // card can consume the same target as folder Back.
    private func restoreCard(using proxy: ScrollViewProxy) {
        guard !inspecting, session.presentation == nil, let id = lastPlayed,
              session.entries.contains(where: { $0.id == id }) else { return }
        target = id
        scrollToEntry(id, using: proxy)
    }

    @State private var episodeArtwork = TVEpisodeArtwork()

    private func scrollToEntry(_ id: String, using proxy: ScrollViewProxy) {
        if episodes, let index = session.entries.firstIndex(where: { $0.id == id }) {
            proxy.scrollTo(index / TVEpisodeArtwork.columns, anchor: .center)
        } else {
            proxy.scrollTo(id, anchor: .center)
        }
    }

    // Make each row a single scroll destination and a full-width focus section.
    // Keep every focus target alive, but load artwork only around the active row.
    private var episodeRows: some View {
        let items = session.entries
        let columns = TVEpisodeArtwork.columns
        let count = (items.count + columns - 1) / columns
        return VStack(spacing: 32) {
            ForEach(0..<count, id: \.self) { row in
                let start = row * columns
                let end = min(start + columns, items.count)
                HStack(spacing: 32) {
                    ForEach(items[start..<end]) { item in
                        entryButton(item, height: 272, showArtwork: episodeArtwork.includes(row))
                            .frame(maxWidth: .infinity)
                    }
                    ForEach(0..<(start + columns - end), id: \.self) { _ in
                        Color.clear.frame(maxWidth: .infinity, maxHeight: 1)
                            .accessibilityHidden(true)
                    }
                }
                .focusSection()
                .id(row)
            }
        }
    }

    private func entryButton(_ item: TVItem, height: CGFloat, showArtwork: Bool = true) -> some View {
        Button {
            if item.folder {
                open(session.path + [item], from: .loading)
            } else {
                lastPlayed = item.id
                inspect(card(item))
            }
        } label: {
            VStack(alignment: .leading, spacing: 8) {
                ZStack {
                    Color(.surfaceRaised)
                    Image(systemName: symbol(item)).font(.title)
                    if showArtwork {
                        TVPicture(artwork: artwork, id: item.id,
                                  fallbackID: item.kind == "Season" ? session.path.last?.id : nil,
                                  tag: item.kind == "BoxSet" ? item.artworkTag : nil)
                    }
                }
                .frame(height: height)
                .clipShape(RoundedRectangle(cornerRadius: 14))
                Text(item.title).font(.callout).lineLimit(1)
                if let subtitle = card(item).subtitle {
                    Text(subtitle).font(.caption).lineLimit(1).foregroundStyle(Color(.textMuted))
                }
            }
            .padding(10).background(Color(.surface))
        }
        .buttonStyle(.card)
        .disabled(!item.folder && item.video == nil)
        .focused($focus, equals: .row(item.id))
        .prefersDefaultFocus(lastPlayed == item.id, in: gridScope)
        .accessibilityLabel(item.title)
        .onPlayPauseCommand {
            if item.video != nil {
                lastPlayed = item.id
                playNow(card(item))
            }
        }
        .onChange(of: target, initial: true) { _, id in
            guard id == item.id else { return }
            focus = .row(item.id)
            target = nil
        }
    }

    private var rows: some View {
        ScrollView {
            VStack(spacing: 24) {
                if episodes {
                    episodeRows
                } else {
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 32), count: 4),
                              alignment: .leading, spacing: 32) {
                        ForEach(session.entries) { item in
                            entryButton(item, height: 354)
                        }
                    }
                }
                if let offset = session.nextOffset {
                    // Above the list this would push the button off the screen, and the focus with it.
                    HStack(spacing: 28) {
                        Button("Load More") { open(session.path, offset: offset, from: .more) }
                            .systemLabel()
                            .focused($focus, equals: .more)
                            .onMoveCommand { direction in
                                guard direction == .up, let beforeMore,
                                      session.entries.contains(where: { $0.id == beforeMore }) else { return }
                                focus = .row(beforeMore)
                            }
                        if loadsMore {
                            if let error = session.error {
                                Text(error).font(.callout).foregroundStyle(Color(.warning))
                            } else if let status = session.status {
                                ProgressView()
                                Text(status)
                            }
                        }
                    }
                    // Each column needs a focus target directly below it.
                    .frame(maxWidth: .infinity, minHeight: 88)
                    .focusSection()
                }
            }
            .padding(18)
        }
    }

    private var activeEpisode: TVItem? {
        if case let .row(id) = focus, let item = session.entries.first(where: { $0.id == id }) { return item }
        if let lastPlayed, let item = session.entries.first(where: { $0.id == lastPlayed }) { return item }
        return session.entries.first { $0.kind == "Episode" }
    }

    private var episodes: Bool {
        !session.entries.isEmpty && session.entries.allSatisfy { !$0.folder && $0.kind == "Episode" }
    }

    private func card(_ item: TVItem) -> TVCard {
        var caption = item.video?.year.map { String($0) }
        if let video = item.video, let series = video.series { caption = episodeLabel(series, video) }
        return TVCard(id: item.id, title: item.title, subtitle: caption)
    }

    private func episodeLabel(_ series: String, _ video: TVVideo) -> String {
        guard let season = video.season, let episode = video.episode else { return series }
        return "\(series) · S\(season) E\(episode)"
    }

    /// The last choice was Load More, and the button is there.
    private var loadsMore: Bool { left == .more && session.nextOffset != nil }

    private var mayMoveFocus: Bool { left != nil && (focus == left || !arrived) }

    private func open(_ path: [TVItem], offset: Int = 0, from spot: Spot) {
        session.cancelUpdateRestore()
        lastPlayed = nil
        if spot != .more { beforeMore = nil }
        left = spot
        arrived = focus == spot
        target = nil
        Task { await session.open(path, offset: offset) }
    }

    private func back() { open(Array(session.path.dropLast()), from: .loading) }

    private func symbol(_ item: TVItem) -> String {
        switch (item.collection ?? item.kind).lowercased() {
        case "movies", "movie": "film"
        case "tvshows", "series", "episode": "tv"
        case "music", "audio", "musicalbum": "music.note"
        case "photos", "photo": "photo"
        default: item.folder ? "folder" : "play.rectangle"
        }
    }
}

private struct FolderExit: ViewModifier {
    let enabled: Bool
    let back: () -> Void

    func body(content: Content) -> some View {
        // Switching view branches here discards the grid while details or video owns Menu.
        content.onExitCommand(perform: enabled ? back : nil)
    }
}
