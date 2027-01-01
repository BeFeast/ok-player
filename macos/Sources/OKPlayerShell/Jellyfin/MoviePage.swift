import SwiftUI

/// The page of one film: poster and facts first, then people, trailers and
/// similar films from the same library.
extension JellyfinView {
    @ViewBuilder func movieHeader(_ item: JellyfinTitle, width: CGFloat) -> some View {
        if width < 665 {
            VStack(alignment: .leading, spacing: 16) {
                HStack(alignment: .top, spacing: 16) {
                    moviePoster(item, width: min(132, width * 0.32))
                    movieHeading(item, size: 24)
                }
                movieActions(item)
                movieFacts(item)
            }
        } else {
            HStack(alignment: .top, spacing: 26) {
                moviePoster(item, width: min(232, width * 0.27))
                VStack(alignment: .leading, spacing: 14) {
                    movieHeading(item, size: 36)
                    movieActions(item)
                    movieFacts(item)
                }.frame(maxWidth: 820, alignment: .leading)
            }
        }
    }

    private func moviePoster(_ item: JellyfinTitle, width: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            poster(item).padding(.bottom, 5)
            if item.localStart > 0 && item.duration > 0 && !library.multipleSources {
                WatchedBar(fraction: item.progress, track: PaletteRole.borderSubtle.swiftUI)
                Text("\(Int(ceil((item.duration - item.localStart) / 60))) min left")
                    .font(.caption).foregroundStyle(PaletteRole.textMuted.swiftUI)
            }
        }.frame(width: width)
    }

    private func movieHeading(_ item: JellyfinTitle, size: CGFloat) -> some View {
        let page = library.details
        let minutes = Int((item.duration / 60).rounded())
        let length = minutes >= 60 ? "\(minutes / 60) h \(minutes % 60) min" : "\(minutes) min"
        let line = [item.year.map { String($0) }, minutes > 0 ? length : nil, page?.certificate,
                    item.genres?.prefix(3).joined(separator: ", ")]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Text(item.title).font(.system(size: size, weight: .bold)).lineLimit(3)
                    .minimumScaleFactor(0.7).textSelection(.enabled).accessibilityAddTraits(.isHeader)
                if item.favorite == true { Image(systemName: "heart.fill").accessibilityLabel("Favorite") }
            }
            Text(line).font(.system(size: 14, weight: .medium)).foregroundStyle(PaletteRole.textMuted.swiftUI)
            if let page, page.community != nil || page.critic != nil || !page.links.isEmpty {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 8) {
                        movieScores(page)
                        movieLinks(page)
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 8) { movieScores(page) }
                        HStack(spacing: 8) { movieLinks(page) }
                    }
                }
            }
        }
    }

    @ViewBuilder private func movieScores(_ page: MovieDetails) -> some View {
        if let score = page.community {
            movieChip { Label("\(score, specifier: "%.1f") Viewers", systemImage: "star.fill") }
                .help("Average score from viewers, out of 10")
        }
        if let score = page.critic {
            movieChip { Text("\(score, specifier: "%.0f")% Critics") }.help("Share of positive reviews")
        }
    }

    private func movieLinks(_ page: MovieDetails) -> some View {
        ForEach(page.links, id: \.name) { link in
            Link(destination: link.url) { Label(link.name, systemImage: "arrow.up.right").labelStyle(TrailingIcon()) }
                .font(.system(size: 13, weight: .semibold)).foregroundStyle(PaletteRole.link.swiftUI)
                .padding(.horizontal, 4)
        }
    }

    private func movieChip(@ViewBuilder _ label: () -> some View) -> some View {
        label().font(.system(size: 13, weight: .semibold)).fixedSize()
            .padding(.horizontal, 10).padding(.vertical, 5)
            .background(PaletteRole.selected.swiftUI, in: RoundedRectangle(cornerRadius: 7))
    }

    private func movieActions(_ item: JellyfinTitle) -> some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 8) {
                playButtons(item)
                moreButtons(item)
            }
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) { playButtons(item) }
                HStack(spacing: 8) { moreButtons(item) }
            }
        }.buttonStyle(.plain)
    }

    @ViewBuilder private func playButtons(_ item: JellyfinTitle) -> some View {
        let retry = library.failedPlay == item.id
        if library.multipleSources && library.chosen == nil && !library.movieVersions.isEmpty {
            Text("Choose a version below").font(.callout)
        } else if library.versions.isEmpty {
            Button { start(item) } label: {
                Label(retry ? "Retry Connection" : library.multipleSources ? "Play" : item.playLabel,
                      systemImage: retry ? "arrow.clockwise" : "play.fill")
                    .moviePill(PaletteRole.accent.swiftUI, text: PaletteRole.onAccent.swiftUI)
            }.disabled(library.busy).help(library.reportingSummary)
            if !library.multipleSources && item.localStart > 0 {
                Button { start(item, fromBeginning: true) } label: {
                    Label("From start", systemImage: "arrow.counterclockwise").moviePill()
                }.disabled(library.busy).help("Play from Beginning").accessibilityLabel("Play from Beginning")
            }
        }
    }

    @ViewBuilder private func moreButtons(_ item: JellyfinTitle) -> some View {
        if let trailer = library.details?.trailers?.first, openSeparate != nil {
            Button { openTrailer(trailer) } label: { Label("Trailer", systemImage: "film").moviePill() }
                .help("Play the trailer from YouTube")
        }
        Button { library.queueNext(item) } label: {
            Label(library.isUpNext(item) ? "Up next" : "Play Next", systemImage: "text.insert").moviePill()
        }.disabled(library.busy || (library.multipleSources && library.chosen == nil))
        if library.busy { ProgressView().controlSize(.small) }
    }

    func openTrailer(_ trailer: MovieDetails.Trailer) {
        library.keepPageOnce()
        openSeparate?(MediaSource(kind: .url, location: trailer.url))
    }

    @ViewBuilder private func movieFacts(_ item: JellyfinTitle) -> some View {
        if let overview = item.overview, !overview.isEmpty {
            Text(overview).font(.system(size: 15)).lineSpacing(4)
                .frame(maxWidth: 690, alignment: .leading).textSelection(.enabled)
        }
        if let page = library.details {
            VStack(alignment: .leading, spacing: 0) {
                if let name = page.director { fact("Directed by") { Text(name) } }
                else if let writer = page.crew.first(where: { $0.role == "Writer" }) {
                    fact("Written by") { Text(writer.name) }
                }
                if let studios = page.studios, !studios.isEmpty {
                    fact("Studio") { Text(studios.joined(separator: ", ")).lineLimit(1) }
                }
                if library.multipleSources && !library.movieVersions.isEmpty {
                    fact("Version") {
                        Picker("Version", selection: $library.selectedVersion) {
                            Text("Choose a version").tag(nil as String?)
                            ForEach(Array(library.movieVersions.enumerated()), id: \.element.id) { i, version in
                                Text("\(i + 1) · \(version.name ?? version.label)").tag(Optional(version.id))
                            }
                        }.labelsHidden().help("Each cut uses its own saved position.")
                    }
                }
                if let version = library.chosen {
                    fact("File") { Text(version.label).lineLimit(2).textSelection(.enabled).help(version.name ?? "") }
                    if let audio = version.audio, !audio.isEmpty {
                        fact("Audio") {
                            Picker("Audio", selection: $library.audioIndex) {
                                Text(audio.count == 1 ? audio[0].label : "Automatic").tag(nil as Int?)
                                if audio.count > 1 {
                                    ForEach(audio, id: \.index) { Text($0.label).tag(Optional($0.index)) }
                                }
                            }.labelsHidden()
                        }
                    }
                    fact("Subtitles") {
                        Picker("Subtitles", selection: $library.subtitleIndex) {
                            Text("Automatic").tag(nil as Int?)
                            Text("Off").tag(Optional(-1))
                            ForEach(version.subtitles ?? [], id: \.index) { Text($0.label).tag(Optional($0.index)) }
                        }.labelsHidden()
                    }
                }
            }.pickerStyle(.menu).disabled(library.busy)
        }
    }

    private func fact(_ name: String, @ViewBuilder value: () -> some View) -> some View {
        HStack(spacing: 12) {
            Text(name).foregroundStyle(PaletteRole.textMuted.swiftUI).frame(width: 92, alignment: .leading)
            value().fontWeight(.medium).frame(maxWidth: 440, alignment: .leading)
            Spacer(minLength: 0)
        }
        .font(.system(size: 14)).frame(minHeight: 31)
        .overlay(alignment: .bottom) { Rectangle().fill(PaletteRole.borderSubtle.swiftUI).frame(height: 1) }
    }

    @ViewBuilder func similarMovies(_ item: JellyfinTitle, width: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            if !library.similar.isEmpty {
                Text("More like this in your library").font(.title3.bold())
                ScrollView(.horizontal) {
                    LazyHStack(alignment: .top, spacing: 14) {
                        ForEach(library.similar) { other in
                            Button { library.openSimilar(other) } label: {
                                VStack(alignment: .leading, spacing: 3) {
                                    poster(other).padding(.bottom, 3)
                                    Text(other.title).font(.system(size: 13, weight: .semibold)).lineLimit(1)
                                    Text(other.year.map { String($0) } ?? " ").font(.caption)
                                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                                }.contentShape(Rectangle())
                            }.buttonStyle(.plain).help(other.title)
                                .frame(width: min(150, max(106, width * 0.115)))
                        }
                    }.padding(.vertical, 3)
                }
            } else if let wait = library.similarWait {
                Text("More like this in your library").font(.title3.bold())
                FolderWaitNote(wait: wait) { library.loadSimilar(item) }
            }
        }.onAppear { library.loadSimilar(item) }
    }
}

/// In the place of a list that may have more than it shows.
struct FolderWaitNote: View {
    let wait: FolderWait
    let again: () -> Void

    var body: some View {
        switch wait {
        case .checking: ProgressView("Checking Jellyfin folders…").controlSize(.small)
        case .stalled:
            HStack(spacing: 10) {
                Text(FolderWait.note).foregroundStyle(.secondary)
                Button("Try Again", action: again)
            }
        }
    }
}

private struct TrailingIcon: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 3) {
            configuration.title
            configuration.icon.imageScale(.small)
        }
    }
}

private extension View {
    func moviePill(_ fill: Color = PaletteRole.selected.swiftUI,
                   text: Color = PaletteRole.text.swiftUI) -> some View {
        font(.system(size: 14, weight: .semibold)).fixedSize()
            .padding(.horizontal, 17).frame(height: 36)
            .foregroundStyle(text).background(fill, in: Capsule()).contentShape(Capsule())
    }
}

/// A trailer on YouTube. That site hears of the viewer only when they open the
/// trailer, so the card carries its name and not YouTube's still of it (#1172).
struct TrailerCard: View {
    let trailer: MovieDetails.Trailer

    var body: some View {
        ZStack {
            PaletteRole.surfaceRaised.swiftUI
            Image(systemName: "play.fill").foregroundStyle(.white).font(.system(size: 14))
                .frame(width: 34, height: 34).background(.black.opacity(0.55), in: Circle())
        }
        .overlay(alignment: .bottom) {
            if let name = trailer.name {
                Text(name).font(.caption).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                    .padding(.horizontal, 8).padding(.bottom, 5)
            }
        }
        .aspectRatio(16 / 9, contentMode: .fit)
        .clipShape(RoundedRectangle(cornerRadius: 9)).contentShape(Rectangle())
    }
}
