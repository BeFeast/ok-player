import AppKit
import SwiftUI

// The populated Welcome view is bound to the session's Continue watching shelf.

/// A thin watched-fraction bar.
struct WatchedBar: View {
    static let thickness: CGFloat = 3
    static let inset: CGFloat = 3
    let fraction: Double

    var body: some View {
        GeometryReader { proxy in
            ZStack(alignment: .leading) {
                Capsule().fill(.white.opacity(0.35))
                Capsule().fill(Color.accentColor)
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

struct WelcomeView: View {
    let model: ContinueWatchingModel
    let posters: HistoryPosters
    var onBounds: ([String: HistoryControl]) -> Void = { _ in }

    @State private var hoveredEntry: String?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private static let compactThumbnail = CGSize(width: 128, height: 72)
    private static let rowGap: CGFloat = 12
    private static let columnGap: CGFloat = 20

    var body: some View {
        VStack(spacing: 0) {
            GeometryReader { viewport in
                // Reserve 24 points on each side at the minimum two-column width.
                // On larger windows the header, videos and controls move as a unit.
                let available = max(0, viewport.size.width - 48)
                let single = model.entries.count == 1
                let preferred = single ? min(available, 432) : min(available, max(632, viewport.size.width - 108), 808)
                let narrow = preferred < 540
                let compact = viewport.size.height < (narrow ? 480 : 456)
                    || (preferred < 632 && !single)
                // Reserve enough height for both rows of actions, the heading and
                // their insets before sizing media. Keep short windows balanced.
                let heightLimit = max(80, viewport.size.height - (narrow ? 130 : 104))
                let width = compact ? min(preferred, max(432, heightLimit * 4.5)) : preferred
                VStack(spacing: 0) {
                    heading(compact: compact)
                    if compact {
                        compactShelf(width: width, heightLimit: heightLimit)
                            .padding(.vertical, 8)
                    } else if let latest = model.entries.first {
                        featuredShelf(latest, width: width)
                            .historyBounds("shelf")
                            .padding(.top, 14)
                            .padding(.bottom, 20)
                    }
                    actions(narrow: narrow, compact: compact)
                }
                .padding(.vertical, compact ? 8 : 0)
                .frame(width: width, height: viewport.size.height)
                .frame(maxWidth: .infinity)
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
            HistoryFooter(privateSession: model.privateSession, settings: model.showSettings)
        }
        // Let PlayerCanvas supply the window background. A second opaque layer
        // would mask a stale video plane when playback closes.
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self, perform: onBounds)
    }

    private func heading(compact: Bool) -> some View {
        HStack(spacing: 12) {
            Text("Continue watching")
                .font(.system(size: compact ? 18 : 26, weight: .bold))
                .tracking(compact ? -0.3 : -0.65)
                .foregroundStyle(Color(nsColor: .labelColor))
                .lineLimit(1)
                .minimumScaleFactor(0.8)
                .accessibilityAddTraits(.isHeader)
                .historyBounds("shelf-title")
            Spacer(minLength: 0)
            HistoryButton("shelf-arrow", action: model.showHistory) {
                HStack(spacing: 5) {
                    Image(systemName: "clock.arrow.circlepath")
                    Text("History")
                    Image(systemName: "chevron.forward").font(.caption.weight(.semibold))
                }
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Color(nsColor: .linkColor))
                .frame(height: 30)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Open History")
            .help("Show History (⌘Y)")
            .fixedSize()
        }
        .frame(height: 32)
        .historyBounds("shelf-heading")
    }

    @ViewBuilder
    private func compactShelf(width: CGFloat, heightLimit: CGFloat) -> some View {
        if let latest = model.entries.first {
            if model.entries.count == 1 {
                resumeRow(latest, width: width, thumbnail: Self.compactThumbnail)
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
                        ForEach(model.entries.dropFirst()) { entry in
                            resumeRow(entry, width: sideWidth, thumbnail: thumbnail, compact: true)
                                .onHover { hover($0, over: entry) }
                        }
                    }
                }
                .historyBounds("shelf")
            }
        }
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

    private func featuredShelf(_ latest: HistoryEntry, width: CGFloat) -> some View {
        let single = model.entries.count == 1
        let column = single ? width : floor(width * 0.53)
        let sideWidth = width - column - Self.columnGap
        // Round to an even height so the two smaller frames have equal whole-point heights.
        let previewHeight = (column * 9 / 32).rounded() * 2
        let rowHeight = (previewHeight - Self.rowGap) / 2
        let thumbnail = CGSize(width: (rowHeight * 16 / 9).rounded(), height: rowHeight)
        return HStack(alignment: .top, spacing: Self.columnGap) {
            VStack(spacing: 0) {
                // The artwork is an additional pointer target. Its caption below
                // provides the same action and menu to the keyboard and VoiceOver.
                HistoryButton("featured-preview", action: { model.resume(latest) }) {
                    artwork(latest, size: CGSize(width: column, height: previewHeight), lead: true)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusable(false)
                .accessibilityHidden(true)
                .contextMenu { menu(for: latest) }
                resumeRow(latest, width: column, thumbnail: nil)
            }
            .id(latest.id)
            .onHover { hover($0, over: latest) }
            if !single {
                VStack(spacing: Self.rowGap) {
                    ForEach(model.entries.dropFirst()) { entry in
                        resumeRow(entry, width: sideWidth, thumbnail: thumbnail)
                            .onHover { hover($0, over: entry) }
                    }
                }
            }
        }
    }

    private func artwork(_ entry: HistoryEntry, size: CGSize, lead: Bool = false) -> some View {
        let hovered = hoveredEntry == entry.id
        return HistoryPoster(entry: entry, posters: posters, privateSession: model.privateSession,
                             width: size.width, height: size.height, spotlight: lead)
            .overlay(alignment: lead ? .bottomLeading : .center) {
                if entry.isAvailable && (lead || hovered) {
                    let diameter: CGFloat = lead ? 44 : min(32, size.height * 0.7)
                    Image(systemName: "play.fill")
                        .font(.system(size: diameter * 0.39, weight: .bold))
                        .padding(.leading, 2)
                        .foregroundStyle(.black.opacity(0.85))
                        .frame(width: diameter, height: diameter)
                        .background(.white.opacity(hovered ? 1 : 0.93), in: Circle())
                        .shadow(color: .black.opacity(0.22), radius: 6, y: 2)
                        .scaleEffect(hovered && !reduceMotion ? 1.06 : 1)
                        .historyBounds("play:\(entry.id)")
                        .padding(lead ? 16 : 0)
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

    private func resumeRow(_ entry: HistoryEntry, width: CGFloat, thumbnail: CGSize?, compact: Bool = false) -> some View {
        let featured = thumbnail == nil
        return HistoryButton(entry.id, action: { model.resume(entry) }) {
            HStack(spacing: compact ? 8 : 12) {
                if let thumbnail {
                    artwork(entry, size: thumbnail)
                        .historyBounds("thumbnail:\(entry.id)")
                }
                VStack(alignment: .leading, spacing: 3) {
                    Text(entry.title)
                        .font(.system(size: featured ? 19 : compact ? 13 : 15, weight: .semibold))
                        .foregroundStyle(Color(nsColor: .labelColor))
                        .lineLimit(compact ? 1 : 2)
                        .historyBounds("title:\(entry.id)")
                    HStack(spacing: 8) {
                        Text(historyStateText(entry))
                            .font(compact ? .caption : .callout)
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                        if entry.hasKaraoke {
                            KaraokeBadge(compact: !featured)
                                .historyBounds("karaoke-badge:\(entry.id)")
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(width: width, height: thumbnail?.height, alignment: .leading)
            .padding(.top, featured ? 8 : 0)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(entry.source.kind == .local ? "\(entry.title)\n\(entry.source.location)" : entry.title)
        .contextMenu { menu(for: entry) }
    }

    @ViewBuilder private func menu(for entry: HistoryEntry) -> some View {
        Button("Resume", systemImage: "play.fill") { model.resume(entry) }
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
