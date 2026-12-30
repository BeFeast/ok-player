import RemoteKit
import SwiftUI

struct RootView: View {
    @Environment(AppModel.self) private var model
    @State private var selection = "movies"

    var body: some View {
        @Bindable var model = model
        content
            .background(Color(.canvas).ignoresSafeArea())
            .sheet(item: $model.sheet) { sheet in
                switch sheet {
                case .players: PlayersSheet()
                case .addAddress: PlayersSheet(path: [.addAddress])
                case .pairAgain: PlayersSheet(path: model.link.player.map { [.pair(id: $0.id)] } ?? [])
                case .nowPlaying: NowPlayingView()
                case .ownLibrary: PlayersSheet(path: [.ownLibrary])
                }
            }
            .task(id: model.link.connections) {
                guard model.link.connections > 0 else { return }
                await model.root.reload()
            }
            .onChange(of: model.own.session.policies) { model.ownLibraryChanged() }
            .onChange(of: model.own.session.isOpen) { model.ownLibraryChanged() }
            .modifier(OwnVideoFailure(video: model.own.video))
            .onChange(of: model.tabs.map(\.kind.rawValue)) { _, kinds in
                if selection != "search", !kinds.contains(selection), let first = kinds.first { selection = first }
            }
    }

    @ViewBuilder private var content: some View {
        if model.link.isOwn, !model.own.session.isOpen {
            OwnLibraryView().safeAreaInset(edge: .bottom, spacing: 0) { PlayerBar() }
        } else if model.tabs.isEmpty {
            StartView().safeAreaInset(edge: .bottom, spacing: 0) { PlayerBar() }
        } else {
            TabView(selection: $selection) {
                ForEach(model.tabs) { tab in
                    LibraryTab(tab: tab)
                        .modifier(TabChrome())
                        .tabItem { Label(tab.title, systemImage: icon(tab.kind)) }
                        .tag(tab.kind.rawValue)
                }
                if !model.searchSources.isEmpty {
                    SearchTab(sources: model.searchSources)
                        .modifier(TabChrome())
                        .tabItem { Label("Search", systemImage: "magnifyingglass") }
                        .tag("search")
                }
            }
        }
    }

    private func icon(_ kind: CatalogTab.Kind) -> String {
        switch kind {
        case .movies: return "film"
        case .shows: return "tv"
        case .youtube: return "play.rectangle"
        case .more: return "square.grid.2x2"
        }
    }
}

/// The player button sits above the tab bar on every tab.
private struct TabChrome: ViewModifier {
    func body(content: Content) -> some View {
        content.safeAreaInset(edge: .bottom, spacing: 0) { PlayerBar() }
    }
}

/// Shown until the chosen player has told what it can play.
struct StartView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let problem = model.obstacle {
            ProblemView(problem: problem) {
                model.link.resume()
                Task { await model.root.reload() }
            }
        } else if model.link.phase == .noPlayer {
            MessageView(icon: "desktopcomputer", title: "Choose a player", detail: "Pick the OK Player this phone should control.") {
                Button("Watch on this iPhone") { model.useThisPhone() }.frame(minHeight: 44)
                Button("Show players") { model.sheet = .players }.buttonStyle(FilledButton())
            }
        } else if model.root.isLoaded, !model.root.isLoading {
            MessageView(icon: "tray", title: "Nothing to browse", detail: "Connect Jellyfin or YouTube in OK Player on the computer.") {
                Button("Try again") { Task { await model.root.reload() } }.buttonStyle(FilledButton())
            }
        } else {
            VStack(spacing: 16) {
                ProgressView().controlSize(.large)
                Text("Connecting to \(model.link.player?.name ?? "the player")…").foregroundStyle(Color(.textMuted))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}
