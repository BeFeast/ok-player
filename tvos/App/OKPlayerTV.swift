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
    @State private var confirmingSignOut = false
    @State private var showingRemote = false
    @State private var showingReplayLibrary = false
    @State private var remote = TVRemoteModel()
    @Environment(\.scenePhase) private var phase
    private let connection: TVConnection

    init() {
        let connection = TVConnection()
        self.connection = connection
        let config = Bundle.main.url(forResource: "Server", withExtension: "plist")
            .flatMap { try? Data(contentsOf: $0) }
            .flatMap { try? PropertyListDecoder().decode([String: String].self, from: $0) }
        _session = State(initialValue: TVSession(store: AccountStore(), address: config?["Server"] ?? "",
                                               recordPlayback: TVReceipt.record,
                                               send: connection.send))
    }

    @State private var replayEnabled = false

    private var replayAccount: String? {
        session.user.map { TVReplayAccount.key(address: session.address, user: $0) }
    }

    var body: some Scene {
        WindowGroup {
            Group {
                if showingReplayLibrary, let account = replayAccount {
                    TVReplayLibrary(account: account) {
                        showingReplayLibrary = false
                        replayEnabled = TVReplayLibrary.enable(for: account)
                    }
                } else {
                    VStack(spacing: 34) {
                        header
                        if let warning = session.warning {
                            Text(warning).font(.caption).foregroundStyle(Color(.warning))
                        }
                        if showingRemote {
                            TVRemoteScreen(model: remote) { showingRemote = false }
                        } else if session.user != nil {
                            LibraryScreen(session: session)
                        } else {
                            SignInScreen(session: session)
                        }
                    }
                    .padding(.horizontal, 70)
                    .padding(.vertical, 38)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .foregroundStyle(Color(.text))
            .background(Color(.canvas).ignoresSafeArea())
            .preferredColorScheme(.dark)
            .pairingCode(remote)
            .task {
                session.showsHDR = { AVPlayer.eligibleForHDRPlayback }
                remote.connect(session, connection: connection)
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
            .task(id: replayAccount) {
                replayEnabled = replayAccount.map { TVReplayLibrary.enable(for: $0) } ?? false
            }
            .onChange(of: phase) { _, phase in
                session.setAsleep(phase == .background)
                remote.setAsleep(phase == .background)
            }
            // A question left open would keep the video off the screen.
            .onChange(of: session.opens) {
                confirmingSignOut = false
                if session.presentation != nil { showingReplayLibrary = false }
            }
            .onChange(of: session.connectivity, initial: true) { _, snapshot in
                TVReceipt.record(snapshot, playback: session.playback)
            }
            // One cover for all videos: one that replaces another swaps inside it.
            .fullScreenCover(isPresented: Binding(get: { session.presentation != nil }, set: { shown in
                if !shown, let current = session.presentation { session.closeVideo(current) }
            })) {
                if let request = session.presentation {
                    TVVideoScreen(session: session, request: request)
                        .id(request.id)
                        .pairingCode(remote)
                }
            }
            .alert("Sign out of Jellyfin?", isPresented: $confirmingSignOut) {
                Button("Cancel", role: .cancel) {}
                Button("Sign Out", role: .destructive) {
                    if let account = replayAccount { TVReplayLibrary.forget(for: account) }
                    replayEnabled = false
                    Task { await session.signOut() }
                }
            } message: {
                Text("This removes the saved account from this Apple TV.")
            }
        }
    }

    private var header: some View {
        HStack(spacing: 24) {
            Image("PlayerMark").resizable().frame(width: 105, height: 63)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 13))
                .accessibilityHidden(true)
            Text("OK Player").font(.headline)
            Text("Jellyfin").foregroundStyle(Color(.textMuted))
            Spacer()
            // The page has its own way out, and its switch must get the focus.
            if !showingRemote && !showingReplayLibrary {
                Button("Phone Remote") { showingRemote = true }.systemLabel()
                if replayEnabled && session.user != nil {
                    Button("YouTube Library") { showingReplayLibrary = true }.systemLabel()
                }
            }
            if !showingRemote && !showingReplayLibrary, let user = session.user {
                Menu {
                    Button("YouTube Connection") { showingReplayLibrary = true }
                    Button("Sign Out", role: .destructive) { confirmingSignOut = true }
                } label: {
                    Label(user, systemImage: "person.crop.circle")
                        .lineLimit(1)
                        .font(.callout)
                }
                .systemLabel()
                Button("Refresh") { Task { await session.refresh() } }
                    .systemLabel()
                    .disabled(session.status != nil)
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
                Text("Connect to Jellyfin").font(.title)
                if let message = session.error {
                    Text(message).foregroundStyle(Color(.warning))
                        .multilineTextAlignment(.center)
                }
                if session.saved || session.error != nil {
                    Button("Try Again") { Task { await session.retry() } }.systemLabel()
                }
                if session.saved {
                    Button("Forget This Account") { Task { await session.signOut() } }.systemLabel()
                } else {
                    TextField("Server address", text: $session.address)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .systemLabel()
                    if session.address.lowercased().hasPrefix("http://") {
                        Toggle("Allow unencrypted Quick Connect on this LAN for this session",
                               isOn: $session.allowHTTP)
                            .systemLabel()
                    }
                    Button("Quick Connect") { Task { await session.pair() } }
                        .disabled(session.address.isEmpty)
                        .systemLabel()
                }
            }
        }
        .frame(maxWidth: 1160, maxHeight: .infinity)
    }
}

private struct LibraryScreen: View {
    let session: TVSession
    private enum Spot: Hashable {
        case row(String), library(String), back, more, loading
    }
    @FocusState private var focus: Spot?
    /// Where a choice leaves the focus until its page has loaded. It is only moved on from there:
    /// once the viewer has gone elsewhere meanwhile, it is theirs.
    @State private var left: Spot?
    /// Whether it got there. A quick answer comes first.
    @State private var arrived = false
    /// The row that gets the focus. A distant one exists only after the list has scrolled to it.
    @State private var target: String?

    var body: some View {
        HStack(alignment: .top, spacing: 52) {
            VStack(alignment: .leading, spacing: 22) {
                Text("Libraries · \(session.libraries.count)").font(.headline)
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
                        }
                    }
                    .padding(12)
                }
                Label(session.verifiedLAN ? "Verified LAN · HTTPS" :
                        (session.address.lowercased().hasPrefix("http://") ? "Connected · HTTP" : "Connected · HTTPS"),
                      systemImage: "checkmark.circle.fill")
                    .foregroundStyle(Color(.success)).font(.caption)
            }
            .frame(width: 475)
            VStack(alignment: .leading, spacing: 18) {
                HStack {
                    if session.path.count > 1 {
                        Button("Back") { back() }
                            .systemLabel()
                            .focused($focus, equals: .back)
                    }
                    Text(session.path.last?.title ?? "Jellyfin").font(.title2).lineLimit(1)
                    Spacer()
                    if session.status == nil, session.error == nil, !session.path.isEmpty {
                        Text("\(session.entries.count) loaded").foregroundStyle(Color(.textMuted))
                    }
                }
                if loadsMore {
                    // Told beside the button.
                } else if let error = session.error {
                    Text(error).foregroundStyle(Color(.warning))
                    Button("Try Again") { Task { await session.refresh() } }.systemLabel()
                } else if let status = session.status {
                    HStack { ProgressView(); Text(status) }
                        // The rows are gone, and the focus would jump to the libraries.
                        .focusable(left == .loading)
                        .focused($focus, equals: .loading)
                        .onChange(of: left, initial: true) { _, left in
                            if left == .loading { focus = .loading }
                        }
                } else if session.entries.isEmpty {
                    Text(session.libraries.isEmpty ? "No visible libraries for this account." :
                            (session.nextOffset == nil ? "No visible items here." : "No visible items on this page."))
                }
                contents
                if session.entries.contains(where: { $0.video != nil }) {
                    Label("Select a video to play", systemImage: "play.circle")
                        .font(.caption).foregroundStyle(Color(.textMuted))
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .modifier(FolderExit(enabled: session.path.count > 1 && session.presentation == nil, back: back))
        .onChange(of: session.presentation?.id) { old, current in
            if old != nil, current == nil { focus = lastPlayed.map(Spot.row) }
        }
        .onChange(of: focus) { _, focus in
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
                .onChange(of: session.returnFocusID, initial: true) { _, id in
                    guard let id else { return }
                    session.didFocusEntry(id)
                    guard mayMoveFocus else { return }
                    target = id
                    proxy.scrollTo(id, anchor: .center)
                }
        }
        .id(session.path.last?.id)
        .focusSection()
    }

    private var rows: some View {
        ScrollView {
            LazyVStack(spacing: 18) {
                ForEach(session.entries) { item in
                    Button {
                        if item.folder {
                            open(session.path + [item], from: .loading)
                        } else {
                            lastPlayed = item.id
                            session.play(item)
                        }
                    } label: {
                        HStack(spacing: 24) {
                            Image(systemName: symbol(item)).frame(width: 48).foregroundStyle(Color(.focus))
                            VStack(alignment: .leading, spacing: 3) {
                                Text(item.title).lineLimit(1)
                                if let video = item.video, let series = video.series {
                                    Text(episodeLabel(series, video))
                                        .font(.caption).foregroundStyle(Color(.textMuted)).lineLimit(1)
                                }
                            }
                            Spacer()
                            if let year = item.video?.year {
                                Text(String(year)).font(.caption).foregroundStyle(Color(.textMuted))
                            }
                            Text(item.kind).font(.caption).foregroundStyle(Color(.textMuted))
                            if item.folder { Image(systemName: "chevron.right") }
                            else if item.video != nil { Image(systemName: "play.fill") }
                        }
                        .padding(.horizontal, 28)
                        .frame(maxWidth: .infinity, minHeight: 80)
                        .background(Color(.surface))
                    }
                    .buttonStyle(.card)
                    .disabled(!item.folder && item.video == nil)
                    .focused($focus, equals: .row(item.id))
                    .onChange(of: target, initial: true) { _, id in
                        guard id == item.id else { return }
                        focus = .row(item.id)
                        target = nil
                    }
                }
                if let offset = session.nextOffset {
                    // Above the list this would push the button off the screen, and the focus with it.
                    HStack(spacing: 28) {
                        Button("Load More") { open(session.path, offset: offset, from: .more) }
                            .systemLabel()
                            .focused($focus, equals: .more)
                        if loadsMore {
                            if let error = session.error {
                                Text(error).font(.callout).foregroundStyle(Color(.warning))
                            } else if let status = session.status {
                                ProgressView()
                                Text(status)
                            }
                        }
                    }
                }
            }
            .padding(18)
        }
    }

    private func episodeLabel(_ series: String, _ video: TVVideo) -> String {
        guard let season = video.season, let episode = video.episode else { return series }
        return "\(series) · S\(season) E\(episode)"
    }

    /// The last choice was Load More, and the button is there.
    private var loadsMore: Bool { left == .more && session.nextOffset != nil }

    private var mayMoveFocus: Bool { left != nil && (focus == left || !arrived) }

    private func open(_ path: [TVItem], offset: Int = 0, from spot: Spot) {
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

    @ViewBuilder func body(content: Content) -> some View {
        if enabled { content.onExitCommand(perform: back) }
        else { content }
    }
}
