import AppKit
import SwiftUI

// The populated Welcome view is bound to the session's Continue watching shelf.

/// A thin watched-fraction bar.
struct WatchedBar: View {
    static let thickness: CGFloat = 3
    static let inset: CGFloat = 3
    let fraction: Double
    var track: Color = .white.opacity(0.35)
    @AppStorage(Riviera.key) private var themed = false

    var body: some View {
        GeometryReader { proxy in
            ZStack(alignment: .leading) {
                Capsule().fill(track)
                Capsule().fill(themed ? Riviera.accent : Color.accentColor)
                    .frame(width: proxy.size.width * CGFloat(min(max(fraction, 0), 1)))
            }
        }
        .frame(height: Self.thickness)
    }
}

/// The history state as one short label: "✓ Finished", "30m left", "2m in · 4%".
func historyStateText(_ entry: HistoryEntry) -> String {
    entry.state == .finished ? "✓ Finished" : entry.stateLabel
}

/// The current queue entry waiting for Play.
struct WaitingBar: View {
    static let height: CGFloat = 44
    let waiting: WaitingVideo
    let play: () -> Void

    private var label: String {
        if waiting.asked { return "Do not play \(waiting.title) when the server answers" }
        return waiting.place > 0 ? "Play \(waiting.title) from \(waiting.clock)" : "Play \(waiting.title)"
    }

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "play.rectangle").foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 1) {
                Text(waiting.asked ? "Waiting for the Jellyfin server…" : waiting.heading).font(.system(size: 13, weight: .medium))
                Text(waiting.title).font(.caption).foregroundStyle(.secondary).help(waiting.title)
            }
            .lineLimit(1)
            Spacer(minLength: 8)
            if waiting.place > 0 {
                Text(waiting.clock).font(.caption.monospacedDigit()).foregroundStyle(.secondary)
            }
            if waiting.asked { ProgressView().controlSize(.small).accessibilityHidden(true) }
            HistoryButton("waiting-play", action: play) {
                Label(waiting.asked ? "Cancel" : "Play", systemImage: waiting.asked ? "xmark" : "play.fill")
                    .font(.system(size: 13, weight: .medium))
            }
            .buttonStyle(.bordered)
            .buttonBorderShape(.capsule)
            .accessibilityLabel(label)
        }
        .padding(.horizontal, 12)
        .frame(maxWidth: 640)
        .frame(height: Self.height)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10))
        .historyBounds("waiting")
    }
}

struct WelcomeView: View {
    let model: ContinueWatchingModel
    let posters: HistoryPosters
    var chrome: BrowserChrome? = nil
    var onBounds: ([String: HistoryControl]) -> Void = { _ in }

    @State private var hoveredEntry: String?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorScheme) private var scheme
    @AppStorage(Riviera.key) private var themed = false
    @AppStorage(Riviera.azureKey) private var azureLight = false

    private var riviera: Bool { themed && scheme == .light }
    private var azure: Bool { riviera && azureLight }
    private var paper: Color { azure ? PaletteRole.surface.swiftUI : Riviera.canvas }

    private static let compactThumbnail = CGSize(width: 128, height: 72)
    var body: some View {
        GeometryReader { area in
            welcome(inlineFooter: themed && area.size.width >= 800
                    && area.size.height - BrowserToolbar.height >= 450)
        }
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self, perform: onBounds)
    }

    private func welcome(inlineFooter: Bool) -> some View {
        VStack(spacing: 0) {
            GeometryReader { viewport in
                let width = max(0, viewport.size.width - 48)
                let narrow = width < 540
                let height = viewport.size.height - BrowserToolbar.height - (model.waiting == nil ? 0 : WaitingBar.height + 12)
                let compact = height < (narrow ? 390 : 350)
                let hero = themed && !model.showAll && !compact && !model.entries.isEmpty
                VStack(spacing: 0) {
                    if model.showAll {
                        heading(compact: compact).padding(.horizontal, 24)
                        collection.padding(.horizontal, 24).padding(.vertical, 12)
                    } else if compact {
                        let limit = max(80, height - (narrow ? 130 : 104))
                        VStack(spacing: 8) {
                            heading(compact: true)
                            compactShelf(width: min(width, max(432, limit * 4.5)), heightLimit: limit)
                        }
                        .frame(width: min(width, max(432, limit * 4.5)))
                        .frame(maxHeight: .infinity)
                    } else if let latest = model.entries.first {
                        home(latest, size: CGSize(width: viewport.size.width, height: height))
                    }
                    if let waiting = model.waiting {
                        WaitingBar(waiting: waiting, play: model.onPlayWaiting)
                            .padding(.horizontal, 24)
                            .padding(.vertical, 6)
                    }
                    if !inlineFooter {
                        actions(narrow: narrow, compact: compact)
                            .padding(.horizontal, 24)
                            .padding(.vertical, compact ? 6 : 10)
                    }
                }
                .padding(.top, hero ? 0 : BrowserToolbar.height)
                .frame(width: viewport.size.width, height: viewport.size.height)
                .onChange(of: hero, initial: true) { _, shown in chrome?.heroShown = shown }
                .historyBounds("drop-target")
                .overlay {
                    if model.dragActive {
                        RoundedRectangle(cornerRadius: 12)
                            .strokeBorder(Color.accentColor, lineWidth: 2)
                            .padding(6)
                            .allowsHitTesting(false)
                    }
                }
            }
            if inlineFooter {
                HStack(spacing: 0) {
                    actions(narrow: false, compact: false).padding(.horizontal, 20)
                    Divider().frame(height: 18)
                    HistoryFooter(privateSession: model.privateSession, inline: true, settings: model.showSettings)
                        .frame(width: 210)
                }
                .frame(height: 52)
                .overlay(alignment: .top) { Divider() }
            } else {
                HistoryFooter(privateSession: model.privateSession, settings: model.showSettings)
            }
        }
        .background(WindowDragBackground())
        .background(themed ? paper : Color.clear)
        .tint(themed ? Riviera.accent : nil)
    }

    private func home(_ latest: HistoryEntry, size: CGSize) -> some View {
        let inset = min(56, max(20, size.width * 0.04))
        let width = max(0, size.width - 2 * inset)
        // The themed artwork continues behind the top row.
        let height = themed
            ? BrowserToolbar.height + min(500, max(226, min(size.width * 0.43, size.height * 0.56)))
            : min(404, max(218, min(size.width * 0.34, size.height * 0.54)))
        let remote = latest.remoteId.flatMap { posters.library?.remoteViewing($0) }
        return ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                hero(latest, remote: remote, width: size.width, height: height, inset: inset)
                    .id(latest.id)
                    .background {
                        GeometryReader { place in
                            Color.clear.onChange(of: place.frame(in: .named("history-surface")).minY < -4, initial: true) {
                                chrome?.heroScrolled = $1
                            }
                        }
                    }
                if let preview = latest.previewFrom {
                    choices(latest, preview).padding(.horizontal, inset)
                }
                if model.entries.count > 1 {
                    nextCards(width: width, height: size.height)
                        .padding(.horizontal, inset)
                }
                if let library = posters.library, !model.privateSession {
                    HomeLibraryRails(library: library, width: width, openLibrary: model.onBrowseLibrary,
                                     excluding: remote?.id, active: model.shelfVisible)
                        .padding(.horizontal, inset)
                }
            }
            .frame(width: size.width, alignment: .leading)
            .padding(.bottom, 18)
            .background(WindowDragBackground())
            .historyBounds("shelf")
        }
        .background(WindowDragBackground())
    }

    private func lightWash(width: CGFloat) -> LinearGradient {
        if azure {
            // Keep the copy readable as it takes up more of a compact window.
            // At desktop size the right 42 percent of the picture is untinted.
            let narrow = width < 620
            return LinearGradient(stops: [
                .init(color: Color(nsColor: .fromSRGB(0xEFF7FF)), location: 0),
                .init(color: Color(nsColor: .fromSRGB(0xE6F3FF)).opacity(245 / 255), location: 0.12),
                .init(color: Color(nsColor: .fromSRGB(0xDEEEFF)).opacity(218 / 255), location: narrow ? 0.56 : 0.26),
                .init(color: Color(nsColor: .fromSRGB(0xD8ECFF)).opacity(143 / 255), location: narrow ? 0.76 : 0.35),
                .init(color: Color(nsColor: .fromSRGB(0xDAEDFF)).opacity(0), location: narrow ? 0.98 : 0.58)
            ], startPoint: .leading, endPoint: .trailing)
        }
        let end: CGFloat = width < 620 ? 0.55 : 0.40
        return LinearGradient(stops: [
            .init(color: Color(nsColor: .fromSRGB(0xF3F9F6)), location: 0),
            .init(color: Color(nsColor: .fromSRGB(0xEDF7F2)).opacity(0.94), location: 0.1),
            .init(color: Color(nsColor: .fromSRGB(0xEAF7F3)).opacity(0.72), location: end),
            .init(color: Color(nsColor: .fromSRGB(0xEAF8F3)).opacity(0), location: end + 0.18)
        ], startPoint: .leading, endPoint: .trailing)
    }

    @ViewBuilder
    private func backdrop(width: CGFloat) -> some View {
        if riviera {
            let fade = LinearGradient(stops: [
                .init(color: paper, location: 0),
                .init(color: paper.opacity(azure ? 82 / 255 : 0.32), location: 0.08),
                .init(color: paper.opacity(0), location: 0.26)
            ], startPoint: .bottom, endPoint: .top)
            if azure {
                fade.overlay { lightWash(width: width) }
            } else {
                lightWash(width: width).overlay { fade }
            }
            // The tabs of the top row are drawn over the artwork.
            LinearGradient(colors: [paper.opacity(0.78), paper.opacity(0)], startPoint: .top, endPoint: .bottom)
                .frame(height: 88).frame(maxHeight: .infinity, alignment: .top)
        } else if themed {
            LinearGradient(stops: [
                .init(color: Riviera.canvas, location: 0),
                .init(color: Color(nsColor: .fromSRGB(0x251832)).opacity(0.92), location: 0.17),
                .init(color: Color(nsColor: .fromSRGB(0x261735)).opacity(0.52), location: 0.37),
                .init(color: .clear, location: 0.72),
                .init(color: Color(nsColor: .fromSRGB(0x1A1029)).opacity(0.32), location: 1)
            ], startPoint: .bottom, endPoint: .top)
            LinearGradient(stops: [
                .init(color: Color(nsColor: .fromSRGB(0x1E132A)).opacity(0.72), location: 0),
                .init(color: Color(nsColor: .fromSRGB(0x201629)).opacity(0.50), location: 0.36),
                .init(color: .clear, location: 0.65)
            ], startPoint: .leading, endPoint: .trailing)
        } else {
            LinearGradient(stops: [
                .init(color: .black.opacity(0.85), location: 0),
                .init(color: .black.opacity(0.65), location: 0.35),
                .init(color: .black.opacity(0.07), location: 0.9),
            ], startPoint: .leading, endPoint: .trailing)
            LinearGradient(colors: [.clear, .black.opacity(0.42)], startPoint: .center, endPoint: .bottom)
        }
    }

    private func heroTitle(_ title: String, width: CGFloat, height: CGFloat, room: CGFloat) -> Text {
        if !themed {
            let size = min(56, max(30, width * 0.044))
            return Text(title).font(.system(size: size, weight: .bold)).tracking(-size * 0.035)
        }
        // A short title that would still wrap takes the smaller size too.
        let large = max(28, min(88, width * (riviera ? 0.085 : 0.055), height * 0.195))
        let long = title.count > 16 || large * 0.5 * CGFloat(title.count) > room
        let scale: CGFloat = riviera ? (long ? 0.056 : 0.085) : 0.055
        let size = max(28, min(88, width * scale, height * (long ? 0.15 : 0.195)))
        if !riviera {
            return Text(title).font(.system(size: size, weight: .regular)).tracking(-size * 0.05)
        }
        var label = Text(title)
        if !long, let space = title.firstIndex(of: " "), space == title.lastIndex(of: " ") {
            let last = Text(String(title[title.index(after: space)...])).italic()
            label = Text("\(String(title[...space]))\(last)")
        }
        return label.font(.custom("Georgia", fixedSize: size)).tracking(-size * 0.05)
    }

    private func hero(_ entry: HistoryEntry, remote: JellyfinTitle?, width: CGFloat, height: CGFloat,
                      inset: CGFloat) -> some View {
        let edge: CGFloat = themed ? 0 : 16
        let mask = RoundedRectangle(cornerRadius: edge, style: .continuous)
        let panelWidth = max(0, width - 2 * edge)
        let lightWidth: CGFloat = width < 620 ? 0.71 : (azure ? 0.31 : 0.42)
        let textWidth = panelWidth * (riviera ? lightWidth : (width < 620 ? 0.87 : 0.7))
        // The top row covers the upper edge of the themed artwork.
        let row = themed ? BrowserToolbar.height : 0
        let open = height - row
        let bottom = min(riviera ? 56 : 40, open * (riviera ? 0.13 : 0.085))
        let metadataInk = Color(nsColor: .fromSRGB(azure ? 0x27496D : 0x274D56))
        return ZStack(alignment: .bottomLeading) {
            HistoryPoster(entry: entry, posters: posters, privateSession: model.privateSession,
                          width: panelWidth, height: height, spotlight: true, showsProgress: false)
                .overlay { backdrop(width: width) }
                .clipShape(mask)
                // The picture is taller than its place. What is cut off still takes presses,
                // down to the History heading, and kept them from the window.
                .allowsHitTesting(false)
                // A click opens the entry and a drag moves the window. The artwork
                // continues behind the top row, whose presses belong to the row.
                .overlay { WindowDragArea { model.resume(entry) }.padding(.top, row) }
                .historyBounds("featured-preview", action: { model.resume(entry) })
                .accessibilityHidden(true)
                .contextMenu { menu(for: entry) }

            VStack(alignment: .leading, spacing: open < 250 ? 5 : 9) {
                heading(compact: false, overArtwork: true)
                heroTitle(entry.title, width: width, height: open, room: textWidth)
                    .lineLimit(2)
                    .minimumScaleFactor(0.68)
                    .frame(maxWidth: textWidth, alignment: .leading)
                    .historyBounds("title:\(entry.id)")
                    .accessibilityAddTraits(.isHeader)
                    .allowsHitTesting(false)
                HStack(spacing: 10) {
                    Text(metadata(entry, remote: remote))
                        .font(.system(size: width < 620 ? 12 : 14, weight: .medium))
                        .foregroundStyle(riviera ? metadataInk : .white.opacity(themed ? 1 : 0.82))
                        .lineLimit(1)
                    if entry.hasKaraoke {
                        KaraokeBadge(compact: true)
                            .historyBounds("karaoke-badge:\(entry.id)")
                    }
                }
                .frame(maxWidth: themed ? textWidth : nil, alignment: .leading)
                .allowsHitTesting(false)
                heroActions(entry, remote: remote, width: width, height: open)
                    .padding(.top, open < 250 ? 6 : 12)
            }
            .padding(.horizontal, max(16, inset - edge))
            .frame(maxHeight: themed ? open - bottom - 4 : nil, alignment: .bottomLeading)
            .padding(.bottom, bottom)
        }
        .foregroundStyle(themed ? Riviera.ink : .white)
        .environment(\.colorScheme, riviera ? .light : .dark)
        .frame(width: panelWidth, height: height)
        .padding(.horizontal, edge)
        .padding(.top, themed ? 0 : 10)
    }

    private func metadata(_ entry: HistoryEntry, remote: JellyfinTitle?) -> String {
        let origin = entry.remoteId != nil ? "Jellyfin" : entry.category == .youtube ? "YouTube"
            : entry.source.kind == .local ? "On My Mac" : "Online"
        return [remote?.caption, origin, LocalEditionText.clock(entry.duration), entry.device]
            .compactMap { $0 }.joined(separator: "   ·   ")
    }

    private func playbackLabel(_ entry: HistoryEntry) -> String {
        Self.playbackLabel(entry, remote: entry.remoteId.flatMap { posters.library?.remoteViewing($0) })
    }

    /// `remote`: the film in the library that the entry stands for.
    static func playbackLabel(_ entry: HistoryEntry, remote: JellyfinTitle?) -> String {
        if remote?.asksForVersion == true { return "Choose version" }
        return entry.resumeFrom == nil ? "Play" : "Resume"
    }

    private func heroActions(_ entry: HistoryEntry, remote: JellyfinTitle?, width: CGFloat, height: CGFloat) -> some View {
        let label = Self.playbackLabel(entry, remote: remote)
        let radius: CGFloat = width < 620 ? 36 : 42
        let below = riviera && width >= 620 && height >= 280
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: width < 620 ? 10 : 18) {
                playButton(entry, label: label, width: width, height: radius)
                if !below, entry.state == .progress {
                    watchProgress(entry, label: label, width: width, height: radius, below: false)
                }
                if let library = posters.library, remote != nil {
                    HistoryButton("home-details", action: { model.showDetails(entry, in: library) }) {
                        Image(systemName: "info.circle")
                            .font(.system(size: 18))
                            .frame(width: radius, height: radius)
                            .background(.white.opacity(riviera ? 0.76 : 0.16), in: Circle())
                            .contentShape(Circle())
                    }
                    .accessibilityLabel("Show details for \(entry.title)")
                    .help("Show details")
                }
                more(entry, overHero: true)
            }
            if below, entry.state == .progress {
                watchProgress(entry, label: label, width: width, height: 22, below: true)
            }
        }
        .buttonStyle(.plain)
    }

    private func playButton(_ entry: HistoryEntry, label: String, width: CGFloat, height: CGFloat) -> some View {
        return HistoryButton(entry.id, action: { model.resume(entry) }) {
            Label(label, systemImage: "play.fill")
                .font(.system(size: width < 620 ? 13 : 15, weight: .semibold))
                .padding(.horizontal, width < 620 ? 14 : 20)
                .frame(height: height)
                .foregroundStyle(themed ? PaletteRole.onAccent.swiftUI : .black)
                .background(themed ? Riviera.accent : Color.white, in: Capsule())
                .contentShape(Capsule())
                .historyBounds("action:\(label):\(entry.id)")
                .historyBounds("play:\(entry.id)")
        }
        .fixedSize()
        .accessibilityLabel("\(label) \(entry.title)")
        .contextMenu { menu(for: entry) }
    }

    private func watchProgress(_ entry: HistoryEntry, label: String, width: CGFloat, height: CGFloat, below: Bool) -> some View {
        let layout = below ? AnyLayout(HStackLayout(spacing: 10)) : AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
        return HistoryButton("resume-progress", action: { model.resume(entry) }) {
            layout {
                WatchedBar(fraction: entry.progress, track: riviera ? Riviera.ink.opacity(0.24) : .white.opacity(0.35))
                    .historyBounds("progress:\(entry.id)")
                Text(historyStateText(entry)).font(.caption.monospacedDigit()).lineLimit(1)
                    .layoutPriority(1)
            }
            .frame(width: below ? min(248, width * 0.38) : min(152, width * 0.22), height: height)
            .contentShape(Rectangle())
        }
        .accessibilityLabel("\(label), \(historyStateText(entry))")
    }

    @ViewBuilder
    private func nextCards(width: CGFloat, height: CGFloat) -> some View {
        if themed {
            historyRail(width: width)
        } else {
            resumeRows(width: width, height: height)
        }
    }

    private func historyRail(width: CGFloat) -> some View {
        let columns = min(riviera ? 6 : 5, max(2, Int((width + 16) / 174)))
        let span = max(1, floor((width + 16) / CGFloat(columns)) - 16)
        let thumb = CGSize(width: span, height: (span * 9 / 16).rounded())
        return VStack(alignment: .leading, spacing: 6) {
            HistoryButton("home-history", action: model.showHistory) {
                HStack(spacing: 6) {
                    Text("History").font(.system(size: 22, weight: .semibold)).tracking(-0.6)
                    Image(systemName: "chevron.right").font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Riviera.muted)
                }
                .foregroundStyle(Riviera.ink)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            ScrollView(.horizontal) {
                LazyHStack(alignment: .top, spacing: 16) {
                    ForEach(model.entries.dropFirst().prefix(12)) { entry in
                        historyTile(entry, size: thumb)
                    }
                }
                .padding(.vertical, 4)
                .background(WindowDragBackground())
            }
            .frame(width: width)
        }
    }

    private func historyTile(_ entry: HistoryEntry, size: CGSize) -> some View {
        HistoryButton(entry.id, action: { model.resume(entry) }) {
            VStack(alignment: .leading, spacing: 4) {
                artwork(entry, size: size)
                    .historyBounds("thumbnail:\(entry.id)")
                    .padding(.bottom, 3)
                Text(entry.title).font(.system(size: 14, weight: .semibold)).foregroundStyle(Riviera.ink)
                    .historyBounds("title:\(entry.id)")
                HStack(spacing: 4) {
                    Text(caption(entry)).font(.caption.monospacedDigit()).foregroundStyle(Riviera.muted)
                    if entry.hasKaraoke {
                        KaraokeBadge(compact: true).historyBounds("karaoke-badge:\(entry.id)")
                    }
                }
            }
            .lineLimit(1)
            .frame(width: size.width, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(entry.title)
        .contextMenu { menu(for: entry) }
        .overlay(alignment: .topLeading) {
            if hoveredEntry == entry.id { more(entry).padding(4) }
        }
        .onHover { hover($0, over: entry) }
    }

    private func resumeRows(width: CGFloat, height: CGFloat) -> some View {
        let count = width >= 910 && model.entries.count > 3 ? 3 : 2
        let cardWidth = min(410, floor((width - CGFloat(count - 1) * 16) / CGFloat(count)))
        let imageWidth = floor(min(160, cardWidth * 0.44, height * 0.28))
        let thumb = CGSize(width: imageWidth, height: (imageWidth * 9 / 16).rounded())
        return ScrollView(.horizontal) {
            LazyHStack(spacing: 16) {
                ForEach(model.entries.dropFirst().prefix(12)) { entry in
                    resumeRow(entry, width: cardWidth, thumbnail: thumb, compact: cardWidth < 285)
                        .overlay(alignment: .topLeading) {
                            if hoveredEntry == entry.id { more(entry).padding(4) }
                        }
                        .onHover { hover($0, over: entry) }
                }
            }
            .background(WindowDragBackground())
        }
        .frame(width: width, height: thumb.height)
    }

    private func heading(compact: Bool, overArtwork: Bool = false) -> some View {
        let kicker = themed && overArtwork
        let lightLabel = azure ? PaletteRole.link.swiftUI : Riviera.accent
        let label = riviera ? lightLabel : Color(nsColor: .fromSRGB(0xFFF2E1))
        let arrow = riviera ? Riviera.ink : Color.white
        return HStack(spacing: 12) {
            Text(model.recent ? "Recent" : model.showAll ? "All in Continue Watching" : "Continue watching")
                .font(.system(size: kicker ? 12 : overArtwork ? 14 : compact ? 18 : 26, weight: .bold))
                .tracking(kicker ? (riviera ? 1.6 : 2.2) : overArtwork ? 0 : compact ? -0.3 : -0.65)
                .textCase(kicker ? .uppercase : nil)
                .foregroundStyle(kicker ? label : overArtwork ? .white.opacity(0.85) : Color(nsColor: .labelColor))
                .lineLimit(1)
                .minimumScaleFactor(0.8)
                .accessibilityAddTraits(.isHeader)
                .historyBounds("shelf-title")
            Spacer(minLength: 0)
            HistoryButton("shelf-arrow", action: {
                if model.canExpand { model.showAll.toggle() } else { model.showHistory() }
            }) {
                HStack(spacing: 5) {
                    if model.canExpand {
                        if model.showAll { Image(systemName: "chevron.backward") }
                        Text(model.showAll ? "Back" : "Show all (\(model.entries.count))")
                    } else {
                        Image(systemName: "clock.arrow.circlepath")
                        Text("History")
                    }
                    if !model.showAll { Image(systemName: "chevron.forward").font(.caption.weight(.semibold)) }
                }
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(overArtwork ? arrow : themed ? Riviera.accent : Color(nsColor: .linkColor))
                .padding(.horizontal, overArtwork ? 12 : 0)
                .frame(height: 30)
                .background(riviera && overArtwork ? .white.opacity(0.82) : Color.black.opacity(overArtwork ? 0.42 : 0), in: Capsule())
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(model.canExpand ? (model.showAll ? "Back to Home" : "Show all") : "Show History (⌘Y)")
            .fixedSize()
        }
        .frame(height: 32)
        .historyBounds("shelf-heading")
    }

    private var collection: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 175, maximum: 310), spacing: 16)],
                      alignment: .leading, spacing: 20) {
                ForEach(model.entries) { entry in
                    VStack(alignment: .leading, spacing: 5) {
                        HistoryButton(entry.id, action: { model.resume(entry) }) {
                            VStack(alignment: .leading, spacing: 5) {
                                Color.clear.aspectRatio(16 / 9, contentMode: .fit).overlay {
                                    GeometryReader { area in artwork(entry, size: area.size) }
                                }
                                Text(entry.title).font(.headline).lineLimit(1)
                                Text(caption(entry)).foregroundStyle(.secondary).lineLimit(1)
                            }.contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .onHover { hover($0, over: entry) }
                        .overlay(alignment: .topTrailing) { more(entry).padding(5) }
                        if let preview = entry.previewFrom { choices(entry, preview) }
                    }.contextMenu { menu(for: entry) }
                }
            }.padding(.trailing, 8).background(WindowDragBackground())
        }
    }

    private func caption(_ entry: HistoryEntry) -> String {
        let source = entry.remoteId != nil ? "Jellyfin" : entry.category == .youtube ? "YouTube" : nil
        return [historyStateText(entry), source, entry.device].compactMap { $0 }.joined(separator: " · ")
    }

    private func choices(_ entry: HistoryEntry, _ preview: Double) -> some View {
        ResumeChoices(main: entry.position, preview: preview,
                      resume: { model.resume(entry) }, show: { model.resume(entry, preview: true) })
    }

    private func more(_ entry: HistoryEntry, overHero: Bool = false) -> some View {
        let light = overHero && riviera
        let diameter: CGFloat = overHero && themed ? 36 : 26
        return Menu { menu(for: entry) } label: {
            Image(systemName: "ellipsis").font(.body.bold()).foregroundStyle(light ? Riviera.ink : .white)
                .frame(width: diameter, height: diameter)
                .background(light ? .white.opacity(0.76) : Color.black.opacity(0.65), in: Circle())
        }.menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
            .accessibilityLabel("More actions for \(entry.title)")
    }

    @ViewBuilder
    private func compactShelf(width: CGFloat, heightLimit: CGFloat) -> some View {
        if let latest = model.entries.first {
            if model.entries.count == 1 {
                resumeRow(latest, width: width, thumbnail: Self.compactThumbnail, lead: true)
                    .id(latest.id)
                    .onHover { hover($0, over: latest) }
                    .historyBounds("shelf")
            } else {
                let height = floor(min(heightLimit, width * 0.45 * 9 / 16) / 2) * 2
                let cover = CGSize(width: (height * 16 / 9).rounded(), height: height)
                let sideWidth = max(0, width - cover.width - 12)
                let rowHeight = max(0, (height - 6) / 2)
                let thumbnail = CGSize(width: (rowHeight * 16 / 9).rounded(), height: rowHeight)
                HStack(alignment: .center, spacing: 12) {
                    compactLead(latest, size: cover)
                        .id(latest.id)
                    VStack(spacing: 6) {
                        ForEach(model.visible.dropFirst()) { entry in
                            resumeRow(entry, width: sideWidth, thumbnail: thumbnail, compact: true)
                                .onHover { hover($0, over: entry) }
                        }
                    }
                }
                .historyBounds("shelf")
            }
        }
    }

    private func compactAction(_ entry: HistoryEntry) -> some View {
        let label = playbackLabel(entry)
        return Text(label)
            .font(.caption.bold())
            .fixedSize()
            .historyBounds("action:\(label):\(entry.id)")
    }

    // The title lives inside the leading poster only when there is no space
    // for a separate caption. Leave its original progress bar unobstructed.
    private func compactLead(_ entry: HistoryEntry, size: CGSize) -> some View {
        HistoryButton(entry.id, action: { model.resume(entry) }) {
            HistoryPoster(entry: entry, posters: posters, privateSession: model.privateSession,
                          width: size.width, height: size.height)
                .historyBounds("thumbnail:\(entry.id)")
                .overlay(alignment: .bottomLeading) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(entry.title)
                            .font(.system(size: 13, weight: .semibold))
                            .historyBounds("title:\(entry.id)")
                        HStack(spacing: 5) {
                            compactAction(entry)
                            Text(historyStateText(entry)).font(.caption).monospacedDigit()
                            if entry.hasKaraoke {
                                KaraokeBadge(compact: true).environment(\.colorScheme, .dark)
                                    .historyBounds("karaoke-badge:\(entry.id)")
                            }
                        }
                    }
                    .lineLimit(1)
                    .foregroundStyle(.white)
                    .padding(.horizontal, 8)
                    .padding(.bottom, 6)
                    .padding(.top, 20)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(LinearGradient(colors: [.clear, .black.opacity(0.72), .black.opacity(0.88)],
                                               startPoint: .top, endPoint: .bottom))
                    .historyBounds("caption:\(entry.id)")
                    .padding(.bottom, entry.state == .progress ? WatchedBar.inset + WatchedBar.thickness : 0)
                }
                .clipShape(RoundedRectangle(cornerRadius: 7))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(entry.title)
        .contextMenu { menu(for: entry) }
    }

    private func artwork(_ entry: HistoryEntry, size: CGSize) -> some View {
        let hovered = hoveredEntry == entry.id
        return HistoryPoster(entry: entry, posters: posters, privateSession: model.privateSession,
                             width: size.width, height: size.height)
            .overlay {
                if entry.isAvailable && hovered {
                    let diameter: CGFloat = min(32, size.height * 0.7)
                    Image(systemName: "play.fill")
                        .font(.system(size: diameter * 0.39, weight: .bold))
                        .padding(.leading, 2)
                        .foregroundStyle(.black.opacity(0.85))
                        .frame(width: diameter, height: diameter)
                        .background(.white, in: Circle())
                        .shadow(color: .black.opacity(0.22), radius: 6, y: 2)
                        .scaleEffect(hovered && !reduceMotion ? 1.06 : 1)
                        .historyBounds("play:\(entry.id)")
                        .allowsHitTesting(false)
                        .accessibilityHidden(true)
                }
            }
            .animation(reduceMotion ? nil : .easeOut(duration: 0.16), value: hovered)
    }

    private func hover(_ inside: Bool, over entry: HistoryEntry) {
        if inside { hoveredEntry = entry.id }
        else if hoveredEntry == entry.id { hoveredEntry = nil }
    }

    private func resumeRow(_ entry: HistoryEntry, width: CGFloat, thumbnail: CGSize, compact: Bool = false, lead: Bool = false) -> some View {
        return HistoryButton(entry.id, action: { model.resume(entry) }) {
            HStack(spacing: compact ? 8 : 12) {
                artwork(entry, size: thumbnail)
                    .historyBounds("thumbnail:\(entry.id)")
                VStack(alignment: .leading, spacing: 3) {
                    Text(entry.title)
                        .font(.system(size: compact ? 13 : 15, weight: .semibold))
                        .foregroundStyle(Color(nsColor: .labelColor))
                        .lineLimit(compact ? 1 : 2)
                        .historyBounds("title:\(entry.id)")
                    HStack(spacing: 8) {
                        if lead { compactAction(entry) }
                        Text(caption(entry))
                            .font(compact ? .caption : .callout)
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                        if entry.hasKaraoke {
                            KaraokeBadge(compact: true)
                                .historyBounds("karaoke-badge:\(entry.id)")
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(width: width, height: thumbnail.height, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(entry.source.kind == .local ? "\(entry.title)\n\(entry.source.location)" : entry.title)
        .contextMenu { menu(for: entry) }
    }

    @ViewBuilder private func menu(for entry: HistoryEntry) -> some View {
        Button(playbackLabel(entry), systemImage: "play.fill") { model.resume(entry) }
        if entry.previewFrom != nil {
            Button("Play short viewing", systemImage: "clock.arrow.circlepath") { model.resume(entry, preview: true) }
        }
        Button("Play Next", systemImage: "text.insert") { model.enqueue(entry) }
        Button(entry.category == .series ? "Remove Series from Continue" : "Remove from Continue",
               systemImage: "eye.slash") { model.hide(entry) }
        if entry.hasKaraoke {
            Button("Open in Karaoke", systemImage: "music.mic") { model.openInKaraoke(entry) }
        }
    }

    private func openLabel(_ title: LocalizedStringKey, symbol: String) -> some View {
        Label(title, systemImage: symbol)
            .labelStyle(.titleAndIcon)
            .font(.system(size: 13, weight: .medium))
            // The two SF Symbols have different optical bounds. Give them
            // identical content boxes so the native bezels share a baseline.
            .frame(width: 112, height: 18)
    }

    private func actions(narrow: Bool, compact: Bool) -> some View {
        let layout = narrow ? AnyLayout(VStackLayout(spacing: 6)) : AnyLayout(HStackLayout(spacing: 12))
        return layout {
            HStack(spacing: 8) {
                HistoryButton("open-file-button", action: model.openFile) {
                    openLabel("Open File…", symbol: "folder")
                }
                .buttonStyle(.borderedProminent)
                .help("Choose a file to play")
                HistoryButton("open-url-button", action: model.openURL) {
                    openLabel("Open URL…", symbol: "link")
                }
                .buttonStyle(.bordered)
                .help("Play a link")
            }
            .buttonBorderShape(.capsule)
            .controlSize(.large)
            .fixedSize()
            .frame(minHeight: 32)
            Label("Drop a video here", systemImage: "tray.and.arrow.down")
                .font(compact ? .caption : .callout)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: narrow ? .center : .trailing)
                .accessibilityHint("You can also drop a folder or link.")
                .allowsHitTesting(false)
        }
    }
}
