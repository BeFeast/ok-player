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
    private var seriesName: String? { kind == "Episode" && series?.isEmpty == false ? series : nil }
    private var number: String {
        guard let season, let episode else { return "Episode" }
        return "S\(season) E\(episode)"
    }
    var shelfTitle: String { seriesName ?? title }
    /// What a card says under the title: which episode, or the year.
    var shelfLine: String {
        seriesName == nil ? compactLine : [number, lengthLabel].filter { !$0.isEmpty }.joined(separator: " · ")
    }
    /// The episode's own name as well, where there is room for it.
    var shelfCredit: String {
        seriesName == nil ? creditLine : [number, title, lengthLabel].filter { !$0.isEmpty }.joined(separator: "   ·   ")
    }
    var shelfHelp: String { seriesName.map { "\($0) · \(number) · \(title)" } ?? title }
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
        titles = library.items
        return titles.map { PlaylistVideoPick($0) }
    }

    func picking(_ item: JellyfinTitle?) -> PlaylistPickCard {
        PlaylistPickCard(selection: shelfPicker, row: item.map { PlaylistVideoPick($0) }, rows: { shelfPicks })
    }

    func start(_ item: JellyfinTitle, fromBeginning: Bool = false) {
        // It plays from where it stands. Its page does not open for a moment first.
        if library.selection != item { library.glance(item) }
        if library.selection != item { library.selection = item }
        library.play(item, fromStart: fromBeginning, ready: play)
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

    @ViewBuilder func options(_ item: JellyfinTitle) -> some View {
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

    /// The files of a film that the library has several times.
    @ViewBuilder func titleFiles(_ item: JellyfinTitle) -> some View {
        let copies = library.copies(for: item)
        if !copies.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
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
                        .padding(.horizontal, 10).padding(.vertical, 7)
                        .background(PaletteRole.text.swiftUI.opacity(0.07), in: RoundedRectangle(cornerRadius: 4))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(item.id == copy.id ? .isSelected : [])
                    .disabled(library.busy)
                }
                Text("Each file keeps its own playback position.").font(.callout).foregroundStyle(.secondary)
            }
        }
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
