import SwiftUI

@MainActor
struct FocusView: View {
    let overlay: FocusOverlay
    let fit: (CGFloat) -> Void
    @State private var hoveredActor: Int?
    private let accent = Color(nsColor: PaletteRole.link.overVideo)
    private let secondary = Color.white.opacity(0.76)
    private let headerHeight: CGFloat = 54

    var body: some View {
        VStack(spacing: 0) {
            header.frame(height: headerHeight)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    if overlay.loading {
                        ProgressView(overlay.actor == nil ? "Loading credits…" : "Checking your library…")
                            .controlSize(.small)
                            .frame(maxWidth: .infinity, minHeight: 76)
                    } else if overlay.failed {
                        VStack(spacing: 10) {
                            Text(overlay.foldersLoading ? FolderWait.note : overlay.actor == nil
                                 ? "Couldn’t load credits." : "Couldn’t check your library.")
                                .multilineTextAlignment(.center)
                            Button("Try Again", action: overlay.retry).buttonStyle(.bordered)
                        }
                        .frame(maxWidth: .infinity, minHeight: 78)
                    } else if overlay.actor != nil {
                        appearances
                    } else if let movie = overlay.movie {
                        credits(for: movie)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding([.horizontal, .bottom], 10)
                .background {
                    // Fit short lists without letting long ones cover the controls.
                    GeometryReader { space in
                        Color.clear.onChange(of: space.size.height, initial: true) { _, height in
                            fit(height + headerHeight)
                        }
                    }
                }
            }
            .id(overlay.actorIndex)
            .scrollBounceBehavior(.basedOnSize)
        }
        .buttonStyle(.plain)
        .foregroundStyle(.white)
        .environment(\.colorScheme, .dark)
        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
    }

    private var header: some View {
        HStack(spacing: 6) {
            if let actor = overlay.actor, let index = overlay.actorIndex {
                Button(action: overlay.showCast) {
                    Image(systemName: "chevron.left").frame(width: 24, height: 30).contentShape(Rectangle())
                }
                .accessibilityLabel("Back to cast")
                .help("Back to cast")
                portrait(actor, at: index)
            }
            VStack(alignment: .leading, spacing: 2) {
                if overlay.actor == nil {
                    Text("In Focus").font(.system(size: 12, weight: .semibold)).foregroundStyle(accent)
                }
                if let title = overlay.actor?.name ?? overlay.movie?.title {
                    Text(title).font(.system(size: 16, weight: .semibold))
                        .lineLimit(1).help(title).accessibilityAddTraits(.isHeader)
                }
                if let role = overlay.actor?.role {
                    Text(role).font(.system(size: 12)).foregroundStyle(secondary).lineLimit(1).help(role)
                }
            }
            Spacer(minLength: 0)
            Button(action: overlay.onClose ?? overlay.dismiss) {
                Image(systemName: "xmark").font(.system(size: 11, weight: .semibold))
                    .frame(width: 26, height: 26).background(.white.opacity(0.1), in: Circle())
            }
            .accessibilityLabel("Close In Focus")
            .help("Close In Focus  Esc")
        }
        .padding(.leading, overlay.actor == nil ? 18 : 10)
        .padding(.trailing, 12)
    }

    @ViewBuilder private func credits(for movie: FocusMovie) -> some View {
        if let chapter = overlay.chapter {
            chapterButton(chapter).padding(.bottom, 6)
        }
        if let scene = overlay.scene {
            VStack(alignment: .leading, spacing: 6) {
                if !scene.visible.isEmpty {
                    heading("On screen")
                    ForEach(scene.visible, id: \.self) { name in Text(name).fontWeight(.medium) }
                }
                if let music = scene.music {
                    Label(music, systemImage: "music.note").foregroundStyle(accent)
                }
                if let fact = scene.fact {
                    Text(fact).fixedSize(horizontal: false, vertical: true)
                    if let source = scene.source { Text(source).foregroundStyle(secondary).font(.caption) }
                }
            }.padding(10).frame(maxWidth: .infinity, alignment: .leading)
                .background(.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 10)).padding(.bottom, 8)
        }
        let visible = (overlay.onScreen?.visible ?? []).filter(movie.cast.indices.contains)
        if !visible.isEmpty {
            heading("In this scene")
            ForEach(visible, id: \.self) { castRow(movie, $0) }
        } else if overlay.onScreen?.state == .offline {
            Label("Connect to the internet once to see who is in each scene.", systemImage: "wifi.slash")
                .font(.system(size: 12)).foregroundStyle(secondary)
                .fixedSize(horizontal: false, vertical: true).padding(8)
        } else if overlay.onScreen?.state == .preparing {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Finding who is in each scene…").font(.system(size: 12)).foregroundStyle(secondary)
            }.padding(8)
        }
        heading(visible.isEmpty ? "Film cast" : "Also in this film")
        if movie.cast.isEmpty {
            empty("No cast credits for this title.")
        } else {
            ForEach(movie.cast.indices.filter { !visible.contains($0) }, id: \.self) { castRow(movie, $0) }
        }
    }

    private func castRow(_ movie: FocusMovie, _ index: Int) -> some View {
        let person = movie.cast[index]
        return Button {
            hoveredActor = nil
            overlay.selectActor(index)
        } label: {
            HStack(spacing: 8) {
                portrait(person, at: index)
                VStack(alignment: .leading, spacing: 2) {
                    Text(person.name).font(.system(size: 14, weight: .medium))
                    if let role = person.role {
                        Text(role).font(.system(size: 12)).foregroundStyle(secondary)
                    }
                }
                .lineLimit(2)
                Spacer(minLength: 0)
                Image(systemName: "chevron.right").opacity(movie.local == true ? 0 : 1).font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(hoveredActor == index ? accent : secondary)
            }
            .padding(.horizontal, 8).padding(.vertical, 6)
            .frame(minHeight: 38).contentShape(Rectangle())
            .background(.white.opacity(hoveredActor == index ? 0.1 : 0), in: RoundedRectangle(cornerRadius: 9))
        }
        .disabled(movie.local == true)
        .onHover { hoveredActor = $0 ? index : nil }
        .help("Other movies with \(person.name) in your library")
        .accessibilityHint("Show other movies in your library")
    }

    private func portrait(_ person: FocusMovie.Person, at index: Int) -> some View {
        Circle().fill(accent.opacity(0.14))
            .frame(width: 34, height: 34)
            .overlay {
                if let image = overlay.portraits[index] {
                    Image(decorative: image, scale: 1).resizable().scaledToFill()
                } else {
                    Text(person.initials).font(.system(size: 12, weight: .semibold)).foregroundStyle(accent)
                }
            }
            .clipShape(Circle()).accessibilityHidden(true)
    }

    private func chapterButton(_ chapter: FocusMovie.Chapter) -> some View {
        let time = Duration.seconds(chapter.startSeconds.rounded(.down))
            .formatted(.time(pattern: chapter.startSeconds < 3600 ? .minuteSecond : .hourMinuteSecond))
        return Button(action: overlay.restartChapter) {
            HStack(spacing: 9) {
                Image(systemName: "arrow.counterclockwise").foregroundStyle(accent)
                VStack(alignment: .leading, spacing: 2) {
                    HStack {
                        Text("Current chapter").foregroundStyle(secondary)
                        Spacer(minLength: 2)
                        Text(time).monospacedDigit().foregroundStyle(accent).fixedSize()
                    }
                    .font(.system(size: 11, weight: .medium))
                    Text(chapter.name).font(.system(size: 13, weight: .semibold)).lineLimit(2)
                }
            }
            .padding(9).background(.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
            .contentShape(Rectangle())
        }
        .accessibilityLabel("Restart chapter \(chapter.name) at \(time)")
        .help("Restart \(chapter.name) at \(time)")
    }

    @ViewBuilder private var appearances: some View {
        heading("Also in your library")
        if overlay.otherMovies.isEmpty {
            empty("No other movies found.")
        } else {
            // SwiftUI can still draw a disappearing row after Back or Esc
            // clears the model. Give it the value from this render pass.
            ForEach(Array(overlay.otherMovies.enumerated()), id: \.offset) { _, movie in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(movie.title).font(.system(size: 14, weight: .medium)).lineLimit(3).help(movie.title)
                    Spacer(minLength: 0)
                    if let year = movie.year {
                        Text(String(year)).font(.system(size: 12)).monospacedDigit()
                            .foregroundStyle(secondary).fixedSize()
                    }
                }
                .padding(8)
            }
        }
    }

    private func heading(_ title: String) -> some View {
        Text(title).font(.system(size: 12, weight: .semibold)).foregroundStyle(secondary)
            .padding(.horizontal, 8).padding(.vertical, 6).accessibilityAddTraits(.isHeader)
    }

    private func empty(_ message: String) -> some View {
        Text(message).font(.system(size: 13)).padding(8)
    }
}
