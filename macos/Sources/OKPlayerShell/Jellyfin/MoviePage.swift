import SwiftUI

/// Parts of the page of one film: its addresses, its trailer and similar films from the same library.
extension JellyfinView {
    func movieLinks(_ links: [MovieDetails.Reference]) -> some View {
        ForEach(links, id: \.name) { link in
            Link(destination: link.url) { Label(link.name, systemImage: "arrow.up.right").labelStyle(TrailingIcon()) }
                .font(.system(size: 13, weight: .semibold)).foregroundStyle(PaletteRole.link.swiftUI)
                .padding(.horizontal, 4)
        }
    }

    func openTrailer(_ trailer: MovieDetails.Trailer) {
        library.keepPageOnce()
        openSeparate?(MediaSource(kind: .url, location: trailer.url))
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
            }
        }.onAppear { library.loadSimilar(item) }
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
