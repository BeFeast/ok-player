import SwiftUI

struct MovieStream: Decodable {
    let index: Int
    let label: String
}

struct MovieDetails: Decodable {
    struct Reference: Decodable { let name: String; let url: URL }
    let key: String
    let director, certificate: String?
    let community, critic: Double?
    let links: [Reference]
    let cast, crew: [FocusMovie.Person]
    let chapters: [FocusMovie.Chapter]
}

struct MovieSetup: View {
    @Bindable var library: JellyfinLibrary
    let page: MovieDetails

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 14) { metadata }
                VStack(alignment: .leading, spacing: 6) { metadata }
            }
            if library.multipleSources && !library.movieVersions.isEmpty {
                Picker("Version", selection: $library.selectedVersion) {
                    Text("Choose a version").tag(nil as String?)
                    ForEach(Array(library.movieVersions.enumerated()), id: \.element.id) { i, version in
                        Text("\(i + 1) · \(version.name ?? version.label)").tag(Optional(version.id))
                    }
                }
                Text("Each cut uses its own saved position.").font(.caption)
            }
            if let version = library.chosen {
                DisclosureGroup {
                    VStack(alignment: .leading, spacing: 10) {
                        if let name = version.name { Text(name).textSelection(.enabled) }
                        if let audio = version.audio, !audio.isEmpty {
                            Picker("Audio", selection: $library.audioIndex) {
                                Text("Automatic").tag(nil as Int?)
                                ForEach(audio, id: \.index) { Text($0.label).tag(Optional($0.index)) }
                            }
                        }
                        Picker("Subtitles", selection: $library.subtitleIndex) {
                            Text("Automatic").tag(nil as Int?)
                            Text("Off").tag(Optional(-1))
                            ForEach(version.subtitles ?? [], id: \.index) { Text($0.label).tag(Optional($0.index)) }
                        }
                    }.padding(.top, 10)
                } label: {
                    VStack(alignment: .leading, spacing: 3) {
                        Label(version.label, systemImage: "slider.horizontal.3").font(.callout)
                        Text(trackSummary(version)).font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
        }.disabled(library.busy)
    }

    private func trackSummary(_ version: JellyfinVersion) -> String {
        let audio = version.audio?.first { $0.index == library.audioIndex }?.label ?? "Auto"
        let subtitles = library.subtitleIndex == -1 ? "Off" :
            version.subtitles?.first { $0.index == library.subtitleIndex }?.label ?? "Auto"
        return "Audio  \(audio)    ·    Subtitles  \(subtitles)"
    }

    @ViewBuilder private var metadata: some View {
        if let name = page.director { Text("Directed by \(name)").fontWeight(.medium) }
        if let certificate = page.certificate { Text(certificate) }
        if let score = page.community { Text("Community \(score, specifier: "%.1f")/10") }
        if let score = page.critic { Text("Critics \(score, specifier: "%.0f")%") }
        ForEach(page.links, id: \.name) { link in Link(link.name, destination: link.url) }
    }
}

private struct MoviePortrait: View {
    let key: String
    let index: Int
    let person: FocusMovie.Person
    @State private var photo: NSImage?

    var body: some View {
        VStack(spacing: 5) {
            ZStack {
                Circle().fill(.secondary.opacity(0.12))
                if let photo {
                    Image(nsImage: photo).resizable().scaledToFill()
                } else {
                    Text(person.initials).font(.title2).foregroundStyle(.secondary)
                }
            }.frame(width: 78, height: 78).clipShape(Circle())
            Text(person.name).fontWeight(.medium).lineLimit(2)
            Text(person.role ?? " ").font(.caption).foregroundStyle(.secondary).lineLimit(2)
        }.multilineTextAlignment(.center).frame(width: 108)
        .task(id: key) {
            if let data = await FocusRequest.portrait(key, actor: index), !Task.isCancelled {
                photo = NSImage(data: data)
            }
        }
    }
}

struct MovieCredits: View {
    let page: MovieDetails
    let start: (Double) -> Void
    @State private var actor: Int?
    @State private var matches: [FocusMovie.OtherMovie]?
    @State private var failed = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if !page.cast.isEmpty {
                Text("Cast").font(.title3.bold())
                ScrollView(.horizontal) {
                    LazyHStack(alignment: .top, spacing: 12) {
                        ForEach(Array(page.cast.enumerated()), id: \.offset) { i, person in
                            Button {
                                matches = nil
                                failed = false
                                actor = actor == i ? nil : i
                            } label: {
                                MoviePortrait(key: page.key, index: i, person: person)
                            }.buttonStyle(.plain).help("Other films in your library")
                        }
                    }.padding(.vertical, 4)
                }
                if let actor {
                    Text("Also with \(page.cast[actor].name)").font(.headline)
                    if let matches {
                        if matches.isEmpty { Text("No other films in this library.") }
                        ForEach(Array(matches.enumerated()), id: \.offset) { _, movie in
                            Text([movie.title, movie.year.map { String($0) }].compactMap { $0 }.joined(separator: " · "))
                        }
                    } else if failed { Text("Couldn’t check the library.") }
                    else { ProgressView().controlSize(.small) }
                }
            }
            if !page.crew.isEmpty {
                DisclosureGroup("Crew") {
                    ScrollView(.horizontal) {
                        LazyHStack(alignment: .top, spacing: 12) {
                            ForEach(Array(page.crew.enumerated()), id: \.offset) { index, person in
                                MoviePortrait(key: page.key, index: page.cast.count + index, person: person)
                            }
                        }.padding(.vertical, 6)
                    }
                }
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
        }.task(id: actor) {
            guard let actor else { return }
            let data = await FocusRequest.read(page.key, actor: actor)
            guard !Task.isCancelled else { return }
            matches = data.flatMap { try? JSONDecoder().decode(FocusMovie.self, from: $0) }?.otherMovies
            failed = matches == nil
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
