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

    static let cardWidth: CGFloat = 194

    var body: some View {
        VStack(spacing: 0) {
            GeometryReader { viewport in
                ScrollView {
                    VStack(alignment: .leading, spacing: 0) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Continue watching")
                                .font(.system(size: 30, weight: .semibold))
                                .foregroundStyle(PaletteRole.text.swiftUI)
                            Text("Pick up where you left off — or open something new.")
                                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                        }
                        .fixedSize(horizontal: false, vertical: true)
                        .historyBounds("shelf-heading")
                        .padding(.top, 27)
                        // Center the cards and actions between the heading and footer.
                        // In a short window the gaps collapse before the view scrolls.
                        Spacer(minLength: 14)
                        shelf(compact: viewport.size.width < 480)
                            .fixedSize(horizontal: false, vertical: true)
                            .historyBounds("shelf")
                        Spacer(minLength: 14)
                    }
                    .frame(maxWidth: 680, minHeight: viewport.size.height, alignment: .topLeading)
                    .padding(.horizontal, 24)
                    .frame(maxWidth: .infinity)
                }
            }
            HistoryFooter(privateSession: model.privateSession, returnsToWelcome: false,
                          navigate: model.showHistory, settings: model.showSettings)
        }
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self, perform: onBounds)
    }

    private func shelf(compact: Bool) -> some View {
        let actions = compact ? AnyLayout(VStackLayout(spacing: 8)) : AnyLayout(HStackLayout(spacing: 14))
        let buttons = compact ? AnyLayout(HStackLayout(spacing: 8)) : AnyLayout(VStackLayout(spacing: 8))
        return VStack(alignment: .leading, spacing: 14) {
            // As many cards as the width takes, newest first.
            ViewThatFits(in: .horizontal) {
                cards(3, width: Self.cardWidth)
                cards(2, width: Self.cardWidth)
                cards(1, width: Self.cardWidth)
                cards(1, width: 134)
            }
            actions {
                buttons {
                    Button { model.openFile() } label: {
                        Label("Open File…", systemImage: "folder")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(AccentButtonStyle())
                    .historyBounds("open-file-button")
                    Button { model.openURL() } label: {
                        Label("Open URL…", systemImage: "link")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(SecondaryButtonStyle())
                    .historyBounds("open-url-button")
                }
                .frame(width: compact ? nil : 136)
                VStack(spacing: 6) {
                    Image(systemName: "tray.and.arrow.down")
                        .font(.system(size: 18))
                        .accessibilityHidden(true)
                    Text("Drop a video, folder, or link")
                        .font(.callout)
                }
                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                .frame(maxWidth: .infinity, minHeight: 72)
                .background((model.dragActive ? PaletteRole.selected : PaletteRole.surface).swiftUI.opacity(0.55),
                            in: RoundedRectangle(cornerRadius: 10))
                .overlay {
                    RoundedRectangle(cornerRadius: 10)
                        .strokeBorder((model.dragActive ? PaletteRole.link : PaletteRole.border).swiftUI,
                                      style: StrokeStyle(lineWidth: model.dragActive ? 2 : 1,
                                                         dash: model.dragActive ? [] : [3, 2]))
                }
                .allowsHitTesting(false)
                .historyBounds("drop-target")
            }
        }
    }

    private func cards(_ count: Int, width: CGFloat) -> some View {
        HStack(alignment: .center, spacing: 14) {
            ForEach(model.entries.prefix(count)) { entry in
                ContinueWatchingCard(entry: entry, posters: posters, privateSession: model.privateSession,
                                     width: width) { model.resume(entry) }
                    .contextMenu {
                        Button("Resume") { model.resume(entry) }
                        if entry.hasKaraoke {
                            Button("Open in Karaoke") { model.openInKaraoke(entry) }
                        }
                    }
            }
            HistoryButton("shelf-arrow", action: model.showHistory) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(PaletteRole.text.swiftUI)
                    .frame(width: 36, height: 36)
                    .background(Circle().fill(PaletteRole.surfaceRaised.swiftUI))
                    .overlay(Circle().stroke(PaletteRole.borderSubtle.swiftUI))
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Open History")
            .help("History")
        }
    }
}

/// One Continue watching card. A click resumes it through the shared session.
struct ContinueWatchingCard: View {
    let entry: HistoryEntry
    let posters: HistoryPosters
    let privateSession: Bool
    let width: CGFloat
    let action: () -> Void

    var body: some View {
        HistoryButton(entry.id, action: action) {
            VStack(alignment: .leading, spacing: 4) {
                HistoryPoster(entry: entry, posters: posters, privateSession: privateSession,
                              width: width, height: width * 9 / 16)
                    .overlay(alignment: .bottomTrailing) {
                        Text(historyStateText(entry))
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(.black.opacity(0.68), in: RoundedRectangle(cornerRadius: 4))
                            .padding(6)
                    }
                Text(entry.title)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(PaletteRole.text.swiftUI)
                    .lineLimit(2, reservesSpace: true)
                    .historyBounds("title:\(entry.id)")
                HistorySourceLine(entry: entry, compact: width <= 134)
            }
            .frame(width: width, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("\(entry.title)\n\(entry.source.location)")
    }
}
