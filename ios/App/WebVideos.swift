import Observation
import RemoteKit
import SwiftUI
import WebKit

/// YouTube on this phone: search and watching, without an account. The core asks YouTube, and its own embedded
/// player shows the video, so the phone needs neither a computer nor a program beside the app.
@MainActor @Observable
final class WebVideos {
    let memory = WebVideoMemory(folder: .inNoBackup("YouTube"))
    /// What is on the screen.
    var playing: BrowseItem?

    func search(_ text: String, cursor: String?) async throws -> BrowsePage {
        var question: [String: Any] = ["text": text]
        if let cursor { question["cursor"] = cursor }
        var page: BrowsePage = try await ask(["search": question])
        page.items.removeAll(where: memory.hidden.hide)
        return page
    }

    func jumps(_ video: String) async -> [WebJump] {
        struct Found: Decodable { var jumps: [WebJump] }
        let found: Found? = try? await ask(["jumps": ["video": video]])
        return found?.jumps ?? []
    }

    /// A pasted address opens without a search.
    func item(at address: String) -> BrowseItem? {
        WebVideoAddress.video(in: address).map {
            BrowseItem(id: "youtube.video." + $0, kind: .video, title: "YouTube video", source: "youtube",
                       artwork: "https://i.ytimg.com/vi/\($0)/hqdefault.jpg")
        }
    }

    private struct Refusal: Decodable {
        struct Inner: Decodable { var message: String }
        var error: Inner
    }

    private func ask<Answer: Decodable>(_ question: [String: Any]) async throws -> Answer {
        let bytes = try JSONSerialization.data(withJSONObject: question)
        let reply = await Task.detached { () -> Data? in
            guard let raw = String(decoding: bytes, as: UTF8.self).withCString({ okp_web_video($0) }) else { return nil }
            defer { okp_string_free(raw) }
            return Data(String(cString: raw).utf8)
        }.value
        guard let reply else { throw RemoteProblem.other("YouTube did not answer.") }
        if let refusal = try? JSONDecoder().decode(Refusal.self, from: reply) { throw RemoteProblem.unavailable(refusal.error.message) }
        return try JSONDecoder().decode(Answer.self, from: reply)
    }
}

/// The tab: what was watched, and a search field that takes an address too.
struct WebVideosTab: View {
    @Environment(AppModel.self) private var model
    @State private var text = ""
    @State private var list: PagedList?
    @State private var editsWords = false

    private var videos: WebVideos { model.webVideos }
    private var query: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let pasted = videos.item(at: query) {
                        rows([pasted])
                    } else if let list, !query.isEmpty {
                        found(list)
                    } else if videos.memory.recent.isEmpty {
                        MessageView(icon: "play.rectangle", title: "YouTube on this iPhone",
                                    detail: "Search for a video, or paste its address into the field above.") {}
                    } else {
                        Text("Watched on this iPhone").font(.title3.bold()).foregroundStyle(Color(.text)).padding(.horizontal, 16)
                            .accessibilityAddTraits(.isHeader)
                        rows(videos.memory.recent)
                    }
                }
                .padding(.vertical, 8)
            }
            .background(Color(.canvas).ignoresSafeArea())
            .scrollDismissesKeyboard(.immediately)
            .navigationTitle("YouTube")
            .searchable(text: $text, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search or paste an address")
            .autocorrectionDisabled()
            .toolbar {
                FeedbackButton()
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Hidden Words", systemImage: "eye.slash") { editsWords = true }.labelStyle(.iconOnly).accessibilityIdentifier("hidden-words")
                }
            }
        }
        .task(id: query) { await search() }
        .sheet(isPresented: $editsWords) { HiddenWordsView() }
    }

    @ViewBuilder private func found(_ list: PagedList) -> some View {
        if !list.items.isEmpty {
            rows(list.items) { Task { await list.loadMore() } }
            if list.isLoading { ProgressView().frame(maxWidth: .infinity).padding() }
        } else {
            PagedItems(list: list, empty: "Nothing found")
        }
    }

    private func rows(_ items: [BrowseItem], reachedEnd: @escaping () -> Void = {}) -> some View {
        LazyVStack(alignment: .leading, spacing: 14) {
            ForEach(items.filter { !videos.memory.hidden.hide($0) }) { item in
                Button { model.watch(item) } label: { WebVideoRow(item: item) }
                    .buttonStyle(.plain)
                    .onAppear { if item.id == items.last?.id { reachedEnd() } }
                    .contextMenu {
                        if videos.memory.seen.contains(where: { $0.id == item.id }) {
                            Button("Remove from Watched", systemImage: "trash", role: .destructive) { videos.memory.forget(item.id) }
                        }
                    }
            }
        }
        .padding(.horizontal, 16)
    }

    private func search() async {
        guard !query.isEmpty, videos.item(at: query) == nil else { list?.clear(); return }
        try? await Task.sleep(for: .milliseconds(450))
        guard !Task.isCancelled else { return }
        let (videos, wanted) = (videos, query)
        let fetch: PagedList.Fetch = { try await videos.search(wanted, cursor: $0) }
        if let list { await list.replace(fetch) } else {
            let list = PagedList(fetch)
            self.list = list
            await list.reload()
        }
    }
}

private struct WebVideoRow: View {
    var item: BrowseItem

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            ArtworkView(value: item.artwork, ratio: ArtworkView.wide, icon: "play.rectangle").frame(width: 152)
                .overlay(alignment: .bottomTrailing) {
                    if let duration = item.duration {
                        Text(TimeText.clock(duration)).font(.caption2.weight(.semibold)).monospacedDigit().foregroundStyle(.white)
                            .padding(.horizontal, 5).padding(.vertical, 2).background(.black.opacity(0.75), in: RoundedRectangle(cornerRadius: 4)).padding(5)
                    }
                }
            VStack(alignment: .leading, spacing: 3) {
                Text(item.title).font(.subheadline.weight(.medium)).foregroundStyle(Color(.text)).lineLimit(3)
                if let subtitle = item.subtitle { Text(subtitle).font(.caption).foregroundStyle(Color(.textMuted)).lineLimit(2) }
                if let left = TimeText.left(duration: item.duration, progress: item.progress) {
                    Text(left).font(.caption).foregroundStyle(Color(.link))
                }
            }
            .multilineTextAlignment(.leading)
            Spacer(minLength: 0)
        }
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

/// Videos with one of these words in their name or in that of their channel are in no list.
private struct HiddenWordsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var word = ""

    private var memory: WebVideoMemory { model.webVideos.memory }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    HStack {
                        TextField("Word or name", text: $word).autocorrectionDisabled().onSubmit(add).accessibilityIdentifier("hidden-word")
                        Button("Add", action: add).disabled(word.trimmingCharacters(in: .whitespaces).isEmpty)
                    }
                } footer: { Text("Videos with this word in the title or the channel’s name are not shown. A guest who is not named there cannot be recognized.") }
                if !memory.hidden.words.isEmpty {
                    Section("Hidden") {
                        ForEach(memory.hidden.words, id: \.self) { Text($0) }
                            .onDelete { rows in rows.map { memory.hidden.words[$0] }.forEach(memory.show) }
                    }
                }
            }
            .navigationTitle("Hidden Words").navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
    }

    private func add() {
        memory.hide(word)
        word = ""
    }
}

/// One video on the screen.
struct WebVideoScreen: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @Environment(\.verticalSizeClass) private var height
    var item: BrowseItem
    @State private var player = WebPlayer()
    @State private var jumps: [WebJump] = []

    private var video: String { String(item.id.dropFirst("youtube.video.".count)) }
    private var isPrivate: Bool { model.own.session.privateSession }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Button { dismiss() } label: { Image(systemName: "chevron.down").font(.headline).frame(width: 44, height: 44) }
                    .accessibilityLabel("Close").accessibilityIdentifier("web-close")
                Spacer()
                Button("Open in YouTube") { openElsewhere() }.font(.subheadline).frame(minHeight: 44).padding(.trailing, 8)
            }
            .foregroundStyle(Color(.link))
            .padding(.horizontal, 4)
            WebPlayerView(player: player)
                .aspectRatio(16 / 9, contentMode: .fit)
                .frame(maxWidth: .infinity)
                .background(.black)
                .overlay(alignment: .bottomTrailing) {
                    if let jump = WebJump.offered(jumps, at: player.place) {
                        Button("Jump ahead", systemImage: "forward.end.fill") { player.seek(to: jump.target) }
                            .font(.subheadline.weight(.semibold)).foregroundStyle(.black)
                            .padding(.horizontal, 16).frame(minHeight: 44).background(.white, in: Capsule())
                            .padding(.trailing, 12).padding(.bottom, 52)
                            .accessibilityIdentifier("jump-ahead")
                    }
                }
            if height != .compact {
                VStack(alignment: .leading, spacing: 6) {
                    Text(player.title ?? item.title).font(.title3.bold()).foregroundStyle(Color(.text)).lineLimit(3)
                    if let subtitle = item.subtitle { Text(subtitle).font(.subheadline).foregroundStyle(Color(.textMuted)) }
                    if let problem = player.problem {
                        Text(problem).foregroundStyle(Color(.warning)).padding(.top, 10)
                        Button("Open in YouTube") { openElsewhere() }.buttonStyle(FilledButton()).padding(.top, 6)
                    }
                }
                .padding(16)
            }
            Spacer(minLength: 0)
        }
        .background(Color(.canvas).ignoresSafeArea())
        .task {
            player.open(video, at: isPrivate ? nil : model.webVideos.memory.place(of: item.id))
            jumps = await model.webVideos.jumps(video)
        }
        .onChange(of: Int(player.place / 10)) { remember() }
        .onDisappear {
            remember()
            player.stop()
        }
    }

    private func remember() {
        guard !isPrivate, player.place > 0 else { return }
        var seen = item
        if let title = player.title { seen.title = title }
        model.webVideos.memory.watched(seen, at: player.place, of: player.duration)
    }

    private func openElsewhere() {
        player.pause()
        if let url = URL(string: "https://www.youtube.com/watch?v=\(video)&t=\(Int(player.place))s") { openURL(url) }
    }
}

/// YouTube's embedded player in a page of this app.
@MainActor @Observable
final class WebPlayer: NSObject, WKScriptMessageHandler, WKNavigationDelegate, WKUIDelegate {
    private(set) var place = 0.0
    private(set) var duration = 0.0
    private(set) var title: String?
    private(set) var problem: String?
    @ObservationIgnored private(set) lazy var view = makeView()
    /// YouTube wants to know which app shows its player.
    private static let origin = "https://com.befeast.okplayer.remote"

    private func makeView() -> WKWebView {
        let settings = WKWebViewConfiguration()
        settings.allowsInlineMediaPlayback = true
        settings.mediaTypesRequiringUserActionForPlayback = []
        settings.allowsPictureInPictureMediaPlayback = true
        // Nothing of one video is known to YouTube with the next one.
        settings.websiteDataStore = .nonPersistent()
        settings.userContentController.add(Weak(self), name: "player")
        let view = WKWebView(frame: .zero, configuration: settings)
        view.isOpaque = false
        view.backgroundColor = .black
        view.scrollView.isScrollEnabled = false
        view.scrollView.contentInsetAdjustmentBehavior = .never
        view.navigationDelegate = self
        view.uiDelegate = self
        return view
    }

    func open(_ video: String, at place: Double?) {
        guard WebVideoAddress.isVideo(video) else { problem = "This is not a YouTube video."; return }
        view.loadHTMLString(Self.page(video, Int(place ?? 0)), baseURL: URL(string: Self.origin))
    }

    func seek(to place: Double) { view.evaluateJavaScript("player.seekTo(\(place), true)") }
    func pause() { view.evaluateJavaScript("player.pauseVideo()") }

    func stop() {
        view.loadHTMLString("", baseURL: nil)
        view.configuration.userContentController.removeScriptMessageHandler(forName: "player")
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let told = message.body as? [String: Any] else { return }
        if let error = told["error"] as? Int {
            problem = switch error {
            case 100: "This video is gone or private."
            case 101, 150: "Its owner does not let other apps play this video."
            case 0: "YouTube cannot be reached. Check the connection."
            default: "YouTube did not play this video here (\(error))."
            }
            return
        }
        if let value = told["place"] as? Double, value.isFinite { place = value }
        if let value = told["duration"] as? Double, value.isFinite { duration = value }
        if let value = told["title"] as? String, !value.isEmpty { title = value }
    }

    /// A link in the player opens outside, never in its place.
    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for action: WKNavigationAction,
                 windowFeatures: WKWindowFeatures) -> WKWebView? {
        if let url = action.request.url, url.scheme == "https" { UIApplication.shared.open(url) }
        return nil
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        guard action.targetFrame?.isMainFrame == true, let url = action.request.url, url.scheme == "https",
              !url.absoluteString.hasPrefix(Self.origin) else { return .allow }
        await UIApplication.shared.open(url)
        return .cancel
    }

    private static func page(_ video: String, _ start: Int) -> String {
        """
        <!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="strict-origin-when-cross-origin">
        <style>html,body{margin:0;height:100%;background:#000;overflow:hidden}#p{width:100%;height:100%}</style><div id="p"></div>
        <script>
        const say=m=>webkit.messageHandlers.player.postMessage(m);let player,timer;
        function tell(){if(player&&player.getCurrentTime)say({place:player.getCurrentTime()||0,duration:player.getDuration()||0,title:(player.getVideoData()||{}).title||''})}
        function onYouTubeIframeAPIReady(){player=new YT.Player('p',{width:'100%',height:'100%',videoId:'\(video)',
          playerVars:{autoplay:1,playsinline:1,rel:0,start:\(start),origin:'\(origin)'},
          events:{onReady:e=>{e.target.playVideo();timer=setInterval(tell,500)},onStateChange:tell,onError:e=>say({error:e.data})}})}
        const s=document.createElement('script');s.src='https://www.youtube.com/iframe_api';s.onerror=()=>say({error:0});document.head.appendChild(s);
        </script>
        """
    }

    /// The page would keep the player alive.
    private final class Weak: NSObject, WKScriptMessageHandler {
        weak var target: WebPlayer?
        init(_ target: WebPlayer) { self.target = target }
        func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
            target?.userContentController(controller, didReceive: message)
        }
    }
}

private struct WebPlayerView: UIViewRepresentable {
    var player: WebPlayer
    func makeUIView(context: Context) -> WKWebView { player.view }
    func updateUIView(_ view: WKWebView, context: Context) {}
}
