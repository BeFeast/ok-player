import SwiftUI

/// Request visible movie posters from the active account. Mounting Home
/// never walks a directory, downloads personal photos or starts a player.
struct HomeLibraryRails: View {
    let library: JellyfinLibrary
    let width: CGFloat
    let openLibrary: () -> Void
    var excluding: String? = nil
    var active: Bool = true
    @AppStorage(Riviera.key) private var themed = false

    var body: some View {
        if library.homeAvailable {
            let epoch = library.consentEpoch
            let albums = library.musicSession.recentAlbums
            let movies = Array(library.recent.filter { $0.kind == "Movie" && $0.id != excluding }.prefix(12))
            let photos = library.homePhotos
            let columns = min(6, max(2, Int((width + 16) / 160)))
            let size = themed ? max(1, floor((width + 16) / CGFloat(columns)) - 16) : min(182, max(128, floor(width * 0.16)))
            VStack(alignment: .leading, spacing: 20) {
                if !albums.isEmpty {
                    rail("Recently played") {
                        ForEach(albums) { item in
                            let album = item.node
                            card("home.album:" + album.id, title: album.title,
                                 caption: album.musicArtist ?? item.root.title, width: size,
                                 hint: "Open album", action: { show(item) }) {
                                MusicArt(library: library, album: album, active: active).frame(width: size, height: size)
                            }
                        }
                    }
                }
                if !movies.isEmpty {
                    rail("Recently added", ids: movies.map(\.id)) {
                        ForEach(movies) { movie in
                            movieCard(movie, epoch: epoch, width: size)
                        }
                    }
                }
                if !photos.isEmpty {
                    let wide = floor(size * 1.5)
                    rail("Photos") {
                        ForEach(photos) { item in
                            card("home.photo:" + item.node.id, title: item.node.title, caption: item.root.title,
                                 width: wide, hint: "Show photo preview", action: { show(item) }) {
                                picture(item.node.id, width: wide, height: floor(wide * 9 / 16))
                            }
                        }
                    }
                }
            }
            .frame(width: width, alignment: .leading)
        }
    }

    private func show(_ item: JellyfinLibrary.HomeItem) {
        if library.selectHomeItem(item) { openLibrary() }
    }

    private func rail<Content: View>(_ title: String, ids: [String] = [], @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(.system(size: themed ? 22 : 19, weight: .semibold))
                .tracking(themed ? -0.6 : 0)
                .foregroundStyle(themed ? Riviera.ink : Color.primary)
                .accessibilityAddTraits(.isHeader)
            ScrollView(.horizontal) {
                LazyHStack(alignment: .top, spacing: 16) { content() }
                    .scrollTargetLayout()
                    .padding(.vertical, 5)
                    .background(WindowDragBackground())
            }
            .railKeepsPlace(of: ids)
            .frame(width: width)
            .accessibilityLabel(title)
        }
    }

    private func movieCard(_ movie: JellyfinTitle, epoch: Int, width: CGFloat) -> some View {
        let retry = movie.artwork && library.failedHomePosters.contains(movie.id)
        return card("home.movie:" + movie.id, title: movie.title, caption: movie.compactLine,
                    width: width, hint: "Show movie details", action: {
            if library.selectHomeMovie(movie, for: epoch) { openLibrary() }
        }) {
            picture(movie.id, width: width, height: width * 1.5, movie: movie)
        }
        .overlay(alignment: .topLeading) {
            if retry {
                HistoryButton("home.retryPoster:" + movie.id, action: {
                    library.requestHomePoster(movie, for: epoch)
                }) {
                    Label("Retry", systemImage: "arrow.clockwise")
                }
                .controlSize(.small).padding(10)
                .accessibilityLabel("Retry poster for \(movie.title)")
            }
        }
        .jellyfinPoster(library, id: movie.id, tag: movie.artworkTag, artwork: movie.artwork, active: active) {
            library.requestHomePoster(movie, for: epoch)
        }
    }

    private func picture(_ id: String, width: CGFloat, height: CGFloat, movie: JellyfinTitle? = nil) -> some View {
        Rectangle().fill(PaletteRole.surfaceRaised.swiftUI.gradient)
            .frame(width: width, height: height)
            .overlay {
                if movie?.artwork != false, let image = library.posters[id] {
                    Image(nsImage: image).resizable().scaledToFill()
                        .historyBounds("home.poster:" + id)
                } else if let movie {
                    VStack(alignment: .leading, spacing: 8) {
                        Group {
                            if !movie.artwork {
                                Image(systemName: "film")
                            } else if !library.failedHomePosters.contains(id) {
                                ProgressView().controlSize(.small)
                            } else {
                                Color.clear
                            }
                        }
                        .frame(height: 20)
                        Text(movie.title).font(.headline).lineLimit(3)
                            .multilineTextAlignment(.leading)
                            .historyBounds("home.movieFallback:" + id)
                    }
                    .padding(12)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                } else {
                    Image(systemName: "photo").font(.largeTitle).foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            .accessibilityHidden(true)
    }

    private func card<Cover: View>(_ id: String, title: String, caption: String, width: CGFloat,
                                   hint: String, action: @escaping () -> Void,
                                   @ViewBuilder cover: @escaping () -> Cover) -> some View {
        let label = [title, caption].filter { !$0.isEmpty }.joined(separator: ", ")
        return HistoryButton(id, action: action) {
            VStack(alignment: .leading, spacing: 3) {
                cover().shadow(color: themed ? .black.opacity(0.12) : Color.clear, radius: 4, y: 2)
                    .padding(.bottom, 4)
                Text(title).font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(themed ? Riviera.ink : Color.primary)
                Text(caption).font(.system(size: 13)).foregroundStyle(themed ? Riviera.muted : PaletteRole.textMuted.swiftUI)
            }
            .lineLimit(1).frame(width: width, alignment: .leading).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(label).accessibilityHint(hint).help(label)
    }
}
