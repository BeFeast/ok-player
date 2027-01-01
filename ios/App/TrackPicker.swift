import RemoteKit
import SwiftUI

/// The sounds and the subtitles of what plays on the other player: two buttons that say what is on,
/// each with its list. The state comes once a second, and an open menu must not be made again for a new
/// position. So this view gets the lists alone: with a closure SwiftUI would take it for a new one each time.
struct TrackPicker: View {
    @Environment(AppModel.self) private var model
    var tracks: PlayerTracks

    var body: some View {
        HStack(spacing: 12) {
            if !tracks.audio.isEmpty { button("Audio", "waveform", tracks.audioList) }
            button("Subtitles", "captions.bubble", tracks.subtitleList)
        }
        .buttonStyle(.plain)
    }

    private func button(_ title: String, _ icon: String, _ list: PlayerTracks.List) -> some View {
        Menu {
            Section(title) {
                ForEach(list.rows) { row in
                    Toggle(isOn: Binding(get: { row.id == list.on }, set: { _ in model.link.send(.track(row.id)) })) {
                        Text(row.name)
                        if row.id == list.pending { Text("Switching…") }
                    }
                }
            }
            if let note = list.note { Section { Button(note) {}.disabled(true) } }
        } label: {
            HStack(spacing: 8) {
                if list.pending == nil { Image(systemName: icon) } else { ProgressView().controlSize(.small) }
                VStack(alignment: .leading, spacing: 0) {
                    Text(title).font(.caption2).foregroundStyle(Color(.textMuted)).lineLimit(1).minimumScaleFactor(0.7)
                    Text(list.current ?? "None").font(.subheadline.weight(.medium)).lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .foregroundStyle(Color(.text))
            .padding(.horizontal, 16)
            .frame(maxWidth: .infinity, minHeight: 48)
            .background(Color(.surfaceRaised), in: Capsule())
            .contentShape(Capsule())
        }
        .accessibilityLabel(title)
        .accessibilityValue((list.current ?? "None") + (list.pending == nil ? "" : ", switching"))
        .accessibilityIdentifier(title.lowercased())
    }
}
