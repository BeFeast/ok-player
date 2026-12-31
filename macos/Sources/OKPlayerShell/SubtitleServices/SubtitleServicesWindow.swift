import AppKit
import SwiftUI
import UniformTypeIdentifiers

@MainActor
final class SubtitleServicesWindow: NSPanel, NSWindowDelegate {
    typealias Player = PlayerApp
    private static var panel: SubtitleServicesWindow?
    let model: SubtitleServicesModel

    /// The history is cleared. A video that is on its way to Scribe is stopped; what Scribe has stays.
    static func stopSending() {
        guard let model = panel?.model, model.isYouTube, model.cancellable else { return }
        model.cancelExtraction()
    }

    /// `transcribe` opens the Create with Scribe page directly. A YouTube video
    /// always opens there: its window only sends the video's audio to Scribe.
    static func show(player: Player, transcribe: Bool = false) {
        if let panel, panel.model.active || panel.model.uploading {
            if transcribe && !panel.model.busy && panel.model.preview == nil { panel.model.page = .generate }
            panel.makeKeyAndOrderFront(nil)
            return
        }
        panel?.close()
        let current: () -> MediaSource? = { [weak player] in
            guard let snapshot = player?.client?.store.snapshot,
                  snapshot.status == .playing || snapshot.status == .paused,
                  let source = snapshot.source,
                  source.kind == .local || source.isJellyfinStream || source.isYouTubeVideoPage else { return nil }
            return source
        }
        guard let source = current() else {
            let alert = NSAlert()
            alert.messageText = "Open a local file, a Jellyfin video or a YouTube video"
            alert.informativeText = "Subtitle services are available once playback starts, including while paused."
            if let window = player.window { alert.beginSheetModal(for: window) }
            return
        }
        let title = player.client?.store.snapshot.title
        let service = source.isYouTubeVideoPage
            ? SubtitleServicesClient(youtube: player.client?.handle, page: source.location, title: title ?? "",
                                     directory: SessionConfig.forApp().configDir)
            : SubtitleServicesClient(stream: source.isJellyfinStream ? source.location : nil)
        let canceller = service.canceller
        let model = SubtitleServicesModel(
            source: source, mediaTitle: title,
            duration: player.client?.store.snapshot.duration ?? 0,
            page: transcribe || source.isYouTubeVideoPage ? .generate : .search, current: { current()?.location },
            privacy: { [weak player] in player?.client?.store.privateSession ?? true },
            attach: { [weak player] url in
                guard case .accepted? = player?.tracks.addSubtitle(url) else { return false }
                return true
            },
            playbackFiles: player.jellyfinSubtitleFiles, playbackStore: player.client?.store,
            cancelTranscription: { canceller?.fire() },
            sent: { [weak player] server, token in
                if !token.isEmpty { player?.scribeJobs.tokens[server] = token }
                player?.scribeJobs.follow()
            },
            forgetVideo: { [weak player] in await player?.scribeJobs.forget(source.location) ?? false },
            send: { await service.request($0) }
        )
        model.comes = { [weak player] in player?.jellyfinStoredSubtitles.comes($0, from: $1, language: $2) }
        let directory = URL(fileURLWithPath: SessionConfig.forApp().configDir, isDirectory: true)
        model.trustedRoute = ScribeRoute.load(from: directory)
        model.server = model.trustedRoute?.server ?? ""
        if case .subtitleSettings(let settings)? = player.client?.query(.subtitleSettings) {
            model.language = SubtitleServicesModel.language(preferred: settings.defaultLanguage)
        }
        if let position = player.client?.store.snapshot.timePos, position.isFinite { model.playhead = position }
        let window = SubtitleServicesWindow(model: model)
        window.appearance = player.window?.effectiveAppearance
        panel = window
        window.center()
        window.makeKeyAndOrderFront(nil)
    }

    private init(model: SubtitleServicesModel) {
        self.model = model
        super.init(contentRect: NSRect(x: 0, y: 0, width: 668, height: 526),
                   styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        title = model.isYouTube ? "Transcribe with Scribe" : "Get Subtitles"
        contentMinSize = NSSize(width: 530, height: 395)
        isReleasedWhenClosed = false
        isRestorable = false
        hidesOnDeactivate = false
        collectionBehavior.formUnion([.moveToActiveSpace, .fullScreenAuxiliary])
        delegate = self
        let view = SubtitleServicesView(model: model, choose: { [weak self] in self?.chooseFile() },
                                        close: { [weak self] in self?.performClose(nil) })
        let host = FirstClickHostingView(rootView: view)
        host.sizingOptions = []
        contentView = host
    }

    required init?(coder: NSCoder) { fatalError("Use init(model:)") }

    func windowShouldClose(_ sender: NSWindow) -> Bool { !model.uploading }

    func windowWillClose(_ notification: Notification) {
        model.close()
        if Self.panel === self { Self.panel = nil }
    }

    private func chooseFile() {
        let picker = NSOpenPanel()
        let extensions = model.isStream ? ["srt"] : ["srt", "json"]
        picker.allowedContentTypes = extensions.compactMap { UTType(filenameExtension: $0) }
        picker.message = model.isStream ? "Choose a UTF-8 SRT file for this playback."
            : "Choose a UTF-8 SRT file or a Scribe segments.json export."
        picker.prompt = "Preview"
        picker.beginSheetModal(for: self) { [weak self] result in
            guard result == .OK, let url = picker.url, url.isFileURL else { return }
            Task { await self?.model.local(url) }
        }
    }
}

@MainActor
private struct SubtitleServicesView: View {
    @Bindable var model: SubtitleServicesModel
    let choose, close: () -> Void
    @State private var showKey = false
    @State private var showConnection = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Label(model.displayName, systemImage: model.isYouTube ? "play.rectangle" : "film")
                    .font(.headline).lineLimit(1).truncationMode(.middle)
                Spacer()
                if model.preview == nil {
                    Button(model.isStream ? "Import SRT…" : "Import SRT or JSON…", action: choose)
                        .disabled(model.busy || !model.active)
                }
            }
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if !model.active {
                        Text("Playback changed. Reopen Subtitle Services for the new file.")
                    } else if let value = model.preview {
                        preview(value)
                    } else if model.privateSession {
                        Label("Private session", systemImage: "lock.fill").font(.headline)
                        Text(model.isYouTube ? "Nothing is sent for transcription in a private session."
                             : model.isJellyfin ? "Import a local SRT file. Online services are off."
                             : "Import a local SRT or Scribe JSON file. Online services are off.")
                    } else {
                        Picker("Source", selection: $model.page) {
                            ForEach(model.pages, id: \.self) { page in
                                Text(page.rawValue).tag(page)
                            }
                        }.pickerStyle(.segmented).labelsHidden()
                        if model.page == .search {
                            if model.isJellyfin { jellyfinTracks }
                            search
                        } else {
                            connection
                            if model.page == .scribe { transcript } else { generate }
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(3)
                .disabled(model.busy)
            }
            if let progress = model.progress {
                HStack {
                    ProgressView().controlSize(.small)
                    Text(progress)
                    if model.cancellable { Button("Cancel", action: model.cancelExtraction) }
                }
            }
            if let problem = model.problem {
                Label(problem, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
            if let note = model.note { Text(note).textSelection(.enabled) }
            Divider()
            HStack {
                Button("Close", action: close).keyboardShortcut(.cancelAction).disabled(model.uploading)
                Spacer()
                if model.preview != nil && model.active {
                    Button("Back", action: model.back).disabled(model.busy)
                    Button(model.isStream ? "Load" : "Save & Load") { Task { await model.save() } }
                        .buttonStyle(.borderedProminent).disabled(model.busy)
                }
            }
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(PaletteRole.canvas.swiftUI)
        .task(id: model.watching) {
            if let id = model.watching { await model.followJob(id) }
        }
        .task(id: model.privateSession) { await model.loadServerTracks() }
        .onChange(of: model.privateSession) { _, isPrivate in
            if isPrivate {
                model.enterPrivateSession()
            }
        }
        .onChange(of: model.page) { _, page in
            if page == .generate && !model.isStream && model.tracks.isEmpty {
                Task { await model.inspectTracks() }
            }
        }
        .onChange(of: model.active) { _, active in
            if !active { model.cancelExtraction() }
            if !active && model.isStream { close() }
        }
        .alert("Send audio and archive it in Scribe?", isPresented: Binding(
            get: { model.confirmation != nil }, set: { if !$0 { model.confirmation = nil } }
        ), presenting: model.confirmation) { plan in
            Button("Cancel", role: .cancel) {}
            Button("Send & Archive", role: .destructive) { Task { await model.generate(plan) } }
        } message: { plan in
            Text("\(plan.label) · \(plan.start.formatted())–\(plan.end.formatted()) s\n\(plan.origin)\n\nScribe adds this audio to Library and archives it in R2. External transcription providers may process it and charge your account. Closing the player will not delete it or cancel the job."
                 + (plan.youtube ? "\n\n" + SubtitleServicesModel.comesByItself(lasting: model.trustedIP != nil) : ""))
        }
    }

    @ViewBuilder private var jellyfinTracks: some View {
        let status = model.serverTrackStatus
        if !status.inMenu.isEmpty {
            let languages = status.inMenu.map(\.label).joined(separator: ", ")
            Label("In the Subtitles menu · \(languages)", systemImage: "checkmark.circle.fill")
                .font(.callout).foregroundStyle(.secondary).lineLimit(2)
        }
        if !status.onServer.isEmpty {
            let languages = status.onServer.map(\.label).joined(separator: ", ")
            Label("On Jellyfin · \(languages)", systemImage: "server.rack")
                .font(.callout).foregroundStyle(.secondary).lineLimit(2)
        }
    }

    private var search: some View {
        VStack(alignment: .leading, spacing: 11) {
            HStack(spacing: 8) {
                TextField("Title and year or IMDb ID", text: $model.title)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { Task { await model.search() } }
                Picker("Language", selection: $model.language) {
                    ForEach(SubtitleServicesModel.languages, id: \.0) { Text($0.1).tag($0.0) }
                }.labelsHidden().frame(width: 112)
                Button("Find") { Task { await model.search() } }
                    .buttonStyle(.borderedProminent).disabled(model.title.isEmpty)
            }.controlSize(.large)
            HStack {
                Text(model.isJellyfin && model.title == model.displayName
                    ? "Checks Jellyfin providers and OpenSubtitles using the IMDb ID or title and language."
                    : "Sends this title or IMDb ID and language to OpenSubtitles.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                Spacer()
                if !model.isJellyfin {
                    Button("Use Metadata") { Task { await model.suggest() } }.controlSize(.small)
                }
            }
            DisclosureGroup("More providers · Wyzie", isExpanded: $showKey) {
                SecureField("Personal Wyzie API key", text: $model.wyzieKey)
                Text("Optional. Find will also search Wyzie by IMDb ID. Each source uses quota. The key stays in this window.")
                    .font(.caption).foregroundStyle(.secondary)
            }.font(.callout)
            Divider()
            if let releases = model.releases, !releases.isEmpty {
                Text("\(releases.count) releases").font(.headline)
                ForEach(releases) { result in
                    Button { Task { await model.download(result) } } label: {
                        HStack(spacing: 12) {
                            Image(systemName: "captions.bubble").foregroundStyle(Color.accentColor)
                            VStack(alignment: .leading, spacing: 3) {
                                Text(verbatim: result.title).lineLimit(2)
                                Text("\(result.provider) · \(result.language.uppercased())\(result.matched == true ? " · File match" : "")")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            Text("Preview").foregroundStyle(Color.accentColor)
                        }.padding(.vertical, 6).contentShape(Rectangle())
                    }.buttonStyle(.plain)
                }
            } else {
                VStack(alignment: .leading, spacing: 9) {
                    Label(model.releases == nil ? "Create subtitles from the soundtrack" : "No matching release. Use the soundtrack instead.",
                          systemImage: "waveform").font(.headline)
                    Text("Scribe transcribes the audio in its original language. Review the range before sending.")
                        .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    HStack {
                        Button(model.duration > 14_400 ? "First 4 Hours…" : "Full Movie…") { model.fullMovie(); model.page = .generate }
                        Button("Try Two Minutes Here…") { model.generateFromHere() }
                    }.disabled(model.duration < 1)
                }.padding(14).frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color.primary.opacity(0.045), in: RoundedRectangle(cornerRadius: 12))
            }
            Text("Subtitles provided by OpenSubtitles.com").font(.caption).foregroundStyle(.secondary)
        }
    }

    private var connection: some View {
        VStack(alignment: .leading, spacing: 7) {
            if model.trustedIP != nil {
                HStack {
                    Label("Scribe · Local network", systemImage: "network")
                    Spacer()
                    Button(showConnection ? "Done" : "Change…") { showConnection.toggle() }.controlSize(.small)
                }
            }
            if model.trustedIP == nil || showConnection {
                TextField("Scribe server (HTTPS origin)", text: $model.server)
                SecureField("Scribe access token", text: $model.token)
                Text("The token stays in memory. After a YouTube video was sent, it is kept until you quit OK Player.").font(.caption).foregroundStyle(.secondary)
            }
        }.disabled(model.watching != nil)
    }

    private var transcript: some View {
        VStack(alignment: .leading, spacing: 9) {
            Text("Existing transcript").font(.headline)
            HStack {
                TextField("Transcript ID or link", text: $model.reference)
                Button("Preview") { Task { await model.fetch() } }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.reference.isEmpty || !model.configured)
            }
            HStack {
                Text("Clip start in movie (seconds)")
                TextField("0", text: $model.offset).frame(width: 90)
            }
            Divider()
            HStack {
                TextField("Scribe job ID", text: $model.job)
                if model.watching != nil {
                    ProgressView().controlSize(.small)
                    Button("Stop Checking") { model.stopWatching() }
                } else {
                    Button("Check Job") { Task { await model.check() } }
                        .disabled(model.job.isEmpty || !model.configured)
                }
            }
        }
    }

    private var generate: some View {
        VStack(alignment: .leading, spacing: 10) {
            if model.isYouTube {
                Label("YouTube · Audio of the whole video", systemImage: "waveform").font(.headline)
                Text("OK Player fetches the audio once, without your YouTube sign-in or cookies, and sends only the audio and the video title.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                if !model.configured {
                    Label(SubtitleServicesModel.notConfigured, systemImage: "exclamationmark.circle")
                        .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
                HStack {
                    Button(model.inDoubt ? "Send Again…" : model.unsent == nil ? "Transcribe with Scribe…" : "Try Again") {
                        Task {
                            if model.inDoubt { await model.sendAgain() }
                            else if model.unsent == nil { await model.prepare() }
                            else { await model.tryAgain() }
                        }
                    }
                    .buttonStyle(.borderedProminent).disabled(model.watching != nil || model.duration < 1)
                    if model.isKnown {
                        Button("Forget") { Task { await model.forget() } }
                            .help("Remove this video and its transcript from this computer. Scribe keeps its own.")
                    }
                }
            } else if !model.isJellyfin && model.tracks.isEmpty {
                Button("Read Local Audio Tracks") { Task { await model.inspectTracks() } }
                    .disabled(model.duration <= 0)
                Text("Requires a known duration and an audio track supported by macOS.").font(.caption)
            } else {
                if model.isJellyfin {
                    Label("Jellyfin · Default audio only", systemImage: "waveform").font(.headline)
                    Text("Jellyfin converts the audio on the server. Requires download access to the main edition and audio transcoding.")
                        .font(.caption).foregroundStyle(.secondary)
                } else {
                    Picker("Send only", selection: $model.selectedTrack) {
                        ForEach(model.tracks) { track in Text(track.label).tag(track.id) }
                    }
                }
                HStack {
                    Button(model.duration > 14_400 ? "First 4 Hours" : "Full Movie") { model.fullMovie() }
                    Button("Two Minutes Here") { model.generateFromHere() }
                }.controlSize(.small)
                HStack {
                    Text("From")
                    TextField("0", text: $model.start)
                    Text("to")
                    TextField("End", text: $model.end)
                    Text("seconds or h:mm:ss").font(.caption)
                }
                Button("Review Upload…") { Task { await model.prepare() } }
                    .buttonStyle(.borderedProminent).disabled(!model.configured || model.watching != nil || model.duration < 1)
            }
            Text("Scribe keeps an audio archive in R2 and adds a Library entry. Transcription may cost money. Language is detected automatically. Summary and notifications are off.")
                .foregroundStyle(.secondary)
        }
    }

    private func preview(_ reply: SubtitleServicesReply) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("\(reply.scribe == true ? "Scribe" : "SRT") · \(reply.count ?? 0) cues").font(.headline)
            if reply.paragraphs == true {
                Text("Scribe returned long paragraphs. Their timestamps are preserved and may span several sentences.")
                    .foregroundStyle(.secondary)
            }
            ForEach(Array((reply.rows ?? []).enumerated()), id: \.offset) { _, row in
                HStack(alignment: .top, spacing: 14) {
                    Text(row.time).monospacedDigit().foregroundStyle(.secondary)
                    Text(verbatim: row.text).textSelection(.enabled)
                }
            }
            Text(model.isYouTube ? "Use this SRT for the current playback only."
                 : model.isJellyfin ? "Use this SRT for the current playback only. Nothing is uploaded to Jellyfin."
                 : "Save a new SRT beside this movie and select it for playback. Existing files will be kept.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }
}
