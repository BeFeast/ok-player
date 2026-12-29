import AppKit
import SwiftUI

@MainActor
final class ScenesWindow: NSPanel, NSWindowDelegate {
    typealias Player = PlayerApp
    private static weak var owner: Player?
    private static var timeline = SceneTimeline()
    private static var panel: ScenesWindow?
    let model: ScenesModel

    /// Call after each session batch. The session owns primary/secondary track
    /// resolution. A missing selection invalidates visible and in-flight results.
    static func observe(player: Player, selection: SceneSelection?) {
        if owner !== player {
            panel?.close()
            owner = player
            timeline = SceneTimeline()
        }
        if let store = player.client?.store, !store.shutDown {
            timeline.record(selection: selection, snapshot: store.snapshot, privateSession: store.privateSession)
        } else {
            timeline = SceneTimeline()
        }
        panel?.model.refresh()
    }

    static func show(player: Player) {
        // The menu can be invoked before the first change to a paused session.
        observe(player: player, selection: selection(for: player))
        if panel == nil {
            let model = ScenesModel(readPlayback: { ScenesWindow.timeline.current }, send: { [weak player] command in
                guard let client = player?.client else { return false }
                switch client.dispatch(command) {
                case .accepted, .applied, .noOp: return true
                default: return false
                }
            }, verify: { [weak player] expected in
                guard let player else { return false }
                return ScenesWindow.selection(for: player) == expected
            })
            panel = ScenesWindow(model: model)
            panel?.center()
        }
        panel?.model.refresh()
        panel?.appearance = player.window?.effectiveAppearance
        panel?.makeKeyAndOrderFront(nil)
    }

    private static func selection(for player: Player) -> SceneSelection? {
        guard case .sceneSelection(let path?, let trackId?, let generation, _, _)? = player.client?.query(.sceneSelection)
        else { return nil }
        return SceneSelection(path: path, trackId: trackId, sourceGeneration: generation)
    }

    init(model: ScenesModel) {
        self.model = model
        super.init(contentRect: NSRect(x: 0, y: 0, width: 620, height: 470),
                   styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        title = "Find a Scene"
        contentMinSize = NSSize(width: 480, height: 340)
        isReleasedWhenClosed = false
        hidesOnDeactivate = false
        isFloatingPanel = false
        isRestorable = false
        collectionBehavior.formUnion([.moveToActiveSpace, .fullScreenAuxiliary])
        delegate = self
        let body = NSHostingView(rootView: ScenesView(model: model, close: { [weak self] in self?.close() }))
        body.sizingOptions = []
        contentView = body
    }

    required init?(coder: NSCoder) { fatalError("Use init(model:)") }

    func windowWillClose(_ notification: Notification) {
        model.clear()
        model.query = ""
        if Self.panel === self { Self.panel = nil }
    }
}

@MainActor
private struct ScenesView: View {
    @Bindable var model: ScenesModel
    let close: () -> Void
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 10) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("A phrase or event in the subtitles", text: $model.query)
                    .textFieldStyle(.plain)
                    .autocorrectionDisabled()
                    .accessibilityLabel("Search subtitles for a phrase or event")
                    .focused($focused)
                    .onSubmit { model.search() }
                if !model.query.isEmpty {
                    Button { model.query = "" } label: {
                        Image(systemName: "xmark.circle.fill")
                    }
                    .accessibilityLabel("Clear search").buttonStyle(.plain).foregroundStyle(.secondary)
                }
                Button("Search") { model.search() }
                    .buttonStyle(.borderedProminent)
                    .disabled(!model.canRead || model.query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            .padding(10)
            .background(PaletteRole.surface.swiftUI, in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).stroke(PaletteRole.borderSubtle.swiftUI))
            HStack {
                Button { model.recap() } label: {
                    Label("What did I miss?", systemImage: "quote.bubble")
                }
                .disabled(!model.canRead)
                .help("Up to three verbatim quotes from the last two minutes of continuous playback.")
                Spacer()
                if model.isBusy {
                    ProgressView().controlSize(.small)
                    Button("Cancel") { model.clear() }
                }
            }
            VStack(alignment: .leading, spacing: 5) {
                Text(verbatim: model.status).font(.headline)
                if !model.detail.isEmpty {
                    Text(verbatim: model.detail).font(.callout).foregroundStyle(.secondary)
                }
            }
            if model.canReplay {
                Button("Go Back 30 Seconds") { if model.goBack() { close() } }
            }
            ScrollView {
                VStack(spacing: 8) {
                    ForEach(model.citations) { citation in
                        row(citation, token: model.revision)
                    }
                }
                .frame(maxWidth: .infinity)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            Divider()
            HStack {
                Label("On this Mac only · Primary subtitles", systemImage: "lock")
                    .font(.callout).foregroundStyle(.secondary)
                Spacer()
                Button("Done", action: close).keyboardShortcut(.cancelAction)
            }
        }
        .padding(18)
        .background(PaletteRole.canvas.swiftUI)
        .onAppear { focused = true }
    }

    private func row(_ citation: SceneCitation, token: UInt64) -> some View {
        let timestamp = ScenesModel.time(citation.start) + (citation.end.map { " – " + ScenesModel.time($0) } ?? "")
        return HStack(alignment: .center, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 10) {
                    Text(verbatim: timestamp).monospacedDigit().environment(\.layoutDirection, .leftToRight)
                    Text(verbatim: citation.kind.title).foregroundStyle(.secondary)
                }.font(.caption)
                Text(verbatim: citation.text)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            Button {
                if model.jump(to: citation, revision: token) { close() }
            } label: {
                Label("Jump", systemImage: "arrow.right.circle")
            }
            .accessibilityLabel(Text(verbatim: "Jump to \(ScenesModel.time(citation.seek))"))
        }
        .padding(12)
        .background(PaletteRole.surface.swiftUI, in: RoundedRectangle(cornerRadius: 9))
    }
}
