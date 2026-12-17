import SwiftUI

/// A recommendation is never added to the explicit queue.
struct JellyfinEpisodePrompt: View {
    let library: JellyfinLibrary
    let play: (MediaSource, Double) -> Void
    let back: () -> Void

    var body: some View {
        if let episode = library.nextEpisode, !library.privateSession {
            VStack(alignment: .leading, spacing: 8) {
                Text(episode.caption).foregroundStyle(.secondary).lineLimit(1)
                Text(episode.title).font(.headline).lineLimit(1).help(episode.title)
                HStack {
                    Button {
                        library.playNextEpisode(ready: play)
                    } label: {
                        Label(episode.episode.map { "Watch episode \($0)" } ?? "Watch next episode",
                              systemImage: "play.fill")
                    }
                    .buttonStyle(.borderedProminent).disabled(library.busy)
                    Button("Back to series") {
                        back()
                        library.skipNextEpisode()
                    }
                }
            }
            .padding(16)
            .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 14))
            .accessibilityElement(children: .contain)
        }
    }
}
