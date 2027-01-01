import RemoteKit
import SwiftUI

/// All episodes of the show that plays on the other player, with the one that is on. A tap plays another one.
struct EpisodePicker: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    /// Of the episode with which this was opened. The next one of the same show has the same list.
    var node: String
    @State private var list: PagedList?

    private var current: String? { model.link.show?.current }

    var body: some View {
        NavigationStack {
            content
                .background(Color(.canvas).ignoresSafeArea())
                .navigationTitle("Episodes")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .topBarTrailing) { Button("Done") { dismiss() }.accessibilityIdentifier("episodes-done") } }
        }
        .task(id: model.link.connections) {
            guard model.link.phase == .connected else { return }
            let link = model.link
            let list = self.list ?? PagedList { try await link.browse(node: node, cursor: $0) }
            self.list = list
            await list.loadIfNeeded()
        }
    }

    @ViewBuilder private var content: some View {
        if let list, !list.items.isEmpty {
            ScrollViewReader { reader in
                List {
                    ForEach(EpisodeSeason.all(list.items)) { season in
                        Section(season.title) { ForEach(season.episodes) { row($0) } }
                    }
                    .listRowBackground(Color(.surface))
                }
                .scrollContentBackground(.hidden)
                .onAppear { if let current { reader.scrollTo(current, anchor: .center) } }
            }
        } else if let problem = list?.problem {
            ProblemView(problem: problem) { Task { await list?.reload() } }
        } else if list?.isLoaded == true {
            MessageView(icon: "tv", title: "No episodes", detail: "The player did not find the other episodes.") { EmptyView() }
        } else {
            ProgressView().controlSize(.large).frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func row(_ episode: BrowseItem) -> some View {
        let isOn = episode.id == current
        return Button {
            if !isOn { model.link.play(episode) }
            dismiss()
        } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(episode.title).fontWeight(isOn ? .semibold : .regular).foregroundStyle(Color(.text)).lineLimit(2)
                    if let subtitle = episode.subtitle { Text(subtitle).font(.footnote).foregroundStyle(Color(.textMuted)).lineLimit(1) }
                }
                Spacer(minLength: 0)
                if isOn { Image(systemName: "play.fill").foregroundStyle(Color(.link)) }
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .id(episode.id)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(isOn ? [.isButton, .isSelected] : .isButton)
        .accessibilityIdentifier(isOn ? "episode-on" : "episode")
    }
}
