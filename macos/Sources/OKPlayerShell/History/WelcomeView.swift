import AppKit
import SwiftUI

// The populated Welcome view is bound to the session's Continue watching shelf.

/// The palette's accent push button, as `AccentButton` draws it in AppKit.
struct AccentButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: NSFont.systemFontSize, weight: .semibold))
            .foregroundStyle(PaletteRole.onAccent.swiftUI)
            .padding(.horizontal, 16)
            .frame(height: 32)
            .background(RoundedRectangle(cornerRadius: 6).fill(PaletteRole.accent.swiftUI))
            .overlay(RoundedRectangle(cornerRadius: 6).fill(Color.black.opacity(configuration.isPressed ? 0.18 : 0)))
            .contentShape(Rectangle())
    }
}

/// A secondary surface push button paired beside the primary Open File action.
struct SecondaryButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: NSFont.systemFontSize, weight: .medium))
            .foregroundStyle(PaletteRole.text.swiftUI)
            .padding(.horizontal, 14)
            .frame(height: 32)
            .background(RoundedRectangle(cornerRadius: 6).fill(PaletteRole.surfaceRaised.swiftUI))
            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(PaletteRole.borderSubtle.swiftUI, lineWidth: 1))
            .overlay(RoundedRectangle(cornerRadius: 6).fill(Color.black.opacity(configuration.isPressed ? 0.08 : 0)))
            .contentShape(Rectangle())
    }
}

/// A thin watched-fraction bar.
struct WatchedBar: View {
    let fraction: Double

    var body: some View {
        GeometryReader { proxy in
            ZStack(alignment: .leading) {
                Capsule().fill(PaletteRole.borderSubtle.swiftUI)
                Capsule().fill(PaletteRole.accent.swiftUI)
                    .frame(width: proxy.size.width * CGFloat(min(max(fraction, 0), 1)))
            }
        }
        .frame(height: 3)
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

    private static let rowHeight: CGFloat = 81
    private static let columnGap: CGFloat = 16

    var body: some View {
        VStack(spacing: 0) {
            GeometryReader { viewport in
                // Keep the two opening actions outside the scrolling list, even at 440 × 280.
                let width = max(0, min(680, viewport.size.width - 48))
                let narrow = width < 540
                let compact = viewport.size.height < (narrow ? 480 : 456)
                    || (width < 632 && model.entries.count > 1)
                VStack(spacing: 0) {
                    heading(compact: compact)
                        .padding(.top, compact ? 8 : 27)
                    if compact {
                        ScrollView {
                            VStack(spacing: 12) {
                                ForEach(model.entries) { entry in
                                    resumeRow(entry, width: width, thumbnail: 128)
                                }
                            }
                            .historyBounds("shelf")
                        }
                        .historyBounds("resume-list")
                        .padding(.vertical, 8)
                    } else if let latest = model.entries.first {
                        Spacer(minLength: 16)
                        featuredShelf(latest, width: width)
                            .historyBounds("shelf")
                        Spacer(minLength: 20)
                    }
                    actions(narrow: narrow)
                        .padding(.bottom, compact ? 8 : 24)
                }
                .frame(width: width, height: viewport.size.height, alignment: .top)
                .frame(maxWidth: .infinity)
                .historyBounds("drop-target")
                .overlay {
                    if model.dragActive {
                        RoundedRectangle(cornerRadius: 12)
                            .strokeBorder(PaletteRole.link.swiftUI, lineWidth: 2)
                            .padding(6)
                            .allowsHitTesting(false)
                    }
                }
            }
            HistoryFooter(privateSession: model.privateSession, settings: model.showSettings)
        }
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self, perform: onBounds)
    }

    private func heading(compact: Bool) -> some View {
        HStack(spacing: 12) {
            Text("Continue watching")
                .font(.system(size: compact ? 22 : 30, weight: .semibold))
                .foregroundStyle(PaletteRole.text.swiftUI)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
            Spacer(minLength: 0)
            HistoryButton("shelf-arrow", action: model.showHistory) {
                HStack(spacing: 6) {
                    Text("History")
                    Image(systemName: "chevron.right").font(.caption.weight(.semibold))
                }
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(PaletteRole.link.swiftUI)
                .frame(minHeight: 32)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Open History")
            .fixedSize()
        }
        .historyBounds("shelf-heading")
    }

    private func featuredShelf(_ latest: HistoryEntry, width: CGFloat) -> some View {
        let single = model.entries.count == 1
        let column = single ? min(width, 384) : floor(width * 0.52)
        let sideWidth = width - column - Self.columnGap
        let previewHeight = (column * 9 / 16).rounded()
        return HStack(alignment: .top, spacing: Self.columnGap) {
            VStack(spacing: 0) {
                // The artwork is an additional pointer target. Its caption below
                // provides the same action and menu to the keyboard and VoiceOver.
                HistoryButton("featured-preview", action: { model.resume(latest) }) {
                    HistoryPoster(entry: latest, posters: posters, privateSession: model.privateSession,
                                  width: column, height: previewHeight)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusable(false)
                .accessibilityHidden(true)
                .contextMenu { menu(for: latest) }
                resumeRow(latest, width: column, thumbnail: nil)
            }
            .id(latest.id)
            if !single {
                // Align the top and bottom thumbnails with the edges of the large still.
                VStack(spacing: previewHeight - 2 * Self.rowHeight) {
                    ForEach(model.entries.dropFirst()) { entry in
                        resumeRow(entry, width: sideWidth, thumbnail: 144)
                    }
                }
                .overlay {
                    if model.entries.count == 3 {
                        Rectangle().fill(PaletteRole.borderSubtle.swiftUI)
                            .frame(height: 1)
                            .allowsHitTesting(false)
                    }
                }
            }
        }
    }

    private func resumeRow(_ entry: HistoryEntry, width: CGFloat, thumbnail: CGFloat?) -> some View {
        let featured = thumbnail == nil
        return HistoryButton(entry.id, action: { model.resume(entry) }) {
            HStack(spacing: 12) {
                if let thumbnail {
                    HistoryPoster(entry: entry, posters: posters, privateSession: model.privateSession,
                                  width: thumbnail, height: thumbnail * 9 / 16)
                        .historyBounds("thumbnail:\(entry.id)")
                }
                VStack(alignment: .leading, spacing: 5) {
                    Text(entry.title)
                        .font(.system(size: featured ? 20 : 16, weight: .semibold))
                        .foregroundStyle(PaletteRole.text.swiftUI)
                        .lineLimit(2)
                        .historyBounds("title:\(entry.id)")
                    HStack(spacing: 8) {
                        Text(historyStateText(entry))
                            .font(.system(size: 13))
                            .foregroundStyle(PaletteRole.textMuted.swiftUI)
                            .lineLimit(1)
                        if entry.hasKaraoke {
                            KaraokeBadge(compact: !featured)
                                .historyBounds("karaoke-badge:\(entry.id)")
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(width: width, height: Self.rowHeight, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(entry.source.kind == .local ? "\(entry.title)\n\(entry.source.location)" : entry.title)
        .contextMenu { menu(for: entry) }
    }

    @ViewBuilder private func menu(for entry: HistoryEntry) -> some View {
        Button("Resume") { model.resume(entry) }
        if entry.hasKaraoke {
            Button("Open in Karaoke") { model.openInKaraoke(entry) }
        }
    }

    private func actions(narrow: Bool) -> some View {
        let layout = narrow ? AnyLayout(VStackLayout(spacing: 8)) : AnyLayout(HStackLayout(spacing: 12))
        return layout {
            HStack(spacing: 12) {
                HistoryButton("open-file-button", action: model.openFile) {
                    Label("Open File…", systemImage: "folder").frame(maxWidth: .infinity)
                }
                .buttonStyle(AccentButtonStyle())
                HistoryButton("open-url-button", action: model.openURL) {
                    Label("Open URL…", systemImage: "link").frame(maxWidth: .infinity)
                }
                .buttonStyle(SecondaryButtonStyle())
            }
            .frame(maxWidth: narrow ? .infinity : 284)
            Label("or drop a video here", systemImage: "tray.and.arrow.down")
                .font(.callout)
                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                .frame(maxWidth: .infinity, alignment: narrow ? .center : .trailing)
                .accessibilityHint("You can also drop a folder or link.")
                .allowsHitTesting(false)
        }
    }
}
