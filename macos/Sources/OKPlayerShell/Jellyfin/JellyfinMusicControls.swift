import SwiftUI

struct MusicTrackRow: View {
    let library: JellyfinLibrary
    let album: JellyfinNode
    let track: JellyfinNode
    var queued = false
    /// A playlist position differs from the album track number.
    var numbered = true
    @State private var hovering = false

    var body: some View {
        let current = library.musicTrack?.id == track.id && library.musicAlbum?.id == album.id
        let active = current && !library.musicPaused
        let action = active ? "Pause" : "Play"
        let id = (queued ? "music.queued:" : "music.track:") + track.id
        HistoryButton(id, action: {
            if current { library.toggleMusic() }
            else if queued { library.playQueuedMusic(track) }
            else { library.playMusic(album, from: track) }
        }) {
            HStack(spacing: 12) {
                Group {
                    if hovering {
                        Image(systemName: active ? "pause.fill" : "play.fill")
                    } else if current {
                        Image(systemName: active ? "waveform" : "pause.fill")
                    } else if numbered, let number = track.number {
                        Text(String(number)).monospacedDigit()
                    } else {
                        Image(systemName: "music.note")
                    }
                }
                .font(.system(size: 14)).frame(minWidth: 22)
                .foregroundStyle(current ? PaletteRole.link.swiftUI : PaletteRole.textMuted.swiftUI)
                VStack(alignment: .leading, spacing: 2) {
                    Text(track.title).font(.system(size: 15, weight: current ? .semibold : .regular))
                        .foregroundStyle(current ? PaletteRole.link.swiftUI : PaletteRole.text.swiftUI)
                        .lineLimit(2).multilineTextAlignment(.leading)
                    if let by = track.musicArtist, !queued && by != album.musicArtist {
                        Text(by).font(.system(size: 13)).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                    }
                }
                Spacer(minLength: 0)
                if let duration = track.duration.flatMap(LocalEditionText.clock) {
                    Text(duration).font(.system(size: 13)).monospacedDigit()
                        .foregroundStyle(PaletteRole.textMuted.swiftUI).fixedSize()
                }
            }
            .padding(.horizontal, 9).padding(.vertical, 7).frame(maxWidth: .infinity, minHeight: 48)
            .background {
                if current || hovering {
                    RoundedRectangle(cornerRadius: 9)
                        .fill(current ? PaletteRole.selected.swiftUI : PaletteRole.surfaceRaised.swiftUI)
                } else {
                    VStack(spacing: 0) {
                        Spacer()
                        Rectangle().fill(PaletteRole.borderSubtle.swiftUI).frame(height: 0.5)
                    }
                }
            }
            .contentShape(Rectangle())
        }
        .onHover { hovering = $0 }
        .help(action + " " + track.title)
        .accessibilityLabel([action + " " + track.title, track.musicArtist, track.duration.flatMap(LocalEditionText.clock)]
            .compactMap { $0 }.joined(separator: ", "))
        .accessibilityAddTraits(current ? .isSelected : [])
    }
}

struct MusicTransport: View {
    let library: JellyfinLibrary
    let chrome: BrowserChrome
    let album: JellyfinNode
    let track: JellyfinNode
    let width: CGFloat
    let detailVisible: Bool
    @Binding var showingQueue: Bool
    var reveal: () -> Void

    var body: some View {
        let inset: CGFloat = width < 630 ? 10 : 22
        let wing = max(0, (width - 2 * inset - 134) / 2)
        VStack(spacing: 6) {
            Group {
                if let duration = track.duration, duration.isFinite, duration > 0 {
                    MusicSeek(library: library, track: track, duration: duration).id(ObjectIdentifier(track))
                } else {
                    Text("Duration unavailable").font(.caption).foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
            }.frame(height: 22)
            ZStack {
                HStack(spacing: 0) {
                    current.frame(width: wing, alignment: .leading)
                    Spacer(minLength: 0)
                    HStack(spacing: width < 630 ? 4 : 10) {
                        if library.musicSession.updateVolume != nil {
                            MusicVolume(chrome: chrome, library: library, width: wing)
                        }
                        queueButton
                    }
                    .frame(width: wing, alignment: .trailing)
                }
                transport
            }.frame(height: 48)
        }
        .padding(.horizontal, inset)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(PaletteRole.surface.swiftUI)
        .overlay(alignment: .top) { Rectangle().fill(PaletteRole.borderSubtle.swiftUI).frame(height: 1) }
        .onAppear { library.albumAppeared(album) }
    }

    private var current: some View {
        HistoryButton("music.current", action: reveal) {
            HStack(spacing: 9) {
                if detailVisible {
                    Label("Show album", systemImage: "opticaldisc")
                        .foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
                } else {
                    if width >= 520 {
                        MusicArt(library: library, album: album, small: true)
                            .frame(width: 44, height: 44)
                    }
                    VStack(alignment: .leading, spacing: 3) {
                        Text(track.title).font(.system(size: 15, weight: .semibold))
                        Text(track.musicArtist ?? album.musicArtist ?? album.title)
                            .font(.system(size: 13)).foregroundStyle(PaletteRole.textMuted.swiftUI)
                    }.lineLimit(1)
                }
            }.frame(maxWidth: .infinity, minHeight: 38, alignment: .leading).contentShape(Rectangle())
        }
        .help(detailVisible ? "Show album " + album.title : "Now Playing")
        .accessibilityLabel(detailVisible ? "Show album " + album.title : "Now Playing, " + track.title)
    }

    private var queueButton: some View {
        HistoryButton("music.queue", action: { showingQueue.toggle() }) {
            HStack(spacing: 7) {
                Image(systemName: "list.bullet").font(.system(size: 16, weight: .semibold))
                if width >= 800 { Text("Up Next").font(.system(size: 13, weight: .medium)) }
            }
            .fixedSize().padding(.horizontal, 7).frame(minWidth: 30, minHeight: 34).contentShape(Rectangle())
            .foregroundStyle(showingQueue ? PaletteRole.link.swiftUI : PaletteRole.text.swiftUI)
            .background(showingQueue ? PaletteRole.selected.swiftUI : .clear, in: RoundedRectangle(cornerRadius: 8))
        }
        .accessibilityLabel("Up Next").accessibilityAddTraits(showingQueue ? .isSelected : [])
        .help("Up Next")
    }

    private var transport: some View {
        let queue = library.musicQueue
        let index = queue.firstIndex { $0.id == track.id }
        let paused = library.musicPaused
        return HStack(spacing: width < 630 ? 6 : 12) {
            HistoryButton("music.prev", action: { library.stepMusic(-1) }) {
                Image(systemName: "backward.end.fill").frame(width: 28, height: 30).contentShape(Rectangle())
            }
            .help("Previous song").accessibilityLabel("Previous song")
            HistoryButton("music.toggle", action: library.toggleMusic) {
                Image(systemName: paused ? "play.fill" : "pause.fill")
                    .frame(width: 44, height: 44)
                    .foregroundStyle(PaletteRole.onAccent.swiftUI)
                    .background(PaletteRole.accent.swiftUI, in: Circle())
                    .contentShape(Circle())
            }
            .help(paused ? "Play" : "Pause").accessibilityLabel(paused ? "Play" : "Pause")
            HistoryButton("music.next", action: { library.stepMusic(1) }) {
                Image(systemName: "forward.end.fill").frame(width: 28, height: 30).contentShape(Rectangle())
            }
            .disabled(index.map { $0 + 1 >= queue.count } ?? true)
            .help("Next song").accessibilityLabel("Next song")
        }
        .font(.system(size: 16, weight: .semibold)).fixedSize()
    }

}

/// Both decoders take their gain from the primary session. Muting never
/// writes zero to the user's chosen level.
private struct MusicVolume: View {
    let chrome: BrowserChrome
    let library: JellyfinLibrary
    let width: CGFloat
    @State private var editing = false
    @State private var text = ""
    @FocusState private var focused: Bool

    private var volume: VolumeView {
        let level = chrome.level
        let maximum = 130.0
        let number = level.formatted(.number.locale(Locale(identifier: "en_US_POSIX")).precision(.fractionLength(0...1)))
        return VolumeView(level: level, max: maximum, fraction: level / maximum,
                          unityFraction: VolumeView.unityLevel / maximum, muted: chrome.muted,
                          boosted: level > VolumeView.unityLevel, readout: number + "%")
    }

    private var speaker: String {
        if chrome.muted { return "speaker.slash.fill" }
        if chrome.level == 0 { return "speaker.fill" }
        if chrome.level < VolumeView.unityLevel / 3 { return "speaker.wave.1.fill" }
        if chrome.level < VolumeView.unityLevel * 2 / 3 { return "speaker.wave.2.fill" }
        return "speaker.wave.3.fill"
    }

    private func resetRequested() -> Bool {
        guard let event = NSApp.currentEvent, event.modifierFlags.contains(.option),
              event.type == .leftMouseUp || event.type == .leftMouseDown else { return false }
        library.musicSession.updateVolume?(VolumeView.unityLevel)
        return true
    }

    var body: some View {
        let current = volume
        let mute = chrome.muted ? "Unmute" : "Mute"
        HStack(spacing: 3) {
            HistoryButton("music.mute", action: {
                if !resetRequested() { chrome.toggleMute() }
            }) {
                Image(systemName: speaker).frame(width: 27, height: 32).contentShape(Rectangle())
            }
            .help(mute + " · Option-click: 100%").accessibilityLabel(mute)
            .accessibilityValue(chrome.muted ? "Muted" : current.readout)
            if width >= 216 {
                MusicVolumeTrack(volume: current) { library.musicSession.updateVolume?($0) }
                    .frame(width: min(196, width - (width >= 311 ? 188 : 132)), height: 32)
                    .historyBounds("music.volume")
            }
            if editing {
                TextField("Volume", text: $text).focused($focused).frame(width: 46)
                    .onAppear { focused = true }
                    .onSubmit {
                        if let value = VolumeEntry.level(text.trimmingCharacters(in: CharacterSet(charactersIn: "% "))) {
                            library.musicSession.updateVolume?(value)
                        }
                        editing = false
                    }
                    .onExitCommand { editing = false }
                    .onChange(of: focused) { _, active in if !active { editing = false } }
            } else {
                HistoryButton("music.percent", action: {
                    guard !resetRequested() else { return }
                    text = VolumeEntry.display(current.readout).number
                    editing = true
                }) {
                    Text(current.readout).monospacedDigit().lineLimit(1).minimumScaleFactor(0.78)
                        .frame(width: 46, height: 32).contentShape(Rectangle())
                }
                .accessibilityLabel("Set volume, " + current.readout)
                .help("Set volume from 0 to 130% · Option-click: 100%")
            }
        }
    }
}

/// Use the same track, boost mark, focus and arrow keys as the movie controls.
private struct MusicVolumeTrack: NSViewRepresentable {
    let volume: VolumeView
    let update: (Double) -> Void

    func makeNSView(context: Context) -> Track { Track() }

    func updateNSView(_ view: Track, context: Context) {
        let slider = view.slider
        slider.volume = volume
        slider.setAccessibilityValue(volume.readout)
        slider.toolTip = volume.readout + " · Option-click: 100%"
        slider.setAccessibilityHelp("Option-click to set volume to 100%")
        slider.onFraction = { update(VolumeTrack.level(atFraction: $0, maximum: volume.max)) }
        slider.onNudge = { update(min(volume.max, max(0, volume.level + $0))) }
        view.reset = { update(VolumeView.unityLevel) }
    }

    /// Capture the reset press before the slider sends its first drag value.
    final class Track: NSView {
        let slider = VolumeSliderView()
        var reset: () -> Void = {}

        init() {
            super.init(frame: .zero)
            slider.onThemedSurface = true
            slider.autoresizingMask = [.width, .height]
            addSubview(slider)
        }

        required init?(coder: NSCoder) { fatalError("Use init()") }

        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

        override func hitTest(_ point: NSPoint) -> NSView? {
            guard let target = super.hitTest(point) else { return nil }
            if NSApp.currentEvent?.modifierFlags.contains(.option) == true { return self }
            return target
        }

        override func mouseDown(with event: NSEvent) {
            if event.modifierFlags.contains(.option) { reset() }
            else { slider.mouseDown(with: event) }
        }
    }
}

private struct MusicSeek: View {
    let library: JellyfinLibrary
    let track: JellyfinNode
    let duration: Double
    @State private var scrubbing = false
    @State private var pending: Double?

    var body: some View {
        let time = min(duration, max(0, pending ?? library.musicPosition))
        let elapsed = LocalEditionText.clock(time) ?? "0:00"
        let total = LocalEditionText.clock(duration) ?? "0:00"
        return HStack(spacing: 8) {
            Text(elapsed).fixedSize()
            Slider(value: Binding(get: { time }, set: { seconds in
                if scrubbing { pending = seconds } else { seek(seconds) }
            }), in: 0...duration, onEditingChanged: { editing in
                scrubbing = editing
                if !editing, let seconds = pending {
                    pending = nil
                    seek(seconds)
                }
            })
            .controlSize(.small).tint(PaletteRole.link.swiftUI).historyBounds("music.seek")
            .accessibilityLabel("Song position").accessibilityValue(elapsed + " of " + total)
            Text(total).fixedSize()
        }
        .font(.system(size: 11)).monospacedDigit().foregroundStyle(PaletteRole.textMuted.swiftUI)
    }

    private func seek(_ seconds: Double) {
        guard library.musicTrack?.id == track.id else { return }
        library.seekMusic(seconds)
    }
}

struct MusicQueueView: View {
    let library: JellyfinLibrary
    let album: JellyfinNode
    let track: JellyfinNode
    let close: () -> Void
    var save: (() -> Void)?

    var body: some View {
        let queue = library.musicQueue
        let index = queue.firstIndex { $0 === track }
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Up Next").font(.title2.bold())
                    if let index {
                        Text("\(album.title) · \(index + 1) of \(queue.count)").lineLimit(1)
                            .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
                    }
                }
                Spacer()
                if let save {
                    HistoryButton("music.queue.save", action: save) {
                        Image(systemName: "plus").frame(width: 28, height: 28).contentShape(Rectangle())
                    }.help("Save to Playlists…").accessibilityLabel("Save to Playlists")
                }
                HistoryButton("music.queue.close", action: close) {
                    Image(systemName: "xmark").frame(width: 28, height: 28).contentShape(Rectangle())
                }.help("Close Up Next").accessibilityLabel("Close Up Next")
            }
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        if let index, index > 0 {
                            heading("Played")
                            ForEach(queue.prefix(index)) { item in row(item) }
                        }
                        heading("Now playing").id("current")
                        MusicTrackRow(library: library, album: album, track: track, queued: true)
                        if let index, index + 1 < queue.count {
                            heading("Up next")
                            ForEach(queue.dropFirst(index + 1)) { item in row(item) }
                        } else {
                            Text("End of album").foregroundStyle(PaletteRole.textMuted.swiftUI).padding(.vertical, 12)
                        }
                    }
                }
                .onChange(of: track.id, initial: true) { _, _ in
                    if (index ?? 0) > 2 { proxy.scrollTo("current", anchor: .top) }
                    else if let first = queue.first { proxy.scrollTo(first.id, anchor: .top) }
                }
            }
        }
        .padding(16).frame(maxHeight: .infinity, alignment: .top)
        .background(PaletteRole.surface.swiftUI)
        .overlay(alignment: .leading) { Rectangle().fill(PaletteRole.borderSubtle.swiftUI).frame(width: 1) }
    }

    private func heading(_ text: String) -> some View {
        Text(text).font(.subheadline.weight(.semibold)).foregroundStyle(PaletteRole.textMuted.swiftUI)
            .padding(.top, 13).padding(.horizontal, 8).padding(.bottom, 6)
    }

    private func row(_ item: JellyfinNode) -> some View {
        HStack(spacing: 4) {
            MusicTrackRow(library: library, album: album, track: item, queued: true)
            Menu {
                Button("Play Next") { library.editMusicQueue(item, .playNext) }
                Button("Move to End") { library.editMusicQueue(item, .moveToEnd) }
                    .disabled(library.musicQueue.last === item)
                Divider()
                Button("Remove from Queue") { library.editMusicQueue(item, .remove) }
            } label: {
                Image(systemName: "ellipsis").frame(width: 26, height: 28).contentShape(Rectangle())
            }.menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
                .accessibilityLabel("Queue actions for " + item.title)
                .disabled(library.musicLoading)
        }
    }
}
