import SwiftUI

/// The session owns the active playlist. An authenticated edition stays in
/// the library until it is due, so no transient stream URL enters that list.
struct BrowserQueue: View {
    let chrome: BrowserChrome
    let library: JellyfinLibrary

    var body: some View {
        // LazyVStack may still render a removed row while the next snapshot
        // is applied. Keep each index paired with the entry it described.
        let playlist = chrome.playlist
        let upcoming = playlist.items.enumerated().filter { pair in
            guard let current = playlist.currentIndex else { return false }
            return pair.offset > current
        }
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Up Next").font(.headline)
                Spacer()
                if !chrome.isPrivate, chrome.playing || !library.queued.isEmpty {
                    Button {
                        chrome.queueShown = false
                        chrome.saveQueue()
                    } label: { Image(systemName: "plus") }
                    .help("Save to Playlists…").accessibilityLabel("Save to Playlists")
                }
                if chrome.playing {
                    Button("Playlist…") {
                        chrome.queueShown = false
                        chrome.fullQueue()
                    }
                }
            }
            Divider()
            if let waiting = playlist.waiting {
                Button(action: chrome.playWaiting) {
                    HStack {
                        Label(waiting.title, systemImage: "play.fill").lineLimit(1)
                        Spacer()
                        Text(waiting.clock).monospacedDigit().foregroundStyle(.secondary)
                    }.frame(height: 26).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("Play " + waiting.title).accessibilityLabel("Play " + waiting.title + " from " + waiting.clock)
                .historyBounds("queue.waiting", action: chrome.playWaiting)
            }
            if upcoming.isEmpty && library.queued.isEmpty {
                if playlist.waiting == nil {
                    Text("Choose Play Next on a cover to add a video.").foregroundStyle(.secondary)
                }
            } else {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 10) {
                        ForEach(upcoming, id: \.offset) { index, entry in
                            let title = entry.source.isJellyfinStream ? "Jellyfin" : entry.source.playbackTitle(entry.title)
                            row(title, "play.rectangle") {
                                chrome.removeQueued(index, entry)
                            }
                        }
                        ForEach(library.queued) { item in
                            row(item.title, "rectangle.stack") { library.unqueue(item) }
                        }
                    }
                }.frame(height: min(236, CGFloat(upcoming.count + library.queued.count) * 38))
                if !chrome.playing && !library.queued.isEmpty && playlist.waiting == nil {
                    Button("Play Queue", action: chrome.playQueued).buttonStyle(.borderedProminent)
                }
            }
        }.padding(16).frame(width: 320)
    }

    private func row(_ title: String, _ image: String, remove: @escaping () -> Void) -> some View {
        HStack {
            Label(title, systemImage: image).lineLimit(1)
            Spacer()
            Button(action: remove) { Image(systemName: "xmark.circle") }
                .help("Remove from queue").accessibilityLabel("Remove " + title)
        }.frame(height: 26)
    }
}
