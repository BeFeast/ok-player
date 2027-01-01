import RemoteKit
import SwiftUI

/// Where the app starts: what to go on with, what comes next and what is new, from the chosen player or from the
/// library of this phone. What is set up once is in Settings, one tap away.
struct HomeView: View {
    enum Route: Hashable {
        case settings
        case pair(id: String)
        case pairAddress(PlayerAddress)
        case addAddress
        case server
        case libraries
    }

    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        NavigationStack(path: $model.homePath) {
            content
                .background(Color(.canvas).ignoresSafeArea())
                .navigationTitle(title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    if let name = model.listUser {
                        ToolbarItem(placement: .topBarLeading) { UserMenu(name: name) }
                    }
                    FeedbackButton()
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("Settings", systemImage: "gearshape") { model.openSettings() }
                            .labelStyle(.iconOnly).accessibilityIdentifier("settings")
                    }
                }
                .navigationDestination(for: Route.self) { route in
                    Group {
                        switch route {
                        case .settings: SettingsView()
                        case .pair(let id): PairingView(pairing: model.pairing(id: id))
                        case .pairAddress(let address): PairingView(pairing: model.pairing(address: address))
                        case .addAddress: AddressView { model.homePath.append(Route.pairAddress($0)) }
                        case .server: OwnServerSettings()
                        case .libraries: OwnLibraries()
                        }
                    }
                    .onAppear { model.settingsPages += 1 }
                    .onDisappear { model.settingsPages -= 1 }
                }
                .navigationDestination(for: BrowseItem.self) { item in
                    FolderView(folder: item).navigationTitle(item.title).navigationBarTitleDisplayMode(.inline).toolbar { FeedbackButton() }
                        // Another player was chosen, or other libraries. This folder belongs to those before.
                        .onChange(of: model.root.items.isEmpty) { _, isGone in if isGone { model.homePath = NavigationPath() } }
                }
        }
        .task(id: Reason(connections: model.link.connections, title: model.link.state?.item?.title, lists: model.listsID)) {
            await model.reloadHome()
        }
        .task {
            // Another library may have come since.
            await model.reloadRoot()
            while !Task.isCancelled {
                // Under a film that floats the app goes on in the background.
                if model.active { await model.lookForRemembered() }
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }

    /// What was watched changes with every video, so the rows load again when one starts or stops.
    private struct Reason: Equatable {
        var connections: Int
        var title: String?
        var lists: String
    }

    /// Coming back to a player whose library is known is no reason for another page.
    private var isConnected: Bool { model.link.phase == .connected || (model.link.phase == .connecting && model.root.isLoaded) }

    private var title: String {
        let own = model.own.session
        // The same as the page for the choice says.
        return model.link.isOwn && !own.isOpen && own.user != nil && own.status == nil && own.error == nil ? "Choose libraries" : "Home"
    }

    @ViewBuilder private var content: some View {
        if model.link.isOwn, !model.own.session.isOpen {
            // The sign-in itself, so nothing has to be looked for.
            OwnLibraryView()
        } else if model.home.standing != .shown, !isConnected {
            StartView()
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 24) {
                    if model.offeredUser != nil {
                        OfferedUser().buttonStyle(.plain).padding(.horizontal, 14).padding(.vertical, 4)
                            .background(Color(.surfaceRaised), in: RoundedRectangle(cornerRadius: 16, style: .continuous)).padding(.horizontal, 16)
                    }
                    rows
                    OtherLibraries()
                }
                .padding(.vertical, 8)
            }
            .refreshable {
                await model.reloadRoot()
                await model.reloadHome()
            }
        }
    }

    @ViewBuilder private var rows: some View {
        switch model.home.standing {
        case .shown:
            HomeRows(arrangement: model.home.arrangement, gaps: model.home.gaps) { Task { await model.reloadHome() } }
        case .loading:
            VStack(spacing: 16) {
                ProgressView().controlSize(.large)
                Text("Loading what \(model.chosenName) has…").foregroundStyle(Color(.textMuted))
            }
            .frame(maxWidth: .infinity)
            .padding(.top, 120)
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("home-loading")
        case .failed(let problem):
            ProblemView(problem: problem) { Task { await model.reloadHome() } }.padding(.top, 40)
        case .empty:
            MessageView(icon: "house", title: "Nothing here yet",
                        detail: "What you watch and what is new comes here. Until then, pick something in the other tabs.") {
                if model.link.isOwn {
                    Button("Choose Libraries") { model.openSettings(.libraries) }.buttonStyle(FilledButton())
                } else {
                    Button("Open Settings") { model.openSettings() }.buttonStyle(FilledButton())
                }
            }
            .accessibilityIdentifier("home-empty")
        }
    }
}

/// Whose library this is, always in sight on Home, and one tap from everybody else.
private struct UserMenu: View {
    @Environment(AppModel.self) private var model
    var name: String

    /// On this phone its own users. On an Apple TV those it may open there, and those it can bring along.
    private var choices: [(id: String, name: String, isOn: Bool)] {
        let own = model.own.users.list
        guard !model.link.isOwn else { return own.map { ($0.id, $0.name, $0.id == model.own.users.current?.id) } }
        let there = model.playerUsers?.users ?? []
        return there.map { ($0.id, $0.name, $0.id == model.link.state?.user) }
            + own.filter { user in !there.contains { $0.id == user.id } }.map { ($0.id, $0.name, false) }
    }

    var body: some View {
        Menu {
            Section(model.link.isOwn ? "Jellyfin user" : "Jellyfin user on \(model.chosenName)") {
                ForEach(choices, id: \.id) { user in
                    Button {
                        guard !user.isOn else { return }
                        if !model.link.isOwn { model.usePlayerUser(user.id) }
                        else if let own = model.own.users.list.first(where: { $0.id == user.id }) { model.use(own) }
                    } label: {
                        if user.isOn { Label(user.name, systemImage: "checkmark") } else { Text(user.name) }
                    }
                }
            }
            if model.link.isOwn { Button("Add User", systemImage: "person.badge.plus") { model.addUser() } }
        } label: {
            HStack(spacing: 6) {
                UserMark(name: name)
                Text(name).font(.subheadline.weight(.semibold)).lineLimit(1).frame(maxWidth: 130)
                if model.userJob == nil {
                    Image(systemName: "chevron.down").font(.caption2.weight(.semibold)).accessibilityHidden(true)
                } else {
                    ProgressView().controlSize(.small)
                }
            }
            .fixedSize()
        }
        .disabled(model.userJob != nil)
        .accessibilityLabel("Jellyfin user: \(name)")
        .accessibilityIdentifier("user-menu")
    }
}

/// The household of the Apple TV has an account that this phone can have too.
struct OfferedUser: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let user = model.offeredUser {
            Button { model.takeOffer(user) } label: {
                HStack(spacing: 12) {
                    UserMark(name: user.name)
                    Text("Watch as \(user.name) on this iPhone too").fontWeight(.medium).foregroundStyle(Color(.text)).multilineTextAlignment(.leading)
                    Spacer(minLength: 0)
                    if model.userJob != nil { ProgressView() } else { Image(systemName: "plus").foregroundStyle(Color(.link)).accessibilityHidden(true) }
                }
                .frame(minHeight: 48)
                .contentShape(Rectangle())
            }
            .disabled(model.userJob != nil)
            .accessibilityIdentifier("offered-user")
        }
    }
}

/// The first letter of a name in a circle.
struct UserMark: View {
    var name: String

    var body: some View {
        Text(name.prefix(1).uppercased()).font(.footnote.bold()).foregroundStyle(Color(.onAccent))
            .frame(width: 28, height: 28)
            .background(Color(.accent), in: Circle())
            .accessibilityHidden(true)
    }
}

/// The rows as they look. It gets everything it shows, so another design can take its place.
private struct HomeRows: View {
    var arrangement: HomeShelves.Arrangement
    var gaps: [HomeShelves.Gap]
    var tryAgain: () -> Void

    var body: some View {
        if let lead = arrangement.lead { LeadCard(item: lead, heading: [.resume, .next].contains(arrangement.role) ? arrangement.heading : "Start here",
                                                isBegun: arrangement.role == .resume) }
        ForEach(arrangement.rows) { shelf in
            ShelfRow(title: shelf.title, items: shelf.items, isWide: shelf.layout != .posters,
                     all: [.resume, .recent].contains(shelf.role) ? BrowseItem(id: shelf.id, kind: .folder, title: shelf.title) : nil)
                .accessibilityIdentifier("home-\(shelf.role.rawValue)")
        }
        ForEach(gaps) { gap in
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                Text("\(gap.title) did not load. \(gap.problem.detail)").font(.footnote).foregroundStyle(Color(.warning))
                Spacer(minLength: 0)
                Button("Try again", action: tryAgain).font(.footnote.weight(.semibold)).frame(minHeight: 44)
            }
            .padding(.horizontal, 16)
        }
    }
}

/// The title to go on with, large, and one tap from playing.
private struct LeadCard: View {
    @Environment(AppModel.self) private var model
    var item: BrowseItem
    var heading: String
    var isBegun: Bool

    private var action: String {
        if let now { return now.status == .playing ? "Pause" : "Play" }
        let verb = isBegun ? "Resume" : "Play"
        guard let place else { return verb }
        return "\(verb) on \(place)"
    }

    /// Nil: on this phone.
    private var place: String? { model.link.isOwn ? model.playbackTV?.name : model.link.player?.name }

    /// What plays, if it is this title. The button then stops and goes on, and begins nothing anew.
    private var now: PlayerState? {
        guard model.link.hasItem, let state = model.link.state, state.item?.title == item.title,
              state.status == .playing || state.status == .paused else { return nil }
        return state
    }

    private func press() {
        if let now { model.link.send(now.status == .playing ? .pause : .play) } else { model.play(item) }
    }

    var body: some View {
        ArtworkView(value: item.artwork, ratio: 0.88, radius: 26)
            .overlay(alignment: .bottom) { words }
            .clipShape(RoundedRectangle(cornerRadius: 26, style: .continuous))
            .padding(.horizontal, 16)
            .contextMenu {
                Button("Play from the beginning", systemImage: "arrow.counterclockwise") { model.play(item, from: .beginning) }
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("home-lead")
    }

    private var words: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(now == nil ? heading : "On \(place ?? "this iPhone") now").font(.subheadline.weight(.semibold)).opacity(0.85)
            Text(item.title).font(.largeTitle.bold()).lineLimit(2).minimumScaleFactor(0.6)
            if let subtitle = item.subtitle { Text(subtitle).font(.subheadline).lineLimit(1).opacity(0.85) }
            if let progress = item.progress, progress > 0 {
                ProgressView(value: progress).tint(Color(.accent)).padding(.top, 6).accessibilityHidden(true)
            }
            if let left = TimeText.stopped(duration: item.duration, progress: item.progress) {
                Text(left).font(.subheadline).monospacedDigit().opacity(0.85)
            }
            Button(action: press) {
                Label(action, systemImage: now?.status == .playing ? "pause.fill" : "play.fill").lineLimit(1).frame(maxWidth: .infinity)
            }
            .buttonStyle(FilledButton())
            .padding(.top, 8)
            .accessibilityLabel("\(action): \(item.title)")
            .accessibilityIdentifier("home-play")
        }
        .foregroundStyle(.white)
        .padding(18)
        .padding(.top, 90)
        .frame(maxWidth: .infinity, alignment: .leading)
        // White words need a dark ground on any picture, in both appearances.
        .background(LinearGradient(colors: [.clear, .black.opacity(0.75), .black.opacity(0.92)], startPoint: .top, endPoint: .bottom))
    }
}

/// Libraries without a tab of their own.
private struct OtherLibraries: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        // Not while the player is away: nothing in them would open.
        if model.link.phase == .connected, !model.otherFolders.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Text("More on \(model.chosenName)").font(.title3.bold()).foregroundStyle(Color(.text)).accessibilityAddTraits(.isHeader)
                ForEach(model.otherFolders) { folder in
                    NavigationLink(value: folder) {
                        HStack {
                            Label(folder.title, systemImage: "folder").foregroundStyle(Color(.text))
                            Spacer()
                            Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Color(.textMuted)).accessibilityHidden(true)
                        }
                        .frame(minHeight: 48)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 16)
        }
    }
}

/// The button that every list has in its corner.
struct FeedbackButton: ToolbarContent {
    @Environment(AppModel.self) private var model

    var body: some ToolbarContent {
        ToolbarItem(placement: .topBarTrailing) {
            Button("Send Feedback", systemImage: "exclamationmark.bubble", action: model.openFeedback)
                .labelStyle(.iconOnly).accessibilityIdentifier("feedback")
        }
    }
}
