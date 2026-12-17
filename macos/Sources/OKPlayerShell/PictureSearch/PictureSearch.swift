import AppKit
import SwiftUI

@MainActor @Observable
final class PictureSearchModel {
    let file: URL
    let through: Double
    private(set) var frames = [VisualSearchFrame]()
    private(set) var progress = 0
    private(set) var total = 0
    private(set) var error: String?
    private(set) var scanning = false
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var run = 0
    var query = ""
    var similar = false
    var recent = true

    init(file: URL, through: Double) {
        self.file = file
        self.through = through
    }

    var matches: [VisualSearchFrame] {
        let selection = PictureQuery(through: through, query: query, similar: similar,
                                     frames: frames.map(\.observation))
        return selection.results().compactMap { frames.indices.contains($0) ? frames[$0] : nil }
    }

    func cancel() {
        run += 1
        task?.cancel()
        task = nil
        scanning = false
    }

    func scan() {
        cancel()
        frames = []
        error = nil
        total = 0
        progress = 0
        scanning = true
        let id = run
        let accept: @MainActor (VisualSearchFrame?, Int, Int) -> Void = { [weak self] image, count, total in
            guard let self, self.run == id else { return }
            if let image { self.frames.append(image) }
            self.progress = count
            self.total = total
        }
        task = Task.detached(priority: .utility) { [weak self, file, through, recent] in
            do {
                try await PictureScanner.scan(file: file, through: through, recent: recent, progress: accept)
                await self?.finished(id, nil)
            } catch is CancellationError {
                return
            } catch PictureScanner.Failure.visionUnavailable {
                await self?.finished(id, "Vision could not analyze this image.")
            } catch {
                await self?.finished(id, "No readable frames. Try a local H.264 or HEVC movie in MP4 or MOV.")
            }
        }
    }

    private func finished(_ id: Int, _ error: String?) {
        guard id == run else { return }
        self.error = error
        scanning = false
        task = nil
    }
}

private struct PictureSearchView: View {
    @Bindable var model: PictureSearchModel
    let seek: (Double) -> Void
    let close: () -> Void

    private func clock(_ time: Double) -> String {
        Duration.seconds(time).formatted(.time(pattern: .minuteSecond))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Image(systemName: "viewfinder").foregroundStyle(.tint)
                Text("Find in Picture").font(.title2.weight(.semibold))
                Spacer()
                Button("Done", action: close).keyboardShortcut(.cancelAction)
            }
            Text("On this Mac · Samples up to \(clock(model.through)), including skipped scenes. Nothing is saved.")
                .font(.callout).foregroundStyle(.secondary)
            HStack {
                Picker("Look for", selection: $model.similar) {
                    Text("Text & objects").tag(false)
                    Text("Similar to this shot").tag(true)
                }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 305)
                Spacer()
                Picker("Range", selection: $model.recent) {
                    Text("Last 2 minutes").tag(true)
                    Text("From start").tag(false)
                }.labelsHidden().frame(width: 146)
                    .onChange(of: model.recent) { _, _ in model.scan() }
            }
            if !model.similar {
                TextField("Words on screen or an English object label", text: $model.query)
                    .textFieldStyle(.roundedBorder)
            } else {
                Text("Earlier frames ranked by visual similarity. The closest match may be a different scene.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            if model.scanning {
                HStack {
                    ProgressView(value: Double(model.progress), total: Double(max(1, model.total)))
                    Text("\(model.progress) / \(model.total)").monospacedDigit().font(.caption)
                    Button("Stop") { model.cancel() }.controlSize(.small)
                }
            }
            let matches = model.matches
            if matches.isEmpty {
                ContentUnavailableView(model.error ?? (model.scanning ? "Looking at earlier frames…" : "No matching frames"),
                                       systemImage: "photo.on.rectangle.angled")
            } else {
                ScrollView {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 190), spacing: 14)],
                              alignment: .leading, spacing: 18) {
                        ForEach(matches) { frame in
                            Button { seek(frame.observation.time) } label: {
                                VStack(alignment: .leading, spacing: 6) {
                                    Color.black.aspectRatio(16 / 9, contentMode: .fit)
                                        .overlay {
                                            Image(decorative: frame.image, scale: 1)
                                                .resizable().scaledToFit()
                                        }
                                        .overlay(alignment: .bottomLeading) {
                                            Text(clock(frame.observation.time))
                                                .monospacedDigit().font(.caption.weight(.semibold))
                                                .foregroundStyle(.white)
                                                .padding(.horizontal, 6).padding(.vertical, 3)
                                                .background(.black.opacity(0.78), in: Capsule()).padding(6)
                                        }
                                        .clipShape(RoundedRectangle(cornerRadius: 8))
                                    Text(frame.observation.text.isEmpty ? "Frame" : frame.observation.text)
                                        .font(.callout.weight(.medium)).lineLimit(1)
                                    Text(frame.observation.labels).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                                }.contentShape(Rectangle())
                            }.buttonStyle(.plain).help("Go to " + clock(frame.observation.time))
                        }
                    }.padding(3)
                }
            }
            HStack {
                Text("\(model.frames.count) sampled frames · Brief events may be missed.")
                    .font(.caption).foregroundStyle(.secondary)
                Spacer()
                if !model.scanning { Button("Scan again") { model.scan() }.controlSize(.small) }
            }
        }
        .padding(20)
        .frame(minWidth: 480, maxWidth: .infinity, minHeight: 380, maxHeight: .infinity, alignment: .top)
        .background(PaletteRole.canvas.swiftUI)
        .onDisappear { model.cancel() }
    }
}

extension PlayerApp {
    @MainActor @objc func findInPicture() { _ = presentPictureSearch() }

    @MainActor func presentPictureSearch() -> PictureSearchModel? {
        guard let window, window.attachedSheet == nil, let client else { return nil }
        let snapshot = client.store.snapshot
        guard let source = snapshot.source, source.kind == .local, source.location.hasPrefix("/"),
              let cutoff = snapshot.timePos, cutoff.isFinite, cutoff > 0, snapshot.video != nil,
              case .seekDetails(let details)? = client.query(.seekDetails) else {
            statusLayer.show(toast: "Play a local video first, then look for earlier frames.")
            return nil
        }
        let size = NSSize(width: min(780, max(500, window.frame.width - 32)), height: 546)
        let sheet = NSPanel(contentRect: NSRect(origin: .zero, size: size),
                            styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        sheet.title = "Find in Picture"
        sheet.appearance = window.effectiveAppearance
        sheet.contentMinSize = NSSize(width: 480, height: 380)
        let model = PictureSearchModel(file: URL(fileURLWithPath: source.location), through: cutoff)
        let close = { [weak sheet] in
            model.cancel()
            guard let sheet else { return }
            sheet.sheetParent?.endSheet(sheet)
        }
        let privateSession = client.store.privateSession
        let valid = { [weak client] in
            guard let client, client.store.snapshot.source == source,
                  client.store.privateSession == privateSession,
                  (client.store.snapshot.timePos ?? -1) >= cutoff,
                  case .seekDetails(let now)? = client.query(.seekDetails) else { return false }
            return now.sourceGeneration == details.sourceGeneration
        }
        let view = PictureSearchView(model: model, seek: { [weak client] time in
            let canSeek = valid()
            close()
            if canSeek { _ = client?.dispatch(.seek(seconds: time, mode: .absolute, precision: .exact)) }
        }, close: close)
        let host = FirstClickHostingView(rootView: view)
        host.sizingOptions = []
        sheet.contentView = host
        sheet.setContentSize(size)
        self.validatePictureSearch = { if !valid() { close() } }
        window.beginSheet(sheet) { [weak self] _ in
            self?.validatePictureSearch = nil
            model.cancel()
        }
        model.scan()
        return model
    }
}
