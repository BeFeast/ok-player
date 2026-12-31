import Foundation

extension PlayerApp {
    /// Hosted checks and the smoke run get the page without an account or network.
    func connectYouTubePage(_ config: SessionConfig) {
        let isPrivate = client?.store.privateSession ?? true
        let service = YouTubePageService(directory: config.dataDir, privateSession: isPrivate)
        let model = YouTubePageModel(service: service,
                                     account: verification == nil && !smoke ? YouTubePageAccount(youTubeAccess) : nil,
                                     isPrivate: isPrivate)
        model.play = { [weak self] url in _ = self?.openURLText(url) }
        model.enqueue = { [weak self] card in self?.queueYouTube(card) }
        model.notify = { [weak self] text in self?.statusLayer.show(toast: text) }
        youTubeAccess.isPrivate = { [weak self] in self?.client?.store.privateSession ?? true }
        youTubeAccess.onAccountReplaced = { [weak self, weak model] in
            guard let self else { return }
            remote.accountReplaced()
            let selection = browser.chrome.saved.youTubeSelection
            selection.stop()
            MainActor.assumeIsolated { self.browser.playlists.youTubeAccountReplaced(selection) }
            model?.accountReplaced()
        }
        browser.chrome.youTube = model
    }

    private func queueYouTube(_ card: YouTubeCard) {
        guard let client else { return }
        guard !PlayerApp.playNextStarts(client.store) else {
            statusLayer.show(toast: "Start playback to add to Up Next")
            return
        }
        let source = MediaSource(kind: .url, location: card.url)
        switch client.dispatch(.playlist(action: .queue(sources: [source], mode: .append))) {
        case .rejected(_, let message), .failed(_, let message): statusLayer.show(toast: message)
        default: statusLayer.show(toast: "Added to Up Next")
        }
    }
}
