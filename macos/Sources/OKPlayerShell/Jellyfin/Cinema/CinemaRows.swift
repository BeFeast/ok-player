import AppKit
import SwiftUI

/// What the pointer does to the rows and cards of the Library. Resting on one puts it on the screen.
struct CinemaActions {
    let show, open, play: (CinemaRow) -> Void
}

/// The pointer has to rest for a moment, and rows that slide under a pointer that does not move pick nothing.
private struct CinemaDwell: ViewModifier {
    let hovering: Binding<Bool>
    let show: () -> Void
    @State private var wait: Task<Void, Never>?
    /// Where the pointer was when the first row met it. Only a move from there picks.
    @MainActor private static var last = NSEvent.mouseLocation

    func body(content: Content) -> some View {
        content
            .onContinuousHover { phase in
                guard case .active = phase else {
                    hovering.wrappedValue = false
                    wait?.cancel()
                    wait = nil
                    return
                }
                hovering.wrappedValue = true
                let place = NSEvent.mouseLocation
                guard place != Self.last else { return }
                Self.last = place
                guard wait == nil else { return }
                wait = Task { @MainActor in
                    guard (try? await Task.sleep(for: .milliseconds(120))) != nil else { return }
                    show()
                }
            }
            .onDisappear { wait?.cancel() }
    }
}

private extension View {
    func cinemaDwell(_ hovering: Binding<Bool>, show: @escaping () -> Void) -> some View {
        modifier(CinemaDwell(hovering: hovering, show: show))
    }
}

/// One line of a list: a small cover, the name, and how long it takes as a ribbon.
struct CinemaRowView: View {
    let library: JellyfinLibrary
    let row: CinemaRow
    let actions: CinemaActions
    var copies = 1
    var pick = PlaylistPickCard(selection: nil, row: nil, rows: { [] })
    @State private var hovering = false
    @Environment(\.colorScheme) private var scheme

    /// The whole width of the ribbon is three hours.
    static let longest: Double = 3 * 60 * 60

    private var shown: Bool {
        if let album = library.musicGrid, library.folders.count > 1, album !== library.directory {
            return library.directory?.node.id == row.id
        }
        return (library.selection?.id ?? library.cinema.node?.id) == row.id
    }

    private var inList: Bool { row.node != nil }
    private var caption: DirectoryCaption? { row.node.map { DirectoryCaption($0) } }
    private var name: String {
        if let name = row.name { return name }
        if let caption { return caption.title }
        return row.video.map { library.directory == nil || $0.kind == "Episode" ? $0.shelfTitle : $0.title } ?? ""
    }
    private var line: String {
        if let video = row.video, video.kind == "Movie" {
            return [video.year.map { String($0) }, video.rating.map { "★ " + $0.formatted(.number.precision(.fractionLength(1))) }]
                .compactMap { $0 }.joined(separator: " · ")
        }
        if let why = row.why {
            // The time that is left stands at the end of the row.
            return left == nil ? why : why.components(separatedBy: " · ").filter { !$0.hasSuffix(" left") }.joined(separator: " · ")
        }
        if !opens { return row.node?.kind == "Photo" ? "Preview unavailable" : "Playback unavailable" }
        if let caption, caption.title != caption.original { return caption.original }
        if let node = row.node, node.video == nil {
            return [node.musicArtist, node.year.map { String($0) }].compactMap { $0 }.joined(separator: " · ")
        }
        return row.video.map { inList ? caption?.detail ?? "" : $0.shelfLine } ?? ""
    }
    private var length: Double { row.video?.duration ?? row.node?.duration ?? 0 }
    private var left: Double? { row.video.flatMap { $0.localStart > 0 ? $0.remaining : nil } }
    private var opens: Bool { row.node?.canOpenInDirectory != false }
    private var canPlay: Bool { row.video != nil || row.node?.kind == "MusicAlbum" }

    var body: some View {
        let lit = library.cinema.light.lit(dark: scheme == .dark)
        HistoryButton("entry:" + row.id, owner: row.node, action: { pick.activate { actions.open(row) } }) {
            HStack(spacing: 12) {
                if pick.picking {
                    pick.mark.opacity(row.video == nil ? 0 : 1)
                        .historyBounds((pick.picked ? "directory.picked:" : "directory.unpicked:") + row.id)
                }
                cover
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 5) {
                        Text(name).font(.system(size: 15, weight: shown ? .semibold : .regular)).lineLimit(1)
                        if copies > 1 {
                            Text("\(copies) files").font(.system(size: 11, weight: .medium))
                                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                        }
                        if row.video?.favorite == true { Image(systemName: "heart.fill").font(.system(size: 10)) }
                        if row.video?.played == true, left == nil { Image(systemName: "checkmark").font(.system(size: 10, weight: .semibold)) }
                    }
                    if !line.isEmpty {
                        Text(line).font(.system(size: 12)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                            .lineLimit(1).truncationMode(.middle)
                    }
                    if length > 0 { ribbon(lit) }
                }
                Spacer(minLength: 0)
                Group {
                    if let left { Text((CinemaText.span(left) ?? "") + " left") }
                    else if length > 0 { Text(CinemaText.span(length) ?? "") }
                    else if row.node?.folder == true { Image(systemName: "chevron.right").font(.system(size: 11)) }
                }
                .font(.system(size: 13)).monospacedDigit().foregroundStyle(PaletteRole.textMuted.swiftUI).fixedSize()
                .opacity(canPlay && hovering && !pick.picking ? 0 : 1)
            }
            .padding(.horizontal, 8).padding(.vertical, 4).frame(maxWidth: .infinity, minHeight: 56, alignment: .leading)
            .background(PaletteRole.text.swiftUI.opacity(shown || pick.picked ? 0.1 : hovering ? 0.06 : 0),
                        in: RoundedRectangle(cornerRadius: 4))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).disabled(!opens)
        .overlay(alignment: .trailing) {
            if canPlay && hovering && !pick.picking {
                HistoryButton((row.node?.kind == "MusicAlbum" ? "music.play:" : "row.play:") + row.id,
                              action: { actions.play(row) }) { CinemaPlayMark(playing: playing) }
                    .buttonStyle(.plain).padding(.trailing, 12)
                    .accessibilityLabel("Play " + name).help("Play " + name)
            }
        }
        .cinemaDwell($hovering) { if !pick.picking { actions.show(row) } }
        .accessibilityLabel([name, line].filter { !$0.isEmpty }.joined(separator: ", "))
        .accessibilityAddTraits(shown ? .isSelected : [])
        .help(row.video?.shelfHelp ?? name)
    }

    private var playing: Bool { library.musicAlbum?.id == row.id && !library.musicPaused }

    private func ribbon(_ lit: Color) -> some View {
        GeometryReader { space in
            let width = space.size.width * min(1, length / Self.longest)
            ZStack(alignment: .leading) {
                Rectangle().fill(PaletteRole.text.swiftUI.opacity(0.13)).frame(width: max(4, width))
                if left != nil {
                    Rectangle().fill(lit).frame(width: max(3, width * (row.video?.progress ?? 0)))
                }
            }
        }
        .frame(height: 3).padding(.top, 3).accessibilityHidden(true)
    }

    private var cover: some View {
        let video = row.video
        let asShelf = row.node == nil
        let cover = video.map { asShelf ? $0.shelfCover : (id: $0.id, tag: $0.artworkTag, artwork: $0.artwork) }
            ?? (id: row.id, tag: row.node?.artworkTag, artwork: row.node?.artwork == true)
        return ZStack {
            Color(red: 0.094, green: 0.094, blue: 0.094)
            if cover.artwork, let image = library.posters[cover.id] {
                Image(nsImage: image).resizable().scaledToFill().frame(width: 48, height: 48)
            } else if let node = row.node, node.video == nil {
                Image(systemName: node.symbol).font(.system(size: 17)).foregroundStyle(.white.opacity(0.7))
            } else {
                Text(name.prefix(1)).font(.system(size: 16, weight: .semibold)).foregroundStyle(.white.opacity(0.85))
            }
        }
        .frame(width: 48, height: 48).clipped()
        .jellyfinPoster(library, id: cover.id, tag: cover.tag, artwork: cover.artwork) {
            if let node = row.node {
                if node.kind == "MusicAlbum" { library.albumAppeared(node) } else { library.directoryArtworkAppeared(node) }
                // A shelf can name an entry of a list that is not the open one.
                if let video { library.posterAppeared(video, own: true) }
            } else if let video { library.posterAppeared(video) }
        }
        .accessibilityHidden(true)
    }
}

struct CinemaPlayMark: View {
    var playing = false
    var body: some View {
        Image(systemName: playing ? "pause.fill" : "play.fill").font(.system(size: 13, weight: .bold))
            .foregroundStyle(Color(white: 0.1)).frame(width: 32, height: 32)
            .background(Color(red: 0.96, green: 0.95, blue: 0.94), in: RoundedRectangle(cornerRadius: 4))
            .contentShape(Rectangle())
    }
}

/// The first row of a shelf brings the name of the shelf along, so that a list which goes to that row shows both.
struct CinemaShelfStart<Row: View>: View {
    let shelf: CinemaShelf
    let row: CinemaRow
    @ViewBuilder let content: () -> Row

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if !shelf.title.isEmpty, shelf.rows.first?.id == row.id { CinemaShelfHeading(shelf: shelf) }
            content()
        }
    }
}

/// The name of a shelf, and when the last title of it would end.
struct CinemaShelfHeading: View {
    let shelf: CinemaShelf
    private var longest: Double { shelf.rows.compactMap { $0.video.flatMap { $0.kind == "Movie" ? $0.remaining : nil } }.max() ?? 0 }

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(shelf.title).font(.system(size: 15, weight: .semibold)).accessibilityAddTraits(.isHeader)
            Spacer(minLength: 8)
            if longest > 0, shelf.title != "Watched" {
                TimelineView(.everyMinute) { clock in
                    Text("all end by " + CinemaText.end(after: longest, from: clock.date))
                        .font(.system(size: 13)).foregroundStyle(PaletteRole.textMuted.swiftUI).monospacedDigit()
                }
            }
        }
        .padding(.horizontal, 8).padding(.top, 16).padding(.bottom, 6)
    }
}

/// A card of the overview, always as wide as a screen. A square cover stands on a plate of its own colour.
struct CinemaCard: View {
    let library: JellyfinLibrary
    let row: CinemaRow
    let actions: CinemaActions
    @State private var hovering = false
    @Environment(\.colorScheme) private var scheme

    private var name: String { row.name ?? row.video?.shelfTitle ?? row.node?.title ?? "" }
    private var shown: Bool { (library.selection?.id ?? library.cinema.node?.id) == row.id }

    var body: some View {
        HistoryButton("card:" + row.id, action: { actions.open(row) }) {
            VStack(alignment: .leading, spacing: 2) {
                Color.clear.aspectRatio(16 / 9, contentMode: .fit)
                    .overlay { picture }
                    .clipped()
                    .overlay(alignment: .bottom) {
                        if shown {
                            Rectangle().fill(library.cinema.light.lit(dark: scheme == .dark)).frame(height: 3)
                        }
                    }
                    .overlay(alignment: .bottomTrailing) { if hovering { CinemaPlayMark().hidden().padding(8) } }
                Text(name).font(.system(size: 13, weight: .medium)).lineLimit(1).padding(.top, 6)
                Text(row.why ?? "").font(.system(size: 12)).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .overlay(alignment: .top) {
            Color.clear.aspectRatio(16 / 9, contentMode: .fit).allowsHitTesting(false)
                .overlay(alignment: .bottomTrailing) {
                    if hovering {
                        HistoryButton("card.play:" + row.id, action: { actions.play(row) }) { CinemaPlayMark() }
                            .buttonStyle(.plain).padding(8).accessibilityLabel("Play " + name).help("Play " + name)
                    }
                }
        }
        .cinemaDwell($hovering) { actions.show(row) }
        .help(row.video?.shelfHelp ?? name)
        .onAppear {
            if row.node == nil { library.cinema.tile(row.id) } else if let album = row.node { library.arrivalAppeared(album) }
        }
    }

    @ViewBuilder private var picture: some View {
        if let album = row.node {
            let light = library.cinema.covers[album.id] ?? CinemaLight.dim
            HStack(spacing: 0) {
                if let image = library.posters[album.id] {
                    Image(nsImage: image).resizable().aspectRatio(1, contentMode: .fit).layoutPriority(1)
                }
                Text(album.musicArtist ?? album.title).font(.system(size: 13, weight: .medium)).foregroundStyle(.white)
                    .lineLimit(3).padding(12).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
            .background(light.spine)
            .jellyfinPoster(library, id: album.id, tag: album.artworkTag, artwork: album.artwork == true) {
                library.arrivalAppeared(album)
            }
        } else if let tile = library.cinema.tiles[row.id] {
            if tile.aspect >= 1.3 { CinemaFrame(picture: tile) }
            else {
                HStack(spacing: 0) {
                    Image(decorative: tile.image, scale: 1).resizable().aspectRatio(tile.aspect, contentMode: .fit).layoutPriority(1)
                    Text(name).font(.system(size: 13, weight: .medium)).foregroundStyle(.white)
                        .lineLimit(4).padding(12).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                }
                .background(tile.light.spine)
            }
        } else if library.cinema.bare.contains(row.id) {
            CinemaTitleCard(title: name, size: 16)
        } else {
            PaletteRole.text.swiftUI.opacity(0.07)
        }
    }
}
