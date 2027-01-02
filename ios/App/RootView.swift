import RemoteKit
import SwiftUI

struct RootView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        TabView(selection: $model.tab) {
            HomeView()
                .modifier(TabChrome(namesPlayer: model.settingsPages == 0))
                .tabItem { Label("Home", systemImage: "house") }
                .tag(AppModel.Tab.home)
            library(.movies).tabItem { Label("Movies", systemImage: "film") }.tag(AppModel.Tab.movies)
            library(.shows).tabItem { Label("TV Shows", systemImage: "tv") }.tag(AppModel.Tab.shows)
            youTube.tabItem { Label("YouTube", systemImage: "play.rectangle") }.tag(AppModel.Tab.youtube)
            search.tabItem { Label("Search", systemImage: "magnifyingglass") }.tag(AppModel.Tab.search)
        }
        .background(Color(.canvas).ignoresSafeArea())
        .safeAreaInset(edge: .top) {
            if let status = model.tvLaunch.status {
                TVBanner(text: status) { model.tvLaunch.cancel() }
            } else if model.autoOpening.isAnnounced, let tv = model.link.player {
                TVBanner(text: "Opening OK Player on \(tv.name)…") { model.autoOpening.cancel() }
            }
        }
        .alert("Open \(model.tvLaunch.offer?.player.name ?? "Apple TV") with this service?",
               isPresented: Binding(get: { model.tvLaunch.offer != nil }, set: { if !$0 { model.tvLaunch.offer = nil } }),
               presenting: model.tvLaunch.offer) { offer in
            Button("Allow") { model.accept(offer) }
            Button("Cancel", role: .cancel) {}
        } message: { offer in
            Text("\(offer.opener.place)\n\nThis iPhone will ask it to wake \(offer.player.name) and open OK Player there. Allow it only if you set it up yourself.")
        }
        .alert("Apple TV", isPresented: Binding(get: { model.tvLaunch.problem != nil }, set: {
            if !$0 { model.tvLaunch.problem = nil }
        })) {
            Button("OK") { model.tvLaunch.problem = nil }
        } message: { Text(model.tvLaunch.problem ?? "") }
        .sheet(item: $model.sheet) { sheet in
            switch sheet {
            case .nowPlaying: NowPlayingView()
            case .feedback: FeedbackView(screen: model.feedbackScreen)
            case .title(let item): TitlePage(item: item)
            }
        }
        .task(id: model.link.connections) {
            guard model.link.connections > 0 else { return }
            await model.root.reload()
        }
        .task(id: Accounts(connections: model.link.connections, user: model.link.state?.user)) { await model.readPlayerUsers() }
        .alert("Jellyfin user", isPresented: Binding(get: { model.userProblem != nil }, set: { if !$0 { model.userProblem = nil } })) {
            Button("OK") { model.userProblem = nil }
        } message: { Text(model.userProblem ?? "") }
        .onChange(of: model.own.session.policies) { model.ownLibraryChanged() }
        .onChange(of: model.own.session.isOpen) { model.ownLibraryChanged() }
        .modifier(OwnVideoFailure(video: model.own.video))
        .fullScreenCover(item: Bindable(model.webVideos).playing) { WebVideoScreen(item: $0) }
    }

    /// Somebody else watches on the player from now on, or it goes back to the household after a film.
    private struct Accounts: Equatable {
        var connections: Int
        var user: String?
    }

    @State private var watchesElsewhere = false

    /// On this phone always, and on a computer that plays it when that is chosen.
    private var youTube: some View {
        VStack(spacing: 0) {
            if hasYouTube {
                Picker("Play on", selection: $watchesElsewhere) {
                    Text("This iPhone").tag(false)
                    Text(model.link.player?.name ?? "Player").tag(true)
                }
                .pickerStyle(.segmented)
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
            }
            if hasYouTube, watchesElsewhere { library(.youtube) } else { WebVideosTab().modifier(TabChrome(namesPlayer: false)) }
        }
        .background(Color(.canvas).ignoresSafeArea())
    }

    private var hasYouTube: Bool { model.tabs.contains { $0.kind == .youtube } }

    /// The tabs stay where they are while a player connects or the phone is signed out, so that Home is
    /// always in the same place.
    private var isReady: Bool { !(model.link.isOwn && !model.own.session.isOpen) && !model.tabs.isEmpty }

    @ViewBuilder private func library(_ kind: CatalogTab.Kind) -> some View {
        if !isReady {
            LibraryGate().modifier(TabChrome())
        } else if let tab = model.tabs.first(where: { $0.kind == kind }) {
            LibraryTab(tab: tab).id(model.listsID).modifier(TabChrome())
        } else {
            LibraryGate(isEmpty: true).modifier(TabChrome())
        }
    }

    @ViewBuilder private var search: some View {
        if isReady, !model.searchSources.isEmpty {
            SearchTab(sources: model.searchSources).id(model.listsID).modifier(TabChrome())
        } else {
            LibraryGate(isEmpty: isReady).modifier(TabChrome())
        }
    }
}

/// The TV is being opened. It can be stopped from every tab.
private struct TVBanner: View {
    var text: String
    var cancel: () -> Void

    var body: some View {
        HStack {
            ProgressView()
            Text(text).font(.subheadline)
            Spacer()
            Button("Cancel", action: cancel).frame(minHeight: 44).accessibilityIdentifier("cancel-opening")
        }
        .padding(.horizontal)
        .padding(.vertical, 6)
        .background(.regularMaterial)
    }
}

/// What plays and the way to another player sit above the tab bar on every tab. The lists end where the panel
/// begins: an inset around a navigation stack does not reach the lists in it, and their last rows would stay under
/// the panel.
private struct TabChrome: ViewModifier {
    var namesPlayer = true
    @State private var isTyping = false

    func body(content: Content) -> some View {
        VStack(spacing: 0) {
            content.frame(maxWidth: .infinity, maxHeight: .infinity)
            // Between a keyboard and the panel hardly a row would be left of what was found.
            if !isTyping { PlayerBar(namesPlayer: namesPlayer) }
        }
        .background(Color(.canvas).ignoresSafeArea())
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillChangeFrameNotification)) { note in
            guard let frame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
            // With a keyboard of its own the phone shows at most a low bar.
            isTyping = frame.height > 120 && frame.minY < UIScreen.main.bounds.height
        }
    }
}

/// Stands in a library's tab until there is a library: the sign-in, a problem, or the wait.
private struct LibraryGate: View {
    @Environment(AppModel.self) private var model
    var isEmpty = false

    var body: some View {
        NavigationStack {
            Group {
                if isEmpty {
                    NothingToBrowse()
                } else if model.link.isOwn, !model.own.session.isOpen {
                    OwnLibraryView()
                } else {
                    StartView()
                }
            }
            .background(Color(.canvas).ignoresSafeArea())
            .toolbar { FeedbackButton() }
            .navigationBarTitleDisplayMode(.inline)
        }
    }
}

private struct NothingToBrowse: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        MessageView(icon: "tray", title: "Nothing to browse",
                    detail: model.link.isOwn ? "Choose other libraries in Settings." : "Connect Jellyfin or YouTube in OK Player on the computer.") {
            Button("Try again") { Task { await model.root.reload() } }.buttonStyle(FilledButton())
            Button("Open Settings") { model.openSettings(model.link.isOwn ? .libraries : nil) }.frame(minHeight: 44)
        }
    }
}

/// Shown until the chosen player has told what it can play.
struct StartView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if model.link.phase == .noPlayer {
            MessageView(icon: "house", title: "Choose where to watch", detail: "Watch on this iPhone, or control an OK Player in your network.") {
                Button("Watch on this iPhone") { model.useThisPhone() }.buttonStyle(FilledButton()).accessibilityIdentifier("start-own")
                Button("Control a player") { model.openSettings() }.frame(minHeight: 44).accessibilityIdentifier("start-player")
            }
        } else if let problem = model.obstacle {
            ProblemView(problem: problem) {
                model.link.resume()
                Task { await model.root.reload() }
            }
        } else if model.root.isLoaded, !model.root.isLoading {
            NothingToBrowse()
        } else {
            VStack(spacing: 16) {
                ProgressView().controlSize(.large)
                Text("Connecting to \(model.chosenName)…").foregroundStyle(Color(.textMuted))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}
