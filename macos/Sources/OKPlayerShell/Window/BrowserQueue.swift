import SwiftUI

/// The queue of the session, films of the library among its rows.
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
                if !chrome.isPrivate, chrome.playing || playlist.canRemoveWaiting {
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
            if let waiting = playlist.waiting, let index = playlist.currentIndex {
                let showsPlace = playlist.items[index].source.isYouTubeVideoPage || waiting.place > 0
                HStack {
                    Button(action: chrome.playWaiting) {
                        HStack {
                            Label(waiting.title, systemImage: "play.fill").lineLimit(1)
                            Spacer()
                            if showsPlace {
                                Text(waiting.clock).monospacedDigit().foregroundStyle(.secondary)
                            }
                        }.frame(height: 26).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("Play " + waiting.title)
                    .accessibilityLabel("Play " + waiting.title + (showsPlace ? " from " + waiting.clock : ""))
                    .historyBounds("queue.waiting", action: chrome.playWaiting)
                    if playlist.canRemoveWaiting {
                        let entry = playlist.items[index]
                        removeButton(waiting.title) { chrome.removeQueued(index, entry) }
                    }
                }
            }
            if upcoming.isEmpty {
                if playlist.waiting == nil {
                    Text("Choose Play Next on a cover to add a video.").foregroundStyle(.secondary)
                }
            } else {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 10) {
                        ForEach(upcoming, id: \.offset) { index, entry in
                            let title = entry.source.playbackTitle(entry.title)
                            let unnamed = entry.source.isJellyfinStream && title == "OK Player"
                            row(unnamed ? "Jellyfin title" : title, "play.rectangle") {
                                chrome.removeQueued(index, entry)
                            }
                        }
                    }
                }.frame(height: min(236, CGFloat(upcoming.count) * 38))
            }
            if playlist.canRemoveWaiting {
                Button("Play Queue", action: chrome.playWaiting).buttonStyle(.borderedProminent)
            }
        }.padding(16).frame(width: 320)
    }

    private func row(_ title: String, _ image: String, remove: @escaping () -> Void) -> some View {
        HStack {
            Label(title, systemImage: image).lineLimit(1)
            Spacer()
            removeButton(title, remove)
        }.frame(height: 26)
    }

    private func removeButton(_ title: String, _ remove: @escaping () -> Void) -> some View {
        Button(action: remove) { Image(systemName: "xmark.circle") }
            .help("Remove from queue").accessibilityLabel("Remove " + title)
    }
}
