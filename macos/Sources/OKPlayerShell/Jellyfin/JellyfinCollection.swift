import AppKit
import SwiftUI

extension JellyfinTitle {
    var remaining: Double { max(0, duration - localStart) }
    var lengthLabel: String {
        let time = Int(ceil(remaining / 60))
        let length = time >= 60 ? "\(time / 60)h \(time % 60)m" : "\(time) min"
        return time == 0 ? "" : length + (localStart > 0 ? " left" : "")
    }
    var compactLine: String {
        if kind == "Episode" { return caption }
        return [year.map { String($0) } ?? "", lengthLabel].filter { !$0.isEmpty }.joined(separator: " · ")
    }
    /// The picture that stands for this title among films. A still from an episode does not tell
    /// which series it is, so there an episode has the cover and the name of its series; inside
    /// the series it keeps its own.
    var shelfCover: (id: String, tag: String?, artwork: Bool) {
        if kind == "Episode", let seriesPoster { return (seriesPoster.id, seriesPoster.artworkTag, true) }
        return (id, artworkTag, artwork)
    }
    private var show: String? { kind == "Episode" && series?.isEmpty == false ? series : nil }
    private var number: String {
        guard let season, let episode else { return "Episode" }
        return "S\(season) E\(episode)"
    }
    var shelfTitle: String { show ?? title }
    /// What a card says under the title: which episode, or the year.
    var shelfLine: String {
        show == nil ? compactLine : [number, lengthLabel].filter { !$0.isEmpty }.joined(separator: " · ")
    }
    /// The episode's own name as well, where there is room for it.
    var shelfCredit: String {
        show == nil ? creditLine : [number, title, lengthLabel].filter { !$0.isEmpty }.joined(separator: "   ·   ")
    }
    var shelfHelp: String { show.map { "\($0) · \(number) · \(title)" } ?? title }
    var creditLine: String {
        let first = kind == "Movie" ? year.map { String($0) } ?? "" : caption
        return [first, lengthLabel, genres?.prefix(2).joined(separator: " / ") ?? ""]
            .filter { !$0.isEmpty }.joined(separator: "   ·   ")
    }
    var playLabel: String { asksForVersion ? "Choose version" : (localStart > 0 ? "Resume" : "Play") }
}

extension JellyfinView {
    var shelfPicker: PlaylistVideoSelection? {
        guard let playlists, !playlists.isPrivate, library.playlistProfile != nil,
              !library.applyingVisibility else { return nil }
        return playlists.jellyfinSelection
    }

    var shelfPicks: [PlaylistVideoPick] {
        let titles: [JellyfinTitle]
        if library.searchTerm.isEmpty, library.shelf == .home, let hero = library.items.first {
            titles = [hero] + Array(library.continuing.dropFirst()) + (library.recent + library.newEpisodes).filter { $0.id != hero.id }
        } else {
            titles = library.items
        }
        return titles.map { PlaylistVideoPick($0) }
    }

    private func picking(_ item: JellyfinTitle) -> PlaylistPickCard {
        PlaylistPickCard(selection: shelfPicker, row: PlaylistVideoPick(item), rows: { shelfPicks })
    }

    func start(_ item: JellyfinTitle, fromBeginning: Bool = false) {
        library.selection = item
        library.play(item, fromStart: fromBeginning, ready: play)
    }

    @ViewBuilder func homeRows(_ width: CGFloat) -> some View {
        if let hero = library.items.first {
            spotlight(hero, width: width, detail: false)
            let more = Array(library.continuing.dropFirst())
            if !more.isEmpty {
                rail("Continue watching", items: more, width: width, horizontal: true)
            }
            let arrivals = library.recent.filter { $0.id != hero.id }
            if !arrivals.isEmpty {
                rail("Recently added", items: arrivals, width: width, horizontal: false)
            }
            let episodes = library.newEpisodes.filter { $0.id != hero.id }
            if !episodes.isEmpty {
                rail(library.newEpisodesTitle, items: episodes, width: width, horizontal: false)
            }
        }
    }

    private func rail(_ label: String, items: [JellyfinTitle], width: CGFloat, horizontal: Bool) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(label).font(.system(size: 18, weight: .semibold))
            ScrollView(.horizontal) {
                LazyHStack(alignment: .top, spacing: 16) {
                    ForEach(items) { item in
                        if horizontal {
                            let pick = picking(item)
                            pick.decorate(Button { pick.activate { library.selection = item } } label: {
                                HStack(spacing: 13) {
                                    poster(item).frame(width: 60, height: 90)
                                    VStack(alignment: .leading, spacing: 6) {
                                        Text(item.shelfTitle).font(.headline).lineLimit(2)
                                        Text(item.shelfTitle != item.title ? item.shelfLine
                                             : item.lengthLabel.isEmpty ? item.caption : item.lengthLabel)
                                            .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
                                        if item.localStart > 0 { WatchedBar(fraction: item.progress) }
                                    }
                                    Spacer(minLength: 0)
                                }.frame(width: min(318, max(220, width * 0.31)), alignment: .leading)
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain).help(item.shelfHelp))
                            .contextMenu { options(item) }
                        } else { tile(item).frame(width: min(168, max(124, width * 0.148))) }
                    }
                }.scrollTargetLayout().padding(.vertical, 3)
            }
            .railKeepsPlace(of: items.map(\.id))
        }
    }

    func posterGrid(_ width: CGFloat) -> some View {
        let cell = GridItem(.adaptive(minimum: width > 1000 ? 158 : 128, maximum: 195), spacing: 16)
        return LazyVGrid(columns: [cell], alignment: .leading, spacing: 20) {
            ForEach(library.items) { item in tile(item) }
        }
        .scrollTargetLayout()
    }

    /// `own`: the picture of the item itself, on its own page.
    func poster(_ item: JellyfinTitle, own: Bool = false) -> some View {
        let cover = own ? (id: item.id, tag: item.artworkTag, artwork: item.artwork) : item.shelfCover
        return Rectangle().fill(PaletteRole.surfaceRaised.swiftUI)
            .aspectRatio(2.0 / 3.0, contentMode: .fit)
            .overlay {
                if cover.artwork, let image = library.posters[cover.id] {
                    Image(nsImage: image).resizable().scaledToFill()
                } else {
                    VStack(spacing: 8) {
                        Image(systemName: "film").font(.title2)
                        Text(own ? item.title : item.shelfTitle).font(.headline).lineLimit(4).multilineTextAlignment(.center)
                    }.foregroundStyle(PaletteRole.textMuted.swiftUI).padding(10)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            .jellyfinPoster(library, id: cover.id, tag: cover.tag, artwork: cover.artwork) {
                library.posterAppeared(item, own: own)
            }
            .accessibilityHidden(true)
    }

    private func tile(_ item: JellyfinTitle) -> some View {
        JellyfinTile(item: item, cover: poster(item), pick: picking(item),
                    select: { library.selection = item }, launch: { start(item) })
            .contextMenu { options(item) }
    }

    @ViewBuilder private func options(_ item: JellyfinTitle) -> some View {
        let pick = picking(item)
        pick.menu
        if !pick.picking {
            Button(item.playLabel) { start(item) }
            if item.localStart > 0 { Button("Play from Beginning") { start(item, fromBeginning: true) } }
            Button("Show Details") { library.selection = item }
            Button("Play Next") { library.queueNext(item) }
            if let target = library.removalTarget(item) {
                Divider()
                Button("Remove from Continue Watching") { library.removeFromContinue(item, target: target) }
            }
        }
    }

    func shortlist(_ width: CGFloat) -> some View {
        let count = width < 545 ? 1 : 3
        return LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 22), count: count),
                         alignment: .leading, spacing: 22) {
            ForEach(library.items) { item in
                let pick = picking(item)
                VStack(alignment: .center, spacing: 7) {
                    pick.decorate(Button { pick.activate { library.selection = item } } label: {
                        poster(item).frame(maxWidth: min(188, max(138, width * 0.17)))
                    }.buttonStyle(.plain).accessibilityLabel(item.shelfHelp))
                    Text(item.shelfTitle).font(.title3.bold()).lineLimit(1)
                    TimelineView(.everyMinute) { clock in
                        let end = clock.date.addingTimeInterval(item.remaining)
                        Text("Ends at \(end.formatted(date: .omitted, time: .shortened))")
                            .font(.headline).foregroundStyle(PaletteRole.link.swiftUI)
                    }
                    Text(item.shelfCredit).font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                    HStack(spacing: 12) {
                        Button { start(item) } label: { Label(item.playLabel, systemImage: "play.fill") }
                            .controlSize(.large)
                        let held = library.keep == item.id
                        Button {
                            library.keep = held ? nil : item.id
                        } label: {
                            Image(systemName: held ? "pin.fill" : "pin")
                                .font(.system(size: 15)).foregroundStyle(held ? PaletteRole.link.swiftUI : PaletteRole.text.swiftUI)
                                .frame(width: 26, height: 28)
                        }.buttonStyle(.plain)
                            .accessibilityLabel(held ? "Unpin" : "Keep this movie")
                            .help(held ? "Unpin" : "Keep this movie while shuffling the others")
                    }.padding(.top, 3).disabled(pick.picking)
                }.frame(maxWidth: .infinity).contextMenu { options(item) }
            }
        }
    }

    func details(_ item: JellyfinTitle, width: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 18) {
            let movie = item.kind == "Movie"
            if movie { movieHeader(item, width: width) } else { spotlight(item, width: width, detail: true) }
            let copies = library.copies(for: item)
            if !copies.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Files").font(.headline)
                    ForEach(Array(copies.enumerated()), id: \.element.id) { index, copy in
                        HistoryButton("copy:" + copy.id, action: { library.selection = copy }) {
                            HStack(spacing: 10) {
                                Image(systemName: item.id == copy.id ? "checkmark.circle.fill" : "circle")
                                    .foregroundStyle(PaletteRole.accent.swiftUI)
                                Text("File \(index + 1)").fontWeight(.medium)
                                if let format = copy.container { Text(format.uppercased()).font(.caption.bold()) }
                                Text(copy.lengthLabel).foregroundStyle(.secondary)
                                Spacer(minLength: 0)
                            }
                            .padding(.horizontal, 12).padding(.vertical, 9)
                            .background(PaletteRole.surface.swiftUI, in: RoundedRectangle(cornerRadius: 8))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(item.id == copy.id ? .isSelected : [])
                        .disabled(library.busy)
                    }
                    Text("Each file keeps its own playback position.").font(.callout).foregroundStyle(.secondary)
                }
            }
            if !movie {
                HStack {
                    Button { library.queueNext(item) } label: {
                        Label("Play Next", systemImage: "text.insert")
                    }
                    .disabled(library.busy || (library.multipleSources && library.chosen == nil))
                    if library.isUpNext(item) { Text("Up next").foregroundStyle(.secondary) }
                }
            }
            if let catalog, let inspectLocal, !library.privateSession, item.kind == "Movie", item.filmHint != nil {
                JellyfinLocalAlternatives(item: item, catalog: catalog, inspect: inspectLocal)
            }
            if library.details != nil {
                JellyfinMatchButton(library: library, item: item, play: play, openSeparate: openSeparate)
            } else if library.detailsFailed {
                Button("Retry movie details") { library.loadDetails(item) }
            }
            if !library.versions.isEmpty {
                Text("Choose a version").font(.title2.bold())
                Text("Each version keeps its own position in OK Player.")
                ForEach(library.versions) { version in
                    Button {
                        library.play(item, version: version, ready: play)
                    } label: { Label(version.label, systemImage: "play.fill") }
                    .disabled(library.busy)
                }
            }
            if !movie, let overview = item.overview, !overview.isEmpty {
                Text(overview).font(.system(size: 15)).lineSpacing(4)
                    .frame(maxWidth: 690, alignment: .leading).textSelection(.enabled)
            }
            if let page = library.details {
                MovieCredits(page: page, width: width,
                             trailer: openSeparate == nil ? nil : { openTrailer($0) }) { chapter in
                    library.play(item, chapter: chapter, ready: play)
                }.id(page.key)
                similarMovies(item, width: width)
            }
            Label(library.reportingSummary, systemImage: library.syncEnabled ? "arrow.triangle.2.circlepath" : "lock")
                .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
        }.onAppear { library.loadDetails(item) }
            .padding(.horizontal, width < 665 ? 14 : 24).padding(.bottom, 32)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func spotlight(_ item: JellyfinTitle, width: CGFloat, detail: Bool) -> some View {
        let compact = width < 665
        let inset: CGFloat = compact ? 16 : 30
        let height: CGFloat = compact ? 220 : min(355, max(244, width * 0.28))
        let dark = Color(nsColor: PaletteRole.canvas.overVideo)
        let wide = library.backdrops[item.id]
        let pick = picking(item)
        let cover = detail ? (id: item.id, tag: item.artworkTag, artwork: item.artwork) : item.shelfCover
        return ZStack(alignment: .leading) {
            GeometryReader { area in
                ZStack(alignment: .trailing) {
                    dark
                    if let wide {
                        Image(nsImage: wide).resizable().scaledToFill()
                            .frame(width: area.size.width * 0.75, height: area.size.height).clipped()
                        LinearGradient(stops: [.init(color: dark, location: 0.25),
                                               .init(color: dark.opacity(0.84), location: 0.42),
                                               .init(color: dark.opacity(0.06), location: 0.77)],
                                       startPoint: .leading, endPoint: .trailing)
                    } else {
                        if cover.artwork, let image = library.posters[cover.id] {
                            Image(nsImage: image).resizable().scaledToFill()
                                .frame(width: area.size.width, height: area.size.height).clipped()
                                .blur(radius: 42).opacity(0.38)
                        }
                        poster(item, own: detail).frame(width: min((height - 34) * 2 / 3, width * 0.27))
                            .shadow(radius: 14, y: 6).padding(.trailing, inset)
                    }
                }
            }
            VStack(alignment: .leading, spacing: compact ? 9 : 12) {
                HStack(spacing: 6) {
                    if item.favorite == true { Image(systemName: "heart.fill") }
                    Text(detail ? item.kind.uppercased() : (library.continuing.contains(item) ? "PICK UP WHERE YOU LEFT OFF" : "RECENTLY ADDED"))
                        .tracking(1.6)
                }.font(.system(size: 10, weight: .bold)).foregroundStyle(.white.opacity(0.8)).lineLimit(1)
                Text(detail ? item.title : item.shelfTitle).font(.system(size: compact ? 25 : min(44, width * 0.04), weight: .bold))
                    .lineLimit(2).minimumScaleFactor(0.72)
                Text(detail ? item.creditLine : item.shelfCredit).font(.system(size: 13, weight: .medium)).lineLimit(1)
                    .foregroundStyle(.white.opacity(0.85))
                if item.localStart > 0 && item.duration > 0 && (!detail || !library.multipleSources) {
                    WatchedBar(fraction: item.progress).frame(maxWidth: 245)
                    if detail && !library.multipleSources {
                        Text("\(Int(ceil((item.duration - item.localStart) / 60))) min left").font(.caption)
                    }
                }
                HStack(spacing: 12) {
                    if !detail && pick.picking {
                        Button { pick.activate {} } label: {
                            Label(pick.label, systemImage: pick.picked ? "checkmark.circle.fill" : "circle")
                        }
                        .accessibilityAddTraits(pick.picked ? .isSelected : [])
                    } else if library.busy {
                        ProgressView().controlSize(.small)
                    } else if detail && library.multipleSources && library.chosen == nil && !library.movieVersions.isEmpty {
                        Text("Choose a version below").font(.callout)
                    } else if !detail || library.versions.isEmpty {
                        Button { if detail { start(item) } else { pick.activate { start(item) } } } label: {
                            let retry = detail && library.failedPlay == item.id
                            let label = detail && library.details != nil && library.multipleSources ? "Play" : item.playLabel
                            Label(retry ? "Retry Connection" : label, systemImage: retry ? "arrow.clockwise" : "play.fill")
                                .font(.system(size: 14, weight: .semibold))
                                .padding(.horizontal, 18).frame(height: 36)
                                .foregroundStyle(dark).background(.white, in: Capsule())
                        }
                        .buttonStyle(.plain).help(library.reportingSummary)
                    }
                    if detail && !library.multipleSources && item.localStart > 0 && library.versions.isEmpty {
                        Button { start(item, fromBeginning: true) } label: {
                            Image(systemName: "arrow.counterclockwise.circle").font(.title2)
                        }.buttonStyle(.plain).help("Play from Beginning").accessibilityLabel("Play from Beginning")
                            .disabled(library.busy)
                    } else if !detail && !pick.picking {
                        Button { pick.activate { library.selection = item } } label: {
                            Image(systemName: "info.circle").font(.title2)
                        }.buttonStyle(.plain).accessibilityLabel("Show details")
                        if let target = library.removalTarget(item) {
                            Button { library.removeFromContinue(item, target: target) } label: {
                                Image(systemName: "minus.circle").font(.title2)
                                    .frame(width: 24, height: 28).contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .help("Remove from Continue Watching on this Mac. Keep the saved position.")
                            .accessibilityLabel("Remove from Continue Watching")
                            .accessibilityIdentifier("jellyfin.continue.remove")
                        }
                    }
                }.padding(.top, 3)
            }
            .foregroundStyle(.white)
            .frame(maxWidth: max(184, width * (compact ? 0.51 : 0.49)), alignment: .leading)
            .padding(.horizontal, inset)
        }
        .frame(height: height).clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .onAppear { library.loadBackdrop(item) }
        .contextMenu { if !detail { options(item) } }
    }
}

private struct JellyfinTile<Cover: View>: View {
    let item: JellyfinTitle
    let cover: Cover
    let pick: PlaylistPickCard
    let select: () -> Void
    let launch: () -> Void
    @State private var hovering = false

    var body: some View {
        pick.decorate(Button { pick.activate(or: select) } label: {
            VStack(alignment: .leading, spacing: 5) {
                cover.overlay(alignment: .bottom) {
                    if item.localStart > 0 && item.duration > 0 {
                        WatchedBar(fraction: item.progress).padding(8)
                            .background(LinearGradient(colors: [.clear, .black.opacity(0.8)],
                                                       startPoint: .top, endPoint: .bottom))
                    }
                }
                .overlay(alignment: .topLeading) {
                    if let others = item.copies, !others.isEmpty {
                        Text("\(others.count + 1) files").font(.caption.bold())
                            .foregroundStyle(.white).padding(.horizontal, 7).padding(.vertical, 4)
                            .background(.black.opacity(0.75), in: Capsule()).padding(8)
                    }
                }
                .clipShape(RoundedRectangle(cornerRadius: 9))
                Text(item.shelfTitle).font(.system(size: 13, weight: .semibold)).lineLimit(1)
                HStack(spacing: 4) {
                    if item.favorite == true { Image(systemName: "heart.fill") }
                    if item.played == true { Image(systemName: "checkmark.circle") }
                    Text(item.shelfLine).lineLimit(1)
                }.font(.caption).foregroundStyle(PaletteRole.textMuted.swiftUI)
            }.contentShape(Rectangle())
        }
        .buttonStyle(.plain))
        .overlay(alignment: .topTrailing) {
            if hovering && !pick.picking {
                Button { pick.activate(or: launch) } label: {
                    Image(systemName: "play.fill").foregroundStyle(.black)
                        .frame(width: 32, height: 32).background(.white, in: Circle()).shadow(radius: 5)
                }.buttonStyle(.plain).padding(8).accessibilityLabel(item.playLabel)
            }
        }
        .onHover { hovering = $0 }
        .help(item.shelfHelp)
        .historyBounds("jellyfin.shelf.video:" + item.id, action: { pick.activate(or: select) })
        .accessibilityAction(named: Text(pick.picking ? pick.label : item.playLabel)) {
            if pick.picking { pick.toggle() } else { launch() }
        }
    }
}
