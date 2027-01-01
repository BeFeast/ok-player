import RemoteKit
import SwiftUI

/// A film or an episode before it plays: its picture, what it is about, and the two ways to begin.
struct TitlePage: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    var item: BrowseItem

    private var facts: String {
        [item.subtitle, TimeText.length(item.duration)].compactMap { $0 }.joined(separator: " · ")
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                // A poster and a still both keep their own shape.
                NowPlayingArtwork(value: item.artwork).frame(maxWidth: .infinity).frame(height: 260)
                Text(item.title).font(.title2.bold()).foregroundStyle(Color(.text)).accessibilityAddTraits(.isHeader).accessibilityIdentifier("page-title")
                if !facts.isEmpty { Text(facts).font(.subheadline).foregroundStyle(Color(.textMuted)) }
                if item.isBegun {
                    ProgressView(value: item.progress ?? 0).tint(Color(.accent)).accessibilityHidden(true)
                    if let stopped = TimeText.stopped(duration: item.duration, progress: item.progress) {
                        Text(stopped).font(.subheadline).monospacedDigit().foregroundStyle(Color(.textMuted))
                    }
                }
                Button { model.play(item) } label: {
                    Label(model.playLabel(isBegun: item.isBegun), systemImage: "play.fill").lineLimit(1).frame(maxWidth: .infinity)
                }
                .buttonStyle(FilledButton())
                .accessibilityIdentifier("page-play")
                if item.isBegun {
                    Button("From the beginning", systemImage: "arrow.counterclockwise") { model.play(item, from: .beginning) }
                        .frame(maxWidth: .infinity, minHeight: 44)
                        .accessibilityIdentifier("page-beginning")
                }
                if let overview = item.overview {
                    Text(overview).foregroundStyle(Color(.text)).textSelection(.enabled).padding(.top, 4)
                }
            }
            .padding(24)
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            HStack {
                Spacer()
                Button { dismiss() } label: { Image(systemName: "xmark").font(.headline).frame(width: 44, height: 44) }
                    .accessibilityLabel("Close").accessibilityIdentifier("page-close")
            }
            .padding(.horizontal, 12).padding(.top, 12)
        }
        .background(Color(.canvas).ignoresSafeArea())
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
    }
}
