import SwiftUI

/// Lines about a file, two or three beside each other.
struct CinemaFacts: View {
    let facts: [MediaFact]

    var body: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: facts.count > 4 ? 218 : 120), spacing: 18, alignment: .topLeading)],
                  alignment: .leading, spacing: 10) {
            ForEach(facts, id: \.self) { fact in
                VStack(alignment: .leading, spacing: 1) {
                    Text(fact.name).font(.system(size: 12)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                    Text(fact.value).font(.system(size: 14)).monospacedDigit().textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .accessibilityElement(children: .combine)
            }
        }
        .historyBounds("cinema.facts")
    }
}

extension JellyfinView {
    /// What the title is about. A begun one comes without it, and its details have it.
    func cinemaOverview(_ item: JellyfinTitle) -> String? {
        item.overview ?? (library.selection?.id == item.id ? library.details?.overview : nil)
    }

    /// Year, length, certificate and scores. `underSeries`: the series stands above, so the episode has its name here.
    func cinemaLine(_ item: JellyfinTitle, underSeries: Bool = false) -> String {
        let page = library.selection?.id == item.id ? library.details : nil
        let score = page?.community ?? item.rating
        var parts: [String?]
        if item.kind == "Episode" {
            let number = item.season.flatMap { season in item.episode.map { "S\(season) E\($0)" } }
            parts = underSeries ? [number, item.title] : [item.series, number]
        } else { parts = [item.year.map { String($0) }] }
        parts += [CinemaText.span(item.duration), page?.certificate]
        if let score { parts.append("★ " + score.formatted(.number.precision(.fractionLength(1)))) }
        if let critic = page?.critic { parts.append("Critics \(Int(critic.rounded()))%") }
        return parts.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func cinemaPlayLabel(_ item: JellyfinTitle) -> String {
        if library.failedPlay == item.id { return "Retry Connection" }
        if library.selection?.id == item.id && library.multipleSources { return "Play" }
        if item.localStart > 0 { return "Resume " + (LocalEditionText.clock(item.localStart) ?? "") }
        return item.playLabel
    }

    func cinemaEnd(_ item: JellyfinTitle) -> some View {
        TimelineView(.everyMinute) { clock in
            if item.duration > 0, !library.multipleSources || library.chosen != nil || library.selection?.id != item.id {
                let end = CinemaText.end(after: item.remaining, from: clock.date)
                Text(item.localStart > 0 ? "\(CinemaText.span(item.remaining) ?? "") left, ends at \(end)" : "Ends at \(end)")
                    .font(.system(size: 14)).monospacedDigit().foregroundStyle(PaletteRole.textMuted.swiftUI)
                    .lineLimit(1)
            }
        }
    }

    /// Play, and from the beginning when it was begun. An unanswered question for the version comes first.
    @ViewBuilder func cinemaPlay(_ item: JellyfinTitle, narrow: Bool = false, mirrored: Bool = false) -> some View {
        let here = library.selection?.id == item.id
        let retry = library.failedPlay == item.id
        let asks = here && library.multipleSources && library.chosen == nil && !library.movieVersions.isEmpty
        if asks {
            Text("Choose a version below").font(.callout)
        } else if !here || library.versions.isEmpty {
            if mirrored { cinemaRestart(item, narrow: narrow) }
            HistoryButton("cinema.play", action: { start(item) }) {
                Label(cinemaPlayLabel(item), systemImage: retry ? "arrow.clockwise" : "play.fill").cinemaPlate(primary: true)
            }
            .disabled(library.busy).help(library.reportingSummary)
            if !mirrored { cinemaRestart(item, narrow: narrow) }
        }
        if library.busy && here { ProgressView().controlSize(.small) }
    }

    @ViewBuilder private func cinemaRestart(_ item: JellyfinTitle, narrow: Bool) -> some View {
        if item.localStart > 0 && !(library.selection?.id == item.id && library.multipleSources) {
            Button { start(item, fromBeginning: true) } label: {
                Group {
                    if narrow { Image(systemName: "arrow.counterclockwise") } else { Text("Play from beginning") }
                }.cinemaPlate()
            }
            .disabled(library.busy).help("Play from Beginning").accessibilityLabel("Play from Beginning")
        }
    }

    /// Version, sound and subtitles. They are the same choices as in the player, and Play takes them along.
    @ViewBuilder func cinemaTracks(_ item: JellyfinTitle) -> some View {
        if library.selection?.id == item.id, !library.movieVersions.isEmpty {
            VStack(alignment: .leading, spacing: 14) {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 270), spacing: 18, alignment: .topLeading)],
                          alignment: .leading, spacing: 10) {
                    if library.movieVersions.count > 1 {
                        CinemaMenu(name: "Version", value: library.chosen.map { $0.name ?? $0.label } ?? "Choose a version") {
                            Picker("Version", selection: $library.selectedVersion) {
                                ForEach(library.movieVersions) { version in
                                    Text(version.name ?? version.label).tag(Optional(version.id))
                                }
                            }.pickerStyle(.inline).labelsHidden()
                        }
                    }
                    if let version = library.chosen {
                        if let audio = version.audio, !audio.isEmpty {
                            CinemaMenu(name: "Audio track", value: audio.count == 1 ? audio[0].label
                                       : audio.first { $0.index == library.audioIndex }?.label ?? "Automatic") {
                                Picker("Audio track", selection: $library.audioIndex) {
                                    Text(audio.count == 1 ? audio[0].label : "Automatic").tag(nil as Int?)
                                    if audio.count > 1 {
                                        ForEach(audio, id: \.index) { Text($0.label).tag(Optional($0.index)) }
                                    }
                                }.pickerStyle(.inline).labelsHidden()
                            }
                        }
                        let subtitles = version.subtitles ?? []
                        CinemaMenu(name: "Subtitles", value: library.subtitleIndex == -1 ? "Off"
                                   : subtitles.first { $0.index == library.subtitleIndex }?.label ?? "Automatic") {
                            Picker("Subtitles", selection: $library.subtitleIndex) {
                                Text("Automatic").tag(nil as Int?)
                                Text("Off").tag(Optional(-1))
                                ForEach(subtitles, id: \.index) { Text($0.label).tag(Optional($0.index)) }
                            }.pickerStyle(.inline).labelsHidden()
                        }
                    }
                }
                .disabled(library.busy)
                if let facts = library.chosen?.told(withSound: library.audioIndex), !facts.isEmpty { CinemaFacts(facts: facts) }
            }
        }
    }

    /// The caption of the overview and of an opened title: the name, what it is about, and the way in.
    @ViewBuilder func cinemaCaption(_ layout: CinemaLayout, row: CinemaRow?) -> some View {
        if let item = library.selection ?? row?.video {
            let heading = VStack(alignment: .leading, spacing: 3) {
                if library.isOpen {
                    HistoryButton("jellyfin.back", action: goBack) {
                        Label(backLabel, systemImage: "chevron.left").font(.system(size: 14)).contentShape(Rectangle())
                    }
                } else if let why = row?.why {
                    Text(library.continuing.contains(item) ? "Pick up where you left off" : why)
                        .font(.system(size: 14)).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                }
                cinemaName(row?.name ?? (library.isOpen ? item.title : item.shelfTitle),
                           size: layout.style == .beside ? 22 : layout.narrow ? 24 : 36)
                Text(cinemaLine(item, underSeries: !library.isOpen)).font(.system(size: 14))
                    .foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
            }
            if layout.style == .under && !layout.narrow {
                HStack(alignment: .top, spacing: 28) {
                    heading.frame(width: layout.caption.width * 0.42, alignment: .leading)
                    Text(cinemaOverview(item) ?? "").font(.system(size: 14)).lineSpacing(3)
                        .foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(5)
                        .frame(maxWidth: 560, alignment: .leading).padding(.top, 3)
                    Spacer(minLength: 0)
                    VStack(alignment: .trailing, spacing: 8) {
                        HStack(spacing: 4) { cinemaPlay(item, mirrored: true) }
                        cinemaEnd(item)
                    }.fixedSize()
                }
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    heading
                    HStack(spacing: 6) { cinemaPlay(item, narrow: layout.narrow) }
                    if !layout.narrow { cinemaEnd(item) }
                }
            }
        } else if let album = library.cinema.node {
            VStack(alignment: .leading, spacing: 5) {
                cinemaName(album.title, size: layout.style == .beside ? 22 : 36)
                Text([album.musicArtist, album.year.map { String($0) }, album.duration.flatMap(CinemaText.span)]
                    .compactMap { $0 }.joined(separator: " · "))
                    .font(.system(size: 14)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                if let row = cinemaArrival(album) {
                    HistoryButton("cinema.play", action: { cinemaStart(row) }) {
                        Label("Play album", systemImage: "play.fill").cinemaPlate(primary: true)
                    }.padding(.top, 4)
                }
            }
        }
    }

    func cinemaName(_ name: String, size: CGFloat) -> some View {
        Text(name).font(.system(size: size, weight: .medium)).tracking(-size * 0.025).lineLimit(2)
            .minimumScaleFactor(0.7).textSelection(.enabled).accessibilityAddTraits(.isHeader)
    }

    /// Beside a list: all there is to know about the title on the screen. It rolls in its own place.
    @ViewBuilder func cinemaBeside(_ layout: CinemaLayout) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let album = cinemaAlbum {
                    cinemaAlbumDetails(album)
                } else if let item = library.selection {
                    VStack(alignment: .leading, spacing: 4) {
                        cinemaName(item.title, size: 30)
                        Text(cinemaLine(item)).font(.system(size: 14)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                    }
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 8) { cinemaPlay(item); cinemaEnd(item) }
                        VStack(alignment: .leading, spacing: 8) {
                            HStack(spacing: 8) { cinemaPlay(item) }
                            cinemaEnd(item)
                        }
                    }
                    cinemaStory(cinemaOverview(item))
                    cinemaMore(item, width: layout.details?.width ?? 400)
                } else if let node = cinema.node {
                    VStack(alignment: .leading, spacing: 4) {
                        cinemaName(DirectoryCaption(node).title, size: 30)
                        if let year = node.year {
                            Text(String(year)).font(.system(size: 14)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                        }
                    }
                    if node.folder {
                        HistoryButton("cinema.open", action: { cinemaOpen(CinemaRow(node)) }) {
                            Label("Open", systemImage: "chevron.right").cinemaPlate(primary: true)
                        }
                    }
                    cinemaStory(node.overview)
                }
            }
            .buttonStyle(.plain)
            .padding(.leading, 4).padding(.trailing, CinemaLayout.inset).padding(.top, layout.tall ? 4 : 14)
            .padding(.bottom, playingInCorner ? 236 : 32)
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .background(WindowDragBackground())
        }
        .id(cinemaSubject?.id)
    }

    @ViewBuilder private func cinemaStory(_ text: String?) -> some View {
        if let text, !text.isEmpty {
            Text(text).font(.system(size: 15)).lineSpacing(4).foregroundStyle(PaletteRole.text.swiftUI.opacity(0.78))
                .frame(maxWidth: 640, alignment: .leading).textSelection(.enabled)
        }
    }

    /// Tracks and facts first, then everything that the page of a title has.
    @ViewBuilder func cinemaMore(_ item: JellyfinTitle, width: CGFloat) -> some View {
        cinemaTracks(item)
        if !library.versions.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Text("Choose a version").font(.headline)
                Text("Each version keeps its own position in OK Player.").foregroundStyle(PaletteRole.textMuted.swiftUI)
                ForEach(library.versions) { version in
                    Button { library.play(item, version: version, ready: play) } label: {
                        Label(version.label, systemImage: "play.fill").cinemaPlate()
                    }.disabled(library.busy)
                }
            }
        }
        HStack(spacing: 4) {
            if let trailer = library.details?.trailers?.first, openSeparate != nil {
                Button { openTrailer(trailer) } label: { Label("Trailer", systemImage: "film").cinemaPlate() }
                    .help("Play the trailer from YouTube")
            }
            Button { library.queueNext(item) } label: {
                Label(library.isUpNext(item) ? "Up next" : "Play Next", systemImage: "text.insert").cinemaPlate()
            }.disabled(library.busy || (library.multipleSources && library.chosen == nil))
            if let links = library.details?.links { movieLinks(links) }
        }
        titleFiles(item)
        if let catalog, let inspectLocal, !library.privateSession, item.kind == "Movie", item.filmHint != nil {
            JellyfinLocalAlternatives(item: item, catalog: catalog, inspect: inspectLocal)
        }
        if library.details != nil, item.kind == "Movie" {
            JellyfinMatchButton(library: library, item: item, play: play, openSeparate: openSeparate)
        } else if library.detailsFailed {
            Button { library.loadDetails(item) } label: { Text("Retry details").cinemaPlate() }
        }
        if let page = library.details {
            MovieCredits(page: page, width: width,
                         trailer: openSeparate == nil ? nil : { openTrailer($0) }) { chapter in
                library.play(item, chapter: chapter, ready: play)
            }.id(page.key)
            if item.kind == "Movie", library.isOpen { similarMovies(item, width: width) }
        }
        Label(library.reportingSummary, systemImage: library.syncEnabled ? "arrow.triangle.2.circlepath" : "lock")
            .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
    }

    /// The album on the screen: opened, or only looked at.
    var cinemaAlbum: JellyfinDirectory? {
        guard let grid = library.musicGrid else { return nil }
        if library.folders.count > 1 { return library.directory }
        guard let node = cinema.node, node.kind == "MusicAlbum", grid.holds(node) else { return nil }
        return library.albumPage(node)
    }

    @ViewBuilder private func cinemaAlbumDetails(_ album: JellyfinDirectory) -> some View {
        let node = album.node
        let complete = album.nextOffset == nil && album.error == nil && !album.entries.isEmpty
        let common = MediaFact.common(album.entries)
        VStack(alignment: .leading, spacing: 4) {
            cinemaName(node.title, size: 28)
            Text([node.musicArtist, node.year.map { String($0) },
                  complete ? (album.entries.count == 1 ? "1 song" : "\(album.entries.count) songs") : nil,
                  node.duration.flatMap(CinemaText.span)].compactMap { $0 }.joined(separator: " · "))
                .font(.system(size: 14)).foregroundStyle(PaletteRole.textMuted.swiftUI)
        }
        HistoryButton("music.album:" + node.id, action: { library.playMusic(node, from: nil) }) {
            Label("Play album", systemImage: "play.fill").cinemaPlate(primary: true)
        }
        .disabled(album.entries.isEmpty && !album.loading && album.nextOffset == nil)
        if !common.isEmpty { CinemaFacts(facts: common) }
        cinemaStory(node.overview)
        MusicSongs(library: library, album: album, common: common)
    }
}

extension JellyfinVersion {
    /// The line for the sound tells of the one that was chosen.
    func told(withSound index: Int?) -> [MediaFact] {
        guard let index, let sound = audio?.first(where: { $0.index == index })?.sound else { return facts ?? [] }
        return (facts ?? []).map { $0.name == "Audio" ? MediaFact(name: $0.name, value: sound) : $0 }
    }
}

/// A choice that looks like one: what is chosen on a plate, and a menu under it.
private struct CinemaMenu<Choices: View>: View {
    let name, value: String
    @ViewBuilder let choices: () -> Choices

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(name).font(.system(size: 12)).foregroundStyle(PaletteRole.textMuted.swiftUI)
            Menu { choices() } label: {
                HStack(spacing: 8) {
                    Text(value).font(.system(size: 14)).lineLimit(1).truncationMode(.middle)
                    Image(systemName: "chevron.up.chevron.down").font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
                .frame(height: 22, alignment: .leading).contentShape(Rectangle())
            }
            .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden)
            .accessibilityLabel(name).accessibilityValue(value).help(value)
        }
        .frame(maxWidth: 340, alignment: .leading)
    }
}

extension MediaFact {
    /// What all songs of an album share is said once.
    static func common(_ songs: [JellyfinNode]) -> [MediaFact] {
        guard let first = songs.first?.facts else { return [] }
        return first.filter { fact in songs.allSatisfy { $0.facts?.contains(fact) == true } }
    }
}

/// The songs of an album with their discs. A song says what sets its file apart from the others.
struct MusicSongs: View {
    let library: JellyfinLibrary
    let album: JellyfinDirectory
    let common: [MediaFact]

    var body: some View {
        let discs = Set(album.entries.compactMap(\.disc))
        LazyVStack(spacing: 0) {
            ForEach(Array(album.entries.enumerated()), id: \.element.id) { index, track in
                if discs.count > 1, let disc = track.disc, index == 0 || album.entries[index - 1].disc != disc {
                    Text("Disc \(disc)").font(.headline).foregroundStyle(PaletteRole.textMuted.swiftUI)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(10)
                }
                MusicTrackRow(library: library, album: album.node, track: track,
                              facts: (track.facts ?? []).filter { !common.contains($0) })
                    .id(track.id)
                    .onAppear { if album.entries.last === track, album.error == nil { library.loadMore(album) } }
            }
            MusicPageStatus(library: library, page: album, empty: "No playable songs in this album")
                .frame(maxWidth: .infinity)
        }
        .scrollTargetLayout()
    }
}
