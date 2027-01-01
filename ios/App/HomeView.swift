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
    /// The large picture has begun to go under the top of the screen, and its words follow.
    @State private var isPast = false

    private var hasPicture: Bool { showsRows && model.home.standing == .shown && model.home.arrangement.lead != nil }

    var body: some View {
        @Bindable var model = model
        NavigationStack(path: $model.homePath) {
            content
                .background(Color(.canvas).ignoresSafeArea())
                .navigationTitle(title)
                .overlay { if hasPicture { ClockGround().opacity(isPast ? 1 : 0).animation(.easeOut(duration: 0.15), value: isPast) } }
                .modifier(BarOverPicture(isOn: hasPicture && !isPast))
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    // The picture goes up to the top. Its own title stands on it.
                    if hasPicture { ToolbarItem(placement: .principal) { Color.clear.frame(width: 1, height: 1).accessibilityHidden(true) } }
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
        if !showsRows {
            // The sign-in itself, so nothing has to be looked for.
            OwnLibraryView()
        } else if model.home.standing != .shown, !isConnected {
            StartView()
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 8) {
                    if hasPicture { lead }
                    if model.offeredUser != nil {
                        OfferedUser().buttonStyle(.plain).padding(.horizontal, 14).padding(.vertical, 4)
                            .background(Color(.surfaceRaised), in: RoundedRectangle(cornerRadius: 16, style: .continuous)).padding(.horizontal, 16)
                    }
                    rows
                    OtherLibraries()
                }
                .padding(.top, hasPicture ? 0 : 8)
                .padding(.bottom, 16)
            }
            .ignoresSafeArea(.container, edges: hasPicture ? .top : [])
            .refreshable {
                await model.reloadRoot()
                await model.reloadHome()
            }
        }
    }

    /// The sign-in of this phone is checked with every start. Until then the rows of before stand here.
    private var showsRows: Bool {
        let own = model.own.session
        return !model.link.isOwn || own.isOpen || (model.home.isSaved && own.error == nil)
    }

    @ViewBuilder private var lead: some View {
        let arrangement = model.home.arrangement
        if let item = arrangement.lead {
            LeadPicture(item: item, role: arrangement.role)
                .background {
                    GeometryReader { space in
                        // Before its words reach the clock.
                        let gone = space.frame(in: .global).minY < -50
                        Color.clear.onChange(of: gone, initial: true) { _, gone in isPast = gone }
                    }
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

/// What is scrolled up goes away under the clock, however large its letters are. The veil of the system only blurs it.
private struct ClockGround: View {
    var body: some View {
        VStack(spacing: 0) {
            LinearGradient(stops: [.init(color: Color(.canvas), location: 0.5), .init(color: Color(.canvas).opacity(0), location: 1)],
                           startPoint: .top, endPoint: .bottom)
                .frame(height: 120)
            Spacer(minLength: 0)
        }
        .ignoresSafeArea(.container, edges: .top)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

/// No veil of its own while the top of the screen is a picture.
private struct BarOverPicture: ViewModifier {
    var isOn: Bool

    func body(content: Content) -> some View {
        if #available(iOS 26, *) {
            content.scrollEdgeEffectHidden(isOn, for: .top)
        } else {
            content.toolbarBackground(isOn ? .hidden : .automatic, for: .navigationBar)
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
                Text(name).font(.subheadline.weight(.semibold)).foregroundStyle(Color(.text)).lineLimit(1).frame(maxWidth: 130)
                if model.userJob == nil {
                    Image(systemName: "chevron.down").font(.caption2.weight(.semibold)).foregroundStyle(Color(.text)).accessibilityHidden(true)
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

/// What to go on with, in a picture as wide as the screen, then what is next and what is new, all on the first page.
private struct HomeRows: View {
    var arrangement: HomeShelves.Arrangement
    var gaps: [HomeShelves.Gap]
    var tryAgain: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !arrangement.upNext.isEmpty {
                HomeRow(title: "Up next", all: arrangement.begun) {
                    ForEach(arrangement.upNext) { NextCard(item: $0) }
                }
                .accessibilityIdentifier("home-next")
            }
            ForEach(arrangement.rows) { shelf in
                HomeRow(title: title(of: shelf), all: BrowseItem(id: shelf.id, kind: .folder, title: title(of: shelf))) {
                    ForEach(shelf.items) { item in
                        ItemButton(item: item) { HomeCover(item: item, isWide: shelf.layout == .videos) }
                    }
                }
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

    private func title(of shelf: HomeShelves.Shelf) -> String { shelf.role == .recent ? "Recently added" : shelf.title }
}

/// A heading, the way to all of it, and what scrolls sideways under it.
private struct HomeRow<Cells: View>: View {
    var title: String
    var all: BrowseItem?
    @ViewBuilder var cells: Cells

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(title).font(.title3.bold()).foregroundStyle(Color(.text)).lineLimit(1).accessibilityAddTraits(.isHeader)
                Spacer(minLength: 12)
                if let all {
                    NavigationLink("See all", value: all).font(.subheadline).foregroundStyle(Color(.link)).frame(minHeight: 44)
                        .accessibilityLabel("See all: \(title)")
                }
            }
            .frame(minHeight: 44)
            .padding(.horizontal, 16)
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(alignment: .top, spacing: 12) { cells }.padding(.horizontal, 16)
            }
        }
        .accessibilityElement(children: .contain)
    }
}

/// A poster with its name and what it is.
private struct HomeCover: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    var item: BrowseItem
    var isWide: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            ArtworkView(value: item.artwork, ratio: isWide ? ArtworkView.wide : ArtworkView.poster, icon: item.kind == .folder ? "tv" : "film", radius: 12)
                .overlay(alignment: .bottom) { PlaceLine(progress: item.progress) }
                .padding(.bottom, 6)
            Text(item.headline).font(.subheadline.weight(.semibold)).foregroundStyle(Color(.text))
            if !item.facts.isEmpty { Text(item.facts).font(.footnote).foregroundStyle(Color(.textMuted)) }
        }
        .lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
        .frame(width: isWide ? 176 : 112)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

/// An episode or a film to go on with. The round button plays it, the rest says what it is.
private struct NextCard: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var typeSize
    var item: BrowseItem

    private var detail: String { item.isEpisode ? item.facts : item.left ?? item.facts }

    var body: some View {
        let now = model.playing(item)
        Button { model.open(item) } label: {
            VStack(alignment: .leading, spacing: 1) {
                ArtworkView(value: item.artwork, ratio: 176 / 99, radius: 14)
                    .overlay(alignment: .bottom) { PlaceLine(progress: item.progress) }
                    .padding(.bottom, 6)
                Text(item.headline).font(.subheadline.weight(.semibold)).foregroundStyle(Color(.text))
                if !detail.isEmpty { Text(detail).font(.footnote).foregroundStyle(Color(.textMuted)) }
            }
            .lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
            .frame(width: 176)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(item.title), \(detail)")
        .contextMenu {
            Button("Play", systemImage: "play") { model.play(item) }
            Button("Play from the beginning", systemImage: "arrow.counterclockwise") { model.play(item, from: .beginning) }
        }
        .overlay(alignment: .topTrailing) {
            Button { model.press(item) } label: {
                Image(systemName: now?.status == .playing ? "pause.fill" : "play.fill")
                    .font(.system(size: 17)).foregroundStyle(now == nil ? Color(red: 0.063, green: 0.137, blue: 0.267) : .white)
                    .frame(width: 44, height: 44)
                    .background(now == nil ? AnyShapeStyle(.white.opacity(0.94)) : AnyShapeStyle(Color(.accent)), in: Circle())
            }
            .buttonStyle(.plain)
            .padding(.top, 41)
            .padding(.trailing, 8)
            .accessibilityLabel("\(now?.status == .playing ? "Pause" : "Play"): \(item.title)")
        }
    }
}

/// How far a title was watched, on its picture.
private struct PlaceLine: View {
    var progress: Double?

    var body: some View {
        if let progress, progress > 0 {
            ProgressBar(value: progress, track: .white.opacity(0.45)).padding(.horizontal, 8).padding(.bottom, 6)
        }
    }
}

private struct ProgressBar: View {
    var value: Double
    var track: Color

    var body: some View {
        GeometryReader { space in
            ZStack(alignment: .leading) {
                track
                Color(.accent).frame(width: max(4, space.size.width * min(value, 1)))
            }
        }
        .frame(height: 4)
        .clipShape(Capsule())
        .accessibilityHidden(true)
    }
}

/// The title to go on with, in a picture that begins at the top of the screen, and one tap from playing.
private struct LeadPicture: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .largeTitle) private var titleSize = 36
    var item: BrowseItem
    var role: HomeShelves.Shelf.Role

    private var now: PlayerState? { model.playing(item) }

    private var heading: String {
        if now != nil { return "On \(model.playPlace ?? "this iPhone") now" }
        switch role {
        case .resume: return "Continue watching"
        case .next: return "Next episode"
        default: return "Nothing watched yet. Start here"
        }
    }

    private var action: String {
        if let now { return now.status == .playing ? "Pause" : "Play" }
        return model.playLabel(isBegun: role == .resume)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Spacer(minLength: 120)
            words
        }
        .frame(maxWidth: .infinity, minHeight: 392, alignment: .leading)
        .background { picture }
        .contentShape(Rectangle())
        .onTapGesture { model.open(item) }
        .contextMenu {
            Button("Play from the beginning", systemImage: "arrow.counterclockwise") { model.play(item, from: .beginning) }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("home-lead")
    }

    private var picture: some View {
        // Another title begins without a picture. One that has none must not keep that of the title before.
        WidePicture(item: item).id(item.id)
            // The clock and the buttons stand on it, dark on light or light on dark like everywhere.
            .overlay(alignment: .top) {
                LinearGradient(colors: [Color(.canvas).opacity(0.7), Color(.canvas).opacity(0)], startPoint: .top, endPoint: .bottom).frame(height: 120)
            }
            .clipped()
    }

    private var words: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(heading).font(.subheadline.weight(.semibold)).foregroundStyle(Color(.text).opacity(0.85))
            Button { model.open(item) } label: {
                Text(item.headline).font(.system(size: min(titleSize, 54), weight: .bold)).tracking(-0.9).lineLimit(3).minimumScaleFactor(0.7)
                    .foregroundStyle(Color(.text)).multilineTextAlignment(.leading)
            }
            .buttonStyle(.plain)
            .padding(.top, 2)
            .accessibilityHint("Shows what it is about")
            if !item.facts.isEmpty {
                Text(item.facts).font(.subheadline).lineLimit(1).foregroundStyle(Color(.text).opacity(0.85)).padding(.top, 4)
            }
            let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading, spacing: 12)) : AnyLayout(HStackLayout(spacing: 14))
            layout {
                Button { model.press(item) } label: {
                    HStack(spacing: 9) {
                        Image(systemName: now?.status == .playing ? "pause.fill" : "play.fill").accessibilityHidden(true)
                        Text(action).lineLimit(typeSize.isAccessibilitySize ? 2 : 1).minimumScaleFactor(0.75).multilineTextAlignment(.leading)
                    }
                    .font(.callout.weight(.semibold))
                    .foregroundStyle(Color(.onAccent))
                    .padding(.horizontal, 17)
                    .padding(.vertical, 6)
                    .frame(minHeight: 44)
                    .background(Color(.accent), in: Capsule())
                }
                .buttonStyle(.plain)
                .layoutPriority(1)
                .accessibilityLabel("\(action): \(item.title)")
                .accessibilityIdentifier("home-play")
                place
            }
            .padding(.top, 12)
        }
        .padding(.horizontal, 16)
        .padding(.bottom, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background {
            LinearGradient(stops: [.init(color: Color(.canvas).opacity(0), location: 0), .init(color: Color(.canvas).opacity(0.8), location: 0.5),
                                   .init(color: Color(.canvas), location: 0.92)], startPoint: .top, endPoint: .bottom)
                .padding(.top, -120)
        }
    }

    /// The place as it moves while it plays, otherwise what is left.
    @ViewBuilder private var place: some View {
        if let now, let duration = now.duration, duration > 0 {
            TimelineView(.periodic(from: .now, by: 1)) { context in
                let position = model.link.position(at: context.date)
                line(position / duration, "\(TimeText.clock(position)) of \(TimeText.clock(duration))")
            }
        } else if let progress = item.progress, let left = item.left {
            line(progress, left)
        }
    }

    private func line(_ value: Double, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            ProgressBar(value: value, track: Color(.border).opacity(0.5))
            Text(text).font(.footnote).monospacedDigit().lineLimit(1).minimumScaleFactor(0.8).foregroundStyle(Color(.text).opacity(0.85))
        }
        .frame(minWidth: 70, maxWidth: .infinity)
        .accessibilityElement(children: .combine)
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
