import SwiftUI

/// Each visible use owns one reference. A grid tile and the player bar may
/// disappear independently even when they show the same cover.
private struct PosterPresentation: ViewModifier {
    struct Key: Equatable {
        let epoch: Int
        let id: String
        let tag: String?
        let artwork: Bool
        let active: Bool
    }

    let library: JellyfinLibrary
    let key: Key
    let load: () -> Void
    @State private var owner: UUID?

    func body(content: Content) -> some View {
        content
            .onAppear {
                guard owner == nil else { return }
                let token = UUID()
                owner = token
                update(token)
            }
            .onChange(of: key) { _, _ in
                if let owner { update(owner) }
            }
            .onDisappear {
                if let owner { library.setPresentedPoster(nil, owner: owner) }
                owner = nil
            }
    }

    private func update(_ token: UUID) {
        guard key.epoch == library.consentEpoch else { return }
        library.setPresentedPoster(key.active && key.artwork ? key.id : nil, owner: token)
        if key.active { load() }
    }
}

extension View {
    @ViewBuilder
    func jellyfinHistoryPoster(_ library: JellyfinLibrary?, item: JellyfinTitle?) -> some View {
        if let library, let item {
            let cover = item.shelfCover
            jellyfinPoster(library, id: cover.id, tag: cover.tag, artwork: cover.artwork) {
                library.posterAppeared(item)
            }
        } else {
            self
        }
    }

    func jellyfinPoster(_ library: JellyfinLibrary, id: String, tag: String?, artwork: Bool,
                        active: Bool = true, load: @escaping () -> Void) -> some View {
        modifier(PosterPresentation(library: library,
                                    key: .init(epoch: library.consentEpoch, id: id, tag: tag,
                                               artwork: artwork, active: active),
                                    load: load))
    }
}
