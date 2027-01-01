import SwiftUI

struct MovieStream: Decodable {
    let index: Int
    let label: String
}

struct MovieDetails: Decodable {
    struct Reference: Decodable { let name: String; let url: URL }
    struct Trailer: Decodable, Equatable { let video, url: String; let name: String? }
    let key: String
    var trailers: [Trailer]?
    var studios: [String]?
    let director, certificate: String?
    let community, critic: Double?
    let links: [Reference]
    let cast, crew: [FocusMovie.Person]
    let chapters: [FocusMovie.Chapter]
}

private struct MoviePortrait: View {
    let key: String
    let index: Int
    let person: FocusMovie.Person
    @State private var photo: NSImage?

    var body: some View {
        HStack(spacing: 10) {
            ZStack {
                Circle().fill(.secondary.opacity(0.12))
                if let photo {
                    Image(nsImage: photo).resizable().scaledToFill()
                } else {
                    Text(person.initials).font(.callout).foregroundStyle(.secondary)
                }
            }.frame(width: 46, height: 46).clipShape(Circle())
            VStack(alignment: .leading, spacing: 2) {
                Text(person.name).fontWeight(.semibold).lineLimit(1)
                if let role = person.role {
                    Text(role).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                }
            }.font(.system(size: 13))
            Spacer(minLength: 0)
        }.contentShape(Rectangle())
        .task(id: key) {
            if let data = await FocusRequest.portrait(key, actor: index), !Task.isCancelled {
                photo = NSImage(data: data)
            }
        }
    }
}

struct MovieCredits: View {
    let page: MovieDetails
    let width: CGFloat
    let trailer: ((MovieDetails.Trailer) -> Void)?
    let start: (Double) -> Void
    @State private var actor: Int?
    @State private var showAll = false
    @State private var matches: [FocusMovie.OtherMovie]?
    @State private var failed = false
    @State private var wait: FolderWait?
    @State private var attempt = 0

    private struct Ask: Equatable { let actor: Int?, attempt: Int }

    var body: some View {
        let trailers = trailer == nil ? [] : page.trailers ?? []
        VStack(alignment: .leading, spacing: 20) {
            if width >= 860 && !trailers.isEmpty && !page.cast.isEmpty {
                HStack(alignment: .top, spacing: 28) {
                    people.frame(maxWidth: .infinity, alignment: .leading)
                    trailerList(trailers).frame(maxWidth: .infinity, alignment: .leading)
                }
            } else {
                people
                trailerList(trailers)
            }
            if !page.chapters.isEmpty {
                DisclosureGroup("Chapters · \(page.chapters.count)") {
                    LazyVStack(alignment: .leading, spacing: 8) {
                        ForEach(Array(page.chapters.enumerated()), id: \.offset) { index, chapter in
                            Button { start(chapter.startSeconds) } label: {
                                HStack {
                                    ChapterStill(key: page.key, start: chapter.startSeconds,
                                                 end: index + 1 < page.chapters.count ? page.chapters[index + 1].startSeconds : 0)
                                    Text(Duration.seconds(chapter.startSeconds).formatted(.time(pattern: .hourMinuteSecond)))
                                        .monospacedDigit().foregroundStyle(.secondary)
                                    Text(chapter.name)
                                }
                            }.buttonStyle(.plain)
                        }
                    }.padding(.top, 10)
                }
            }
        }.task(id: Ask(actor: actor, attempt: attempt)) {
            guard let actor else { return }
            let data = await FolderWait.read { await FocusRequest.read(page.key, actor: actor) }
            guard !Task.isCancelled else { return }
            matches = data.flatMap { try? JSONDecoder().decode(FocusMovie.self, from: $0) }?.otherMovies
            failed = matches == nil
            wait = FolderWait.holds(data) ? .stalled : nil
        }
    }

    @ViewBuilder private var people: some View {
        let total = page.cast.count + page.crew.count
        if total > 0 {
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text("Cast & crew").font(.title3.bold())
                    Spacer()
                    if total > 8 {
                        Button(showAll ? "Show fewer" : "All \(total)") { showAll.toggle() }.buttonStyle(.link)
                    }
                }
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 168), spacing: 12)], alignment: .leading, spacing: 11) {
                    ForEach(0..<(showAll ? total : min(8, total)), id: \.self) { index in
                        if index < page.cast.count {
                            Button {
                                matches = nil
                                failed = false
                                wait = nil
                                actor = actor == index ? nil : index
                            } label: {
                                MoviePortrait(key: page.key, index: index, person: page.cast[index])
                            }.buttonStyle(.plain).help("Other films in your library")
                        } else {
                            MoviePortrait(key: page.key, index: index, person: page.crew[index - page.cast.count])
                        }
                    }
                }
                if let actor {
                    Text("Also with \(page.cast[actor].name)").font(.headline)
                    if let matches {
                        if matches.isEmpty { Text("No other films in this library.") }
                        ForEach(Array(matches.enumerated()), id: \.offset) { _, movie in
                            Text([movie.title, movie.year.map { String($0) }].compactMap { $0 }.joined(separator: " · "))
                        }
                    } else if let wait {
                        FolderWaitNote(wait: wait) {
                            self.wait = nil
                            failed = false
                            attempt += 1
                        }
                    } else if failed { Text("Couldn’t check the library.") }
                    else { ProgressView().controlSize(.small) }
                }
            }
        }
    }

    @ViewBuilder private func trailerList(_ trailers: [MovieDetails.Trailer]) -> some View {
        if !trailers.isEmpty, let trailer {
            VStack(alignment: .leading, spacing: 12) {
                Text(trailers.count == 1 ? "Trailer" : "Trailers").font(.title3.bold())
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 136, maximum: 220), spacing: 10)], alignment: .leading, spacing: 10) {
                    ForEach(Array(trailers.enumerated()), id: \.element.video) { index, entry in
                        Button { trailer(entry) } label: { TrailerCard(trailer: entry) }
                            .buttonStyle(.plain).help(entry.name ?? "Play on YouTube")
                            .accessibilityLabel(entry.name ?? "Trailer \(index + 1)")
                    }
                }
            }
        }
    }
}

private struct ChapterStill: View {
    let key: String
    let start, end: Double
    @State private var image: NSImage?
    @State private var requested = false

    var body: some View {
        ZStack {
            if let image {
                Image(nsImage: image).resizable().scaledToFit().frame(width: 80, height: 45)
                    .clipShape(RoundedRectangle(cornerRadius: 6))
            } else {
                Image(systemName: "play.circle").foregroundStyle(.secondary)
            }
        }.onAppear {
            guard !requested else { return }
            requested = true
            BookmarkThumbnails.requestJellyfinFrame(location: key, start: start, end: end) { image = $0 }
        }
    }
}
