import AppKit
import SwiftUI

/// The YouTube page: feeds and channels on the left, videos on the right.
struct YouTubePageView: View {
    @Bindable var model: YouTubePageModel
    var playlists: SavedPlaylistsModel? = nil
    @State private var drawer = false
    @State private var hidingKeyword = false
    @State private var keyword = ""

    var body: some View {
        GeometryReader { space in
            let narrow = space.size.width < 760
            let rail = narrow ? drawer : model.page?.prefs.railVisible ?? true
            HStack(spacing: 0) {
                if rail {
                    side.frame(maxWidth: narrow ? .infinity : 220)
                    if !narrow { PaletteRole.borderSubtle.swiftUI.frame(width: 1) }
                }
                if !narrow || !rail {
                    pane(width: space.size.width - (rail ? 221 : 0), narrow: narrow)
                }
            }
        }
        .background(WindowDragBackground())
        .background(PaletteRole.canvas.swiftUI)
        .foregroundStyle(PaletteRole.text.swiftUI)
        .onChange(of: model.feed) { _, _ in picker?.stop() }
        .alert("Hide videos with this word or phrase", isPresented: $hidingKeyword) {
            TextField("Word or phrase", text: $keyword)
            Button("Hide") { model.hideKeyword(keyword); keyword = "" }
            Button("Cancel", role: .cancel) { keyword = "" }
        }
    }

    // MARK: Feeds and channels

    private var side: some View {
        let links = model.page?.navigation ?? []
        let filter = model.channelFilter
        let all = links.filter { $0.section == "channels" }
        let channels = filter.isEmpty ? all : all.filter { $0.title.localizedCaseInsensitiveContains(filter) }
        let topics = links.filter { $0.section == "groups" || $0.section == "topics" }
        let pinned = links.filter { $0.section == "pinned" }
        return ScrollView {
            LazyVStack(alignment: .leading, spacing: 2) {
                heading("Feeds")
                ForEach(links.filter { $0.section == "feeds" }, content: link)
                if !topics.isEmpty { heading("Groups & Topics") }
                ForEach(topics, content: link)
                if !pinned.isEmpty { heading("Pinned") }
                ForEach(pinned, content: link)
                heading("All Channels · \(all.count)")
                if !all.isEmpty {
                    TextField("Filter channels", text: $model.channelFilter)
                        .textFieldStyle(.roundedBorder).padding(.horizontal, 8).padding(.bottom, 4)
                }
                ForEach(channels, content: link)
            }
            .padding(.vertical, 10).padding(.horizontal, 6)
        }
        .background(PaletteRole.surface.swiftUI)
        .accessibilityLabel("YouTube feeds")
    }

    private func heading(_ text: String) -> some View {
        Text(text).font(.system(size: 11, weight: .semibold)).foregroundStyle(PaletteRole.textMuted.swiftUI)
            .padding(.horizontal, 8).padding(.top, 12).padding(.bottom, 2).accessibilityAddTraits(.isHeader)
    }

    private func link(_ item: YouTubeFeedLink) -> some View {
        let active = model.feed == item.feed
        let symbol: String? = switch item.feed {
        case "for_me": "sparkles"
        case "subscriptions": "play.square.stack"
        case "watch_later": "clock"
        case "favorites": "star"
        default: item.section == "topics" ? "magnifyingglass" : item.section == "groups" ? "folder" : nil
        }
        return Button {
            drawer = false
            model.open(item.feed)
        } label: {
            HStack(spacing: 7) {
                if let symbol { Image(systemName: symbol).font(.system(size: 12)).frame(width: 16) }
                Text(item.title).lineLimit(1)
                Spacer(minLength: 4)
                if item.count > 0 {
                    Text(String(item.count)).font(.system(size: 11)).monospacedDigit()
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
            }
            .font(.system(size: 13, weight: active ? .semibold : .regular))
            .padding(.horizontal, 8).frame(height: 28)
            .background(active ? PaletteRole.selected.swiftUI : .clear, in: RoundedRectangle(cornerRadius: 6))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).help(item.title)
        .accessibilityAddTraits(active ? .isSelected : [])
        .accessibilityIdentifier("youtube.feed." + item.feed)
    }

    // MARK: Videos

    private func pane(width: CGFloat, narrow: Bool) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            header(width: width, narrow: narrow)
            filters(width: width)
            if let playlists, let picker, picker.picking || !picks.isEmpty {
                PlaylistVideoControls(selection: picker, playlists: playlists, width: width, prefix: "youtube.videos") {
                    playlists.addVideos(picker, picker.ordered(in: picks), model.page?.title ?? "YouTube", $0)
                }.padding(.horizontal, 18).padding(.bottom, 8)
            }
            notice
            if let page = model.page, page.total > 0 {
                videos(page, width: width)
            } else {
                empty
            }
        }
    }

    private func header(width: CGFloat, narrow: Bool) -> some View {
        HStack(spacing: 10) {
            Button {
                if narrow { drawer.toggle() } else { model.set(\.railVisible, !(model.page?.prefs.railVisible ?? true)) }
            } label: { Image(systemName: "sidebar.left") }
                .buttonStyle(.plain).help("Channels and groups").accessibilityLabel("Channels and groups")
            if width >= 600, !model.isSearch, let title = model.page?.title {
                Text(title).font(.system(size: 17, weight: .semibold)).lineLimit(1).frame(maxWidth: 220, alignment: .leading)
                    .fixedSize(horizontal: true, vertical: false).accessibilityAddTraits(.isHeader)
            }
            TextField(width < 600 ? "Filter or search" : "Filter this list, Return searches YouTube", text: $model.text)
                .textFieldStyle(.roundedBorder).onSubmit(model.search)
                .browserFindTarget(.youtube).accessibilityIdentifier("youtube.search")
            Button(width < 600 ? "Go" : "Search YouTube", action: model.search)
                .disabled(model.text.trimmingCharacters(in: .whitespaces).isEmpty)
            Picker("View", selection: pref(\.viewMode)) {
                Image(systemName: "list.bullet").accessibilityLabel("List").tag("list")
                Image(systemName: "square.grid.2x2").accessibilityLabel("Grid").tag("grid")
            }.labelsHidden().pickerStyle(.segmented).fixedSize()
            if model.busy {
                ProgressView().controlSize(.small).frame(width: 18)
            } else {
                Button(action: model.reload) { Image(systemName: "arrow.clockwise") }
                    .buttonStyle(.plain).frame(width: 18).help("Refresh").accessibilityLabel("Refresh")
            }
            Menu {
                Button("Undo", action: model.undo).disabled(model.page?.canUndo != true)
                Button("Hide Keyword…") { hidingKeyword = true }.disabled(!writable)
            } label: { Image(systemName: "ellipsis") }
                .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden).fixedSize()
                .accessibilityLabel("YouTube options")
        }
        .padding(.horizontal, 18).padding(.top, 12).padding(.bottom, 8)
    }

    private static let sorts = [("for_me", "For Me"), ("newest", "Newest"), ("oldest", "Oldest"),
                                ("duration_asc", "Shortest"), ("duration_desc", "Longest"), ("viewed", "Viewed")]

    private func filters(width: CGFloat) -> some View {
        HStack(spacing: 10) {
            let status = Picker("Watch status", selection: pref(\.statusFilter)) {
                Text("Unwatched").tag("unwatched")
                Text("In Progress").tag("in_progress")
                Text("Viewed").tag("viewed")
                Text("All").tag("all")
            }.labelsHidden().fixedSize()
            if width >= 600 { status.pickerStyle(.segmented) } else { status.pickerStyle(.menu) }
            Menu("Filters") {
                Toggle("Hide Shorts", isOn: pref(\.hideShorts))
                Picker("Live & Premieres", selection: pref(\.liveMode)) {
                    Text("Separate").tag("separate")
                    Text("Hide").tag("hide")
                    Text("Mix").tag("inline")
                }
                Picker("Duration", selection: pref(\.durationFilter)) {
                    Text("All lengths").tag("any")
                    Text("Under 10 minutes").tag("quick_under10m")
                    Text("10 to 30 minutes").tag("standard10_to30m")
                    Text("Over 30 minutes").tag("deep_dive_over30m")
                }
            }.fixedSize()
            Spacer(minLength: 0)
            // A pop-up picker here was squeezed to its first letter. A menu takes
            // the width of its title.
            Menu("Sort: " + (Self.sorts.first { $0.0 == (model.page?.prefs.sortMode ?? "for_me") }?.1 ?? "For Me")) {
                Picker("Sort by", selection: pref(\.sortMode)) {
                    ForEach(Self.sorts, id: \.0) { Text($0.1).tag($0.0) }
                }.labelsHidden().pickerStyle(.inline)
            }.fixedSize()
        }
        .disabled(model.page == nil)
        .padding(.horizontal, 18).padding(.bottom, 10)
    }

    @ViewBuilder private var notice: some View {
        if model.page?.damaged == true {
            banner("Your local YouTube data could not be read. Changes are paused.")
        } else if model.isPrivate {
            banner("Private session. Account feeds are off, and nothing is saved. Search works without signing in.")
        } else if model.showsConnect {
            banner(model.page?.loaded == true ? "Not connected. These are the videos saved earlier."
                   : "Connect YouTube to see your subscriptions. Search works without it.") {
                Button("Connect YouTube…", action: model.connect)
            }
        } else if let note = model.page?.accountNote {
            banner(note)
        }
        if model.isSearch {
            banner("YouTube results for “\(model.searchQuery)”") {
                Button(model.page?.savedTopic == true ? "Remove Topic" : "Save Topic", action: model.toggleTopic)
                    .disabled(!writable)
            }
        }
    }

    private func banner(_ text: String, @ViewBuilder action: () -> some View = { EmptyView() }) -> some View {
        HStack(spacing: 12) {
            Text(text).font(.system(size: 13)).fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
            action()
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 8))
        .padding(.horizontal, 18).padding(.bottom, 10)
    }

    private var empty: some View {
        let waiting = model.busy || model.page == nil
        return VStack(spacing: 6) {
            Text(waiting ? "Loading videos…" : model.showsConnect ? "Discover videos" : "No matching videos")
                .font(.system(size: 17, weight: .semibold))
            if !waiting {
                Text(model.showsConnect ? "Enter a topic above to search YouTube."
                     : model.feed.hasPrefix("group:") ? "Add channels to this group from a video’s menu."
                     : "Try another filter or refresh the list.")
                    .foregroundStyle(PaletteRole.textMuted.swiftUI)
                // The filters can hide a whole page of a list that goes on.
                if model.canLoadMore { Button("Load More", action: model.showMore).padding(.top, 6) }
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func videos(_ page: YouTubeFeed, width: CGFloat) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                cards(page.items, page: page, width: width)
                if !page.live.isEmpty {
                    Text("Live & Premieres").font(.headline).accessibilityAddTraits(.isHeader)
                    cards(page.live, page: page, width: width)
                }
                if model.canShowMore || model.canLoadMore {
                    Button(model.canShowMore ? "Show More" : "Load More", action: model.showMore)
                        .disabled(model.busy && !model.canShowMore)
                        .frame(maxWidth: .infinity).padding(.vertical, 8)
                }
            }
            .padding(.horizontal, 18).padding(.bottom, 20)
        }
        // Another list starts from its top. The same one keeps its place behind the player.
        .id(model.feed)
    }

    @ViewBuilder private func cards(_ list: [YouTubeCard], page: YouTubeFeed, width: CGFloat) -> some View {
        let groups = page.navigation.filter { $0.section == "groups" }
        if page.prefs.viewMode == "grid" {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 230), spacing: 14, alignment: .top)], alignment: .leading, spacing: 16) {
                ForEach(list) { videoCard($0, groups: groups, grid: true, compact: true) }
            }
        } else {
            LazyVStack(spacing: 8) {
                ForEach(list) {
                    videoCard($0, groups: groups, grid: false, compact: width < 580)
                }
            }
        }
    }

    private var picker: PlaylistVideoSelection? {
        guard let playlists, !playlists.isPrivate, !model.isPrivate else { return nil }
        return playlists.youTubeSelection
    }

    private var picks: [PlaylistVideoPick] {
        guard let page = model.page else { return [] }
        return (page.items + page.live).map(PlaylistVideoPick.init)
    }

    private func videoCard(_ card: YouTubeCard, groups: [YouTubeFeedLink], grid: Bool, compact: Bool) -> some View {
        YouTubeCardView(card: card, model: model, groups: groups, grid: grid, compact: compact, writable: writable,
                        pick: PlaylistPickCard(selection: picker, row: PlaylistVideoPick(card), rows: { picks }))
    }

    private var writable: Bool { model.page?.writable == true }

    private func pref<Value>(_ key: WritableKeyPath<YouTubePrefs, Value>) -> Binding<Value> {
        Binding(get: { (model.page?.prefs ?? YouTubePrefs())[keyPath: key] }, set: { model.set(key, $0) })
    }
}

private struct YouTubeCardView: View {
    let card: YouTubeCard
    let model: YouTubePageModel
    let groups: [YouTubeFeedLink]
    let grid, compact, writable: Bool
    let pick: PlaylistPickCard
    @State private var hovering = false

    var body: some View {
        Group {
            if pick.picking {
                pick.decorate(Button { pick.activate {} } label: { content })
                    .buttonStyle(.plain)
            } else {
                content
                    .onTapGesture { pick.activate { model.play(card.url) } }
                    .accessibilityElement(children: .contain)
                    .accessibilityAction { model.play(card.url) }
            }
        }
        .contextMenu { menu }
        .accessibilityLabel(card.title)
        .accessibilityIdentifier("youtube.video." + card.id)
    }

    private var content: some View {
        let layout = grid ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8)) : AnyLayout(HStackLayout(spacing: 14))
        return layout {
            thumbnail.frame(width: grid ? nil : compact ? 128 : 176)
            VStack(alignment: .leading, spacing: 4) {
                Text(card.title).font(.system(size: 14, weight: .semibold)).lineLimit(2).help(card.title)
                    .frame(maxWidth: .infinity, alignment: .leading)
                HStack(spacing: 6) {
                    if let channel = card.channel {
                        if !pick.picking, let id = card.channelId {
                            Button(channel) { model.open("channel:" + id) }
                                .buttonStyle(.plain).foregroundStyle(PaletteRole.link.swiftUI).lineLimit(1)
                        } else {
                            Text(channel).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                        }
                    }
                    if !grid { details }
                }.font(.system(size: 12))
                if grid { details.font(.system(size: 12)) }
                if let reason = card.reason {
                    Text(reason).font(.system(size: 11)).lineLimit(1).help(reason)
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
                if !pick.picking { actions }
            }
        }
        .padding(8)
        .background(hovering ? PaletteRole.surfaceRaised.swiftUI : .clear, in: RoundedRectangle(cornerRadius: 10))
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
    }

    private var details: some View {
        Text([card.published, card.views].compactMap { $0 }.joined(separator: " · "))
            .foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
    }

    private var thumbnail: some View {
        Color.black.aspectRatio(16 / 9, contentMode: .fit)
            .overlay { YouTubeThumbnail(address: card.thumbnail) }
            .overlay(alignment: .bottomLeading) {
                if card.live { badge("LIVE") } else if card.premiere { badge("PREMIERE") } else if card.short { badge("SHORT") }
            }
            .overlay(alignment: .bottomTrailing) { if let length = card.length { badge(length) } }
            .overlay(alignment: .bottomLeading) {
                if let percent = card.percent {
                    GeometryReader { space in
                        PaletteRole.accent.swiftUI.frame(width: space.size.width * CGFloat(min(100, percent)) / 100)
                    }.frame(height: 3)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private func badge(_ text: String) -> some View {
        Text(text).font(.system(size: 11, weight: .semibold)).monospacedDigit().foregroundStyle(.white)
            .padding(.horizontal, 5).padding(.vertical, 2)
            .background(.black.opacity(0.8), in: RoundedRectangle(cornerRadius: 4)).padding(6)
    }

    private var actions: some View {
        HStack(spacing: 12) {
            action("Play", "play.fill") { pick.activate { model.play(card.url) } }
            action("Add to Up Next", "text.badge.plus") { model.enqueue(card) }
            mark("Watch Later", card.later ? "clock.fill" : "clock", "later", on: card.later)
            mark(card.viewed ? "Mark as Unviewed" : "Mark as Viewed", card.viewed ? "checkmark.circle.fill" : "checkmark.circle",
                 "viewed", on: card.viewed)
            mark("Favorite", card.starred ? "star.fill" : "star", "star", on: card.starred)
            mark("More Like This", card.taste > 0 ? "hand.thumbsup.fill" : "hand.thumbsup", "more", on: card.taste > 0)
            mark("Less Like This", card.taste < 0 ? "hand.thumbsdown.fill" : "hand.thumbsdown", "less", on: card.taste < 0)
            Menu { menu } label: { Image(systemName: "ellipsis").frame(width: 18, height: 22) }
                .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden).fixedSize()
                .accessibilityLabel("Video and channel options")
        }.font(.system(size: 13))
    }

    private func action(_ title: String, _ symbol: String, on: Bool = false, _ run: @escaping () -> Void) -> some View {
        Button(action: run) { Image(systemName: symbol).frame(width: 18, height: 22).contentShape(Rectangle()) }
            .buttonStyle(.plain).help(title).accessibilityLabel(title)
            .foregroundStyle(on ? PaletteRole.accent.swiftUI : PaletteRole.textMuted.swiftUI)
            .accessibilityAddTraits(on ? .isSelected : [])
    }

    private func mark(_ title: String, _ symbol: String, _ name: String, on: Bool) -> some View {
        action(title, symbol, on: on) { model.mark(card, name) }.disabled(!writable)
    }

    @ViewBuilder private var menu: some View {
        pick.menu
        if !pick.picking {
            Button("Play") { model.play(card.url) }
            Button("Add to Up Next") { model.enqueue(card) }
            Divider()
            if let id = card.channelId {
                Button("Open Channel Videos") { model.open("channel:" + id) }
                Button(card.pinned == true ? "Unpin Channel" : "Pin Channel") { model.channel(id, "pin") }.disabled(!writable)
                Button(card.muted == true ? "Show Channel" : "Hide Channel") { model.channel(id, "mute") }.disabled(!writable)
                Menu("Channel Groups") {
                    ForEach(groups) { group in
                        let name = String(group.feed.dropFirst("group:".count))
                        Toggle(group.title, isOn: Binding(get: { card.groups?.contains(name) == true },
                                                          set: { _ in model.channel(id, "group", group: name) }))
                    }
                }.disabled(!writable)
                Divider()
            }
            Button("Hide Video") { model.mark(card, "hide") }.disabled(!writable)
            Button("Copy Link") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(card.url, forType: .string)
            }
        }
    }
}

/// Pictures stay in memory: a private session leaves none on the disk.
private struct YouTubeThumbnail: View {
    let address: String?
    @State private var image: NSImage?

    private static let cache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 400
        return cache
    }()
    private static let session = URLSession(configuration: .ephemeral)

    static func allowed(_ address: String?) -> URL? {
        guard let address, let url = URL(string: address), url.scheme == "https", url.user == nil,
              let host = url.host?.lowercased(),
              ["ytimg.com", "ggpht.com", "googleusercontent.com"].contains(where: { host == $0 || host.hasSuffix("." + $0) })
        else { return nil }
        return url
    }

    var body: some View {
        ZStack {
            if let image {
                Image(nsImage: image).resizable().scaledToFill()
            } else {
                Image(systemName: "play.rectangle").font(.system(size: 22)).foregroundStyle(.white.opacity(0.4))
            }
        }
        .accessibilityHidden(true)
        .task(id: address) {
            guard let url = Self.allowed(address) else { image = nil; return }
            let key = url.absoluteString as NSString
            image = Self.cache.object(forKey: key)
            guard image == nil, let (data, _) = try? await Self.session.data(from: url), !Task.isCancelled,
                  let loaded = NSImage(data: data) else { return }
            Self.cache.setObject(loaded, forKey: key)
            image = loaded
        }
    }
}
