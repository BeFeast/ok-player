import RemoteKit
import SwiftUI

/// One tab: the shelf and the folder under it, with a choice when there are several.
struct LibraryTab: View {
    var tab: CatalogTab
    @State private var chosen: String?

    private var folder: BrowseItem? { tab.folders.first { $0.id == chosen } ?? tab.folders.first }

    var body: some View {
        NavigationStack {
            Group {
                if let folder {
                    FolderView(folder: folder, tab: tab, choices: tab.folders, chosen: $chosen).id(folder.id)
                }
            }
            .navigationTitle(tab.title)
            .toolbar { FeedbackButton() }
            .navigationDestination(for: BrowseItem.self) { item in
                FolderView(folder: item).navigationTitle(item.title).navigationBarTitleDisplayMode(.inline).toolbar { FeedbackButton() }
            }
        }
    }
}

struct FolderView: View {
    @Environment(AppModel.self) private var model
    private let folder: BrowseItem
    private let tab: CatalogTab?
    private let choices: [BrowseItem]
    @Binding private var chosen: String?
    @State private var list: PagedList?

    init(folder: BrowseItem, tab: CatalogTab? = nil, choices: [BrowseItem] = [], chosen: Binding<String?> = .constant(nil)) {
        self.folder = folder
        self.tab = tab
        self.choices = choices
        _chosen = chosen
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let tab, let shelf = tab.shelf { ShelfView(folder: shelf, tab: tab) }
                if choices.count > 1 { picker }
                if let list {
                    PagedItems(list: list, empty: empty)
                } else if let problem = model.obstacle {
                    ProblemView(problem: problem) { model.link.resume() }.padding(.top, 40)
                } else {
                    ProgressView().controlSize(.large).frame(maxWidth: .infinity).padding(.top, 120)
                }
            }
            .padding(.vertical, 8)
        }
        .background(Color(.canvas))
        .refreshable { await list?.reload() }
        .task(id: model.link.connections) {
            guard model.link.phase == .connected else { return }
            let link = model.link
            let list = self.list ?? PagedList { try await link.browse(node: folder.id, cursor: $0) }
            self.list = list
            await list.loadIfNeeded()
        }
    }

    /// A tab of this iPhone is also empty when no library of its kind was chosen.
    private var empty: String {
        model.link.isOwn && !choices.isEmpty ? "Nothing here. More libraries can be chosen in Settings." : "Nothing here yet"
    }

    private var picker: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(choices) { item in
                    let isOn = item.id == folder.id
                    Button(item.title) { chosen = item.id }
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(Color(isOn ? .onAccent : .text))
                        .padding(.horizontal, 14)
                        .frame(minHeight: 36)
                        .background(Color(isOn ? .accent : .surfaceRaised), in: Capsule())
                        .accessibilityAddTraits(isOn ? .isSelected : [])
                }
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 16)
        }
    }
}

/// Continue watching, as far as it belongs to the tab: a row that scrolls sideways. It hides itself when empty.
private struct ShelfView: View {
    @Environment(AppModel.self) private var model
    var folder: BrowseItem
    var tab: CatalogTab
    @State private var list: PagedList?

    private var items: [BrowseItem] { tab.onShelf(list?.items ?? []) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let list, !items.isEmpty { ShelfRow(title: folder.title, items: items, isWide: list.layout != .posters) }
        }
        // What was watched changes with every video, so this loads again when one starts or stops.
        .task(id: Key(connections: model.link.connections, title: model.link.state?.item?.title)) {
            guard model.link.phase == .connected else { return }
            let link = model.link
            let list = self.list ?? PagedList { try await link.browse(node: folder.id, cursor: $0) }
            self.list = list
            await list.reload()
        }
    }

    private struct Key: Equatable {
        var connections: Int
        var title: String?
    }
}

/// Titles side by side under a heading.
struct ShelfRow: View {
    var title: String
    var items: [BrowseItem]
    var isWide: Bool
    /// The same titles on a page of their own.
    var all: BrowseItem?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(title).font(.title3.bold()).foregroundStyle(Color(.text)).accessibilityAddTraits(.isHeader)
                Spacer(minLength: 12)
                if let all {
                    NavigationLink("See all", value: all).font(.subheadline).foregroundStyle(Color(.link)).frame(minHeight: 44)
                        .accessibilityLabel("See all: \(title)")
                }
            }
            .padding(.horizontal, 16)
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(alignment: .top, spacing: 12) {
                    ForEach(items) { item in
                        ItemButton(item: item) { ShelfCell(item: item, ratio: isWide ? ArtworkView.wide : ArtworkView.poster) }
                    }
                }
                .padding(.horizontal, 16)
            }
        }
        .accessibilityElement(children: .contain)
    }
}

/// A loaded list with its waiting, empty and failed states.
struct PagedItems: View {
    var list: PagedList
    var empty = "Nothing here yet"

    var body: some View {
        if !list.items.isEmpty {
            ItemsView(items: list.items, layout: list.layout) { Task { await list.loadMore() } }
            if list.isLoading { ProgressView().frame(maxWidth: .infinity).padding() }
            if list.problem != nil, list.hasMore {
                Button("Load more") { Task { await list.loadMore() } }.frame(maxWidth: .infinity).padding()
            }
            notice
        } else if let problem = list.problem {
            ProblemView(problem: problem) { Task { await list.reload() } }.padding(.top, 40)
        } else if list.isLoaded, list.hasMore {
            // Many pages without anything to show.
            Button("Load more") { Task { await list.loadMore() } }.frame(maxWidth: .infinity).padding(.top, 80)
            notice
        } else if list.isLoaded, list.notice != nil {
            notice.padding(.top, 80)
        } else if list.isLoaded {
            Text(empty).foregroundStyle(Color(.textMuted)).multilineTextAlignment(.center).padding(.horizontal, 32)
                .frame(maxWidth: .infinity).padding(.top, 80)
        } else {
            ProgressView().controlSize(.large).frame(maxWidth: .infinity).padding(.top, 120)
        }
    }

    /// The list is not complete. Trying again loads it from its beginning.
    @ViewBuilder private var notice: some View {
        if let text = list.notice {
            VStack(spacing: 4) {
                Text(text).font(.footnote).foregroundStyle(Color(.textMuted)).multilineTextAlignment(.center)
                Button("Try again") { Task { await list.reload() } }.frame(minHeight: 44).disabled(list.isLoading)
            }
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 32)
        }
    }
}

struct ItemsView: View {
    var items: [BrowseItem]
    var layout: BrowsePage.Layout
    var reachedEnd: () -> Void = {}

    var body: some View {
        switch layout {
        case .posters:
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 104), spacing: 12, alignment: .top)], spacing: 18) {
                ForEach(items) { item in
                    ItemButton(item: item) { PosterCell(item: item) }.onAppear { if item.id == items.last?.id { reachedEnd() } }
                }
            }
            .padding(.horizontal, 16)
        case .videos, .list:
            LazyVStack(spacing: 14) {
                ForEach(items) { item in
                    ItemButton(item: item) { RowCell(item: item, isWide: layout == .videos || item.kind == .video) }
                        .onAppear { if item.id == items.last?.id { reachedEnd() } }
                }
            }
            .padding(.horizontal, 16)
        }
    }
}

/// A folder opens, a film shows its page, and a web video plays.
private struct ItemButton<Label: View>: View {
    @Environment(AppModel.self) private var model
    var item: BrowseItem
    @ViewBuilder var label: Label

    var body: some View {
        switch item.kind {
        case .folder: NavigationLink(value: item) { label }.buttonStyle(.plain)
        case .video:
            Button { model.open(item) } label: { label }
                .buttonStyle(.plain)
                .contextMenu {
                    Button("Play", systemImage: "play") { model.play(item) }
                    Button("Play from the beginning", systemImage: "arrow.counterclockwise") { model.play(item, from: .beginning) }
                }
        }
    }
}

private struct WatchedLine: View {
    var progress: Double?

    var body: some View {
        if let progress, progress > 0 {
            GeometryReader { space in
                ZStack(alignment: .leading) {
                    Capsule().fill(.black.opacity(0.55))
                    Capsule().fill(Color(.focus)).frame(width: max(4, space.size.width * progress))
                }
            }
            // On a picture the bright shade is needed in both appearances.
            .environment(\.colorScheme, .dark)
            .frame(height: 4)
            .padding(6)
            .accessibilityHidden(true)
        }
    }
}

private struct PosterCell: View {
    var item: BrowseItem

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            ArtworkView(value: item.artwork, ratio: ArtworkView.poster, icon: item.kind == .folder ? "tv" : "film")
                .overlay(alignment: .bottom) { WatchedLine(progress: item.progress) }
            Text(item.title).font(.footnote.weight(.medium)).foregroundStyle(Color(.text)).lineLimit(2)
            if let subtitle = item.subtitle { Text(subtitle).font(.caption).foregroundStyle(Color(.textMuted)).lineLimit(1) }
        }
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

private struct ShelfCell: View {
    var item: BrowseItem
    var ratio: CGFloat

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            ArtworkView(value: item.artwork, ratio: ratio)
                .overlay(alignment: .bottom) { WatchedLine(progress: item.progress) }
            Text(item.title).font(.footnote.weight(.medium)).foregroundStyle(Color(.text)).lineLimit(1)
            if let subtitle = item.subtitle { Text(subtitle).font(.caption).foregroundStyle(Color(.textMuted)).lineLimit(1) }
        }
        .frame(width: ratio > 1 ? 210 : 110)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

private struct RowCell: View {
    var item: BrowseItem
    var isWide: Bool

    var body: some View {
        HStack(alignment: isWide ? .top : .center, spacing: 12) {
            if isWide {
                ArtworkView(value: item.artwork, ratio: ArtworkView.wide).frame(width: 152)
                    .overlay(alignment: .bottom) { WatchedLine(progress: item.progress) }
                    .overlay(alignment: .bottomTrailing) { length }
            } else {
                ArtworkView(value: item.artwork, ratio: ArtworkView.poster, icon: "folder", radius: 6).frame(width: 52)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(item.title).font(.subheadline.weight(.medium)).foregroundStyle(Color(.text)).lineLimit(3)
                if let subtitle = item.subtitle { Text(subtitle).font(.footnote).foregroundStyle(Color(.textMuted)).lineLimit(2) }
            }
            .multilineTextAlignment(.leading)
            Spacer(minLength: 0)
            if item.kind == .folder { Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Color(.textMuted)) }
        }
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder private var length: some View {
        if let duration = item.duration, duration > 0 {
            Text(TimeText.clock(duration)).font(.caption2.monospacedDigit().weight(.medium)).foregroundStyle(.white)
                .padding(.horizontal, 5).padding(.vertical, 2)
                .background(.black.opacity(0.7), in: RoundedRectangle(cornerRadius: 4))
                .padding(.trailing, 5)
                .padding(.bottom, item.progress == nil ? 5 : 14)
                .accessibilityHidden(true)
        }
    }
}

struct SearchTab: View {
    @Environment(AppModel.self) private var model
    var sources: [Catalog.Source]
    @State private var source = ""
    @State private var text = ""
    @State private var list: PagedList?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 16) {
                    if sources.count > 1 {
                        Picker("Search in", selection: $source) {
                            ForEach(sources) { Text($0.title).tag($0.id) }
                        }
                        .pickerStyle(.segmented)
                        .padding(.horizontal, 16)
                    }
                    if let list, !query.text.isEmpty {
                        PagedItems(list: list, empty: "Nothing found")
                    } else {
                        Text("Search what \(model.chosenName) can play.")
                            .foregroundStyle(Color(.textMuted)).frame(maxWidth: .infinity).padding(.top, 80)
                    }
                }
                .padding(.vertical, 8)
            }
            .background(Color(.canvas))
            .scrollDismissesKeyboard(.immediately)
            .navigationTitle("Search")
            .toolbar { FeedbackButton() }
            .searchable(text: $text, placement: .navigationBarDrawer(displayMode: .always), prompt: "Title")
            .autocorrectionDisabled()
            .navigationDestination(for: BrowseItem.self) { item in
                FolderView(folder: item).navigationTitle(item.title).navigationBarTitleDisplayMode(.inline).toolbar { FeedbackButton() }
            }
        }
        .onAppear { if source.isEmpty { source = sources.first?.id ?? "" } }
        .task(id: query) { await search(query) }
    }

    private struct Query: Equatable {
        var source: String
        var text: String
    }

    private var query: Query { Query(source: source, text: text.trimmingCharacters(in: .whitespacesAndNewlines)) }

    private func search(_ query: Query) async {
        guard !query.text.isEmpty, !query.source.isEmpty else { list?.clear(); return }
        // Wait for a pause in typing.
        guard (try? await Task.sleep(for: .milliseconds(350))) != nil else { return }
        let link = model.link
        let list = self.list ?? PagedList { _ in BrowsePage(title: "", layout: .list, items: []) }
        self.list = list
        await list.replace { try await link.search(source: query.source, text: query.text, cursor: $0) }
    }
}
