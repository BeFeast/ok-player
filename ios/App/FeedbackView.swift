import PhotosUI
import RemoteKit
import SwiftUI
import UIKit

/// A picture for a report, small enough for the service and without the data of its file.
enum FeedbackPicture {
    private static let pixels = 1_500_000.0
    private static let byteLimit = 8 * 1024 * 1024

    /// What the app shows now. A film is not in it: the system leaves the video out.
    @MainActor static func ofScreen() -> Data? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        guard let window = scenes.flatMap(\.windows).first(where: \.isKeyWindow) else { return nil }
        return draw(window.bounds.size) { window.drawHierarchy(in: $0, afterScreenUpdates: false) }
    }

    static func from(_ data: Data) -> Data? {
        guard let image = UIImage(data: data) else { return nil }
        return draw(image.size) { image.draw(in: $0); return true }
    }

    private static func draw(_ size: CGSize, _ content: (CGRect) -> Bool) -> Data? {
        guard size.width > 0, size.height > 0 else { return nil }
        let scale = min(UIScreen.main.scale, sqrt(pixels / (size.width * size.height)))
        let small = CGSize(width: (size.width * scale).rounded(.down), height: (size.height * scale).rounded(.down))
        guard small.width >= 1, small.height >= 1 else { return nil }
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        format.preferredRange = .standard
        var isDrawn = false
        let png = UIGraphicsImageRenderer(size: small, format: format).pngData { _ in
            isDrawn = content(CGRect(origin: .zero, size: small))
        }
        return isDrawn && png.count <= byteLimit ? png : nil
    }
}

/// The form and the way of the other shells: the core keeps the report, sends it and repeats it.
@MainActor @Observable
final class FeedbackDraft {
    var input = FeedbackInput<FeedbackReport.Kind, Data>(kind: .bug)
    private(set) var load = PictureLoad()
    /// The screen behind the form. It can show titles and addresses, so only the viewer attaches it.
    let screen: Data?
    private(set) var privacy = ""
    private(set) var sendLabel = "Send"
    private(set) var message: String?
    private(set) var isSending = false
    private(set) var issue: FeedbackIssue?
    /// A report that was not sent is kept on this phone.
    private(set) var isKept = false
    private(set) var isUnavailable = false

    /// What the form opened with, or what is kept of it.
    private var kept = FeedbackInput<FeedbackReport.Kind, Data>(kind: .bug)
    @ObservationIgnored private var token: String?
    /// Both are shown in the form as they are sent.
    private(set) var meta: FeedbackReport.Metadata
    private(set) var diagnostics: FeedbackReport.Diagnostics
    @ObservationIgnored private let client: FeedbackClient

    init(screen: Data?, client: FeedbackClient, meta: FeedbackReport.Metadata, diagnostics: FeedbackReport.Diagnostics) {
        self.screen = screen
        self.client = client
        self.meta = meta
        self.diagnostics = diagnostics
        do {
            let form = try client.form()
            privacy = form.privacy
            input.name = form.reporterName
            sendLabel = form.sendLabel
            if let draft = form.draft { take(draft) }
            kept = input
        } catch {
            isUnavailable = true
            message = error.localizedDescription
        }
    }

    private func take(_ draft: FeedbackForm.Draft) {
        token = draft.token
        isKept = true
        input = FeedbackInput(text: draft.report.text, kind: draft.report.kind, name: draft.report.reporterName, picture: draft.report.screenshot,
                              includesDiagnostics: draft.report.diagnostics != nil)
        // The service compares every field, so a repeated report says the same again.
        meta = draft.report.meta
        diagnostics = draft.report.diagnostics ?? diagnostics
        message = draft.message
    }

    var canSend: Bool {
        !isSending && !load.isLoading && !isUnavailable && issue == nil
            && (input.picture != nil || !input.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }

    /// Something that would be lost with the form.
    var hasChanges: Bool { issue == nil && (input != kept || load.isLoading) }

    func attach(_ picture: Data?) {
        load.forget()
        input.picture = picture
    }

    func attach(loading picture: @escaping () async -> Data?) {
        let id = load.begin()
        message = nil
        Task {
            let png = await picture()
            guard load.end(id) else { return }
            if let png { input.picture = png } else { message = "Could not attach that picture." }
        }
    }

    func send() async {
        guard canSend else { return }
        isSending = true
        load.forget()
        message = nil
        let report = FeedbackReport(text: input.text, kind: input.kind, reporterName: input.name, meta: meta,
                                    diagnostics: input.includesDiagnostics ? diagnostics : nil, screenshot: input.picture)
        let (client, token, sent) = (client, token, input)
        // It waits for the network.
        let result = await Task.detached { Result { try client.submit(report, token: token) } }.value
        isSending = false
        switch result {
        case .success(let issue): self.issue = issue
        case .failure(let error):
            message = error.localizedDescription
            guard let failure = error as? FeedbackClient.Failure, let retry = failure.retryToken else { return }
            self.token = retry
            isKept = true
            kept = sent
            if let label = failure.sendLabel { sendLabel = label }
        }
    }

    /// False when the kept report could not be removed.
    func discard() -> Bool {
        guard let token else { return true }
        do {
            try client.discard(token)
            return true
        } catch {
            message = error.localizedDescription
            return false
        }
    }
}

struct FeedbackView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    var screen: Data?
    @State private var draft: FeedbackDraft?

    var body: some View {
        NavigationStack {
            Group {
                if let draft {
                    if let issue = draft.issue { sent(issue) } else { FeedbackFields(draft: draft) }
                }
            }
            .background(Color(.canvas).ignoresSafeArea())
            .navigationTitle("Send Feedback")
            .navigationBarTitleDisplayMode(.inline)
        }
        .tint(Color(.link))
        .onAppear { if draft == nil { draft = model.feedbackDraft(screen: screen) } }
    }

    private func sent(_ issue: FeedbackIssue) -> some View {
        MessageView(icon: "checkmark.circle", title: "Thank you", detail: "Your report arrived as #\(issue.issueNumber).") {
            Button("Done") { dismiss() }.buttonStyle(FilledButton())
            Link("Open the report", destination: issue.issueUrl).frame(minHeight: 44)
        }
    }
}

private struct FeedbackFields: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var draft: FeedbackDraft
    @State private var chosen: PhotosPickerItem?
    @State private var isLeaving = false
    @FocusState private var isWriting: Bool

    var body: some View {
        Form {
            Section {
                Picker("Type", selection: $draft.input.kind) {
                    Text("Bug report").tag(FeedbackReport.Kind.bug)
                    Text("Feature request").tag(FeedbackReport.Kind.feature)
                }
                .pickerStyle(.segmented)
                TextField("What happened, or what is missing?", text: $draft.input.text, axis: .vertical)
                    .lineLimit(5...12).focused($isWriting).accessibilityIdentifier("feedback-text")
            } footer: {
                if let message = draft.message { Text(message).foregroundStyle(Color(.warning)) }
            }
            .listRowBackground(Color(.surface))
            Section("Screenshot") {
                if let data = draft.input.picture, let image = UIImage(data: data) {
                    Image(uiImage: image).resizable().scaledToFit().frame(maxHeight: 220).frame(maxWidth: .infinity)
                        .accessibilityLabel("Attached screenshot").accessibilityIdentifier("feedback-picture")
                    Button("Remove Screenshot", systemImage: "trash", role: .destructive) { draft.attach(nil) }
                }
                if draft.load.isLoading {
                    HStack(spacing: 12) {
                        ProgressView()
                        Text("Loading the picture…").foregroundStyle(Color(.textMuted))
                    }
                    .accessibilityElement(children: .combine).accessibilityIdentifier("feedback-loading")
                }
                if let screen = draft.screen, draft.input.picture != screen {
                    Button("Add a Screenshot of This Screen", systemImage: "camera.viewfinder") { draft.attach(screen) }
                        .accessibilityIdentifier("feedback-add-screen")
                }
                PhotosPicker(selection: $chosen, matching: .images) {
                    Label(draft.input.picture == nil ? "Choose a Picture" : "Choose Another Picture", systemImage: "photo")
                }
            }
            .listRowBackground(Color(.surface))
            Section {
                ForEach(draft.meta.lines, id: \.name) { LabeledContent($0.name, value: $0.value) }
                TextField("Name or GitHub (optional)", text: $draft.input.name).textInputAutocapitalization(.never).autocorrectionDisabled()
                Toggle("Include private diagnostics", isOn: $draft.input.includesDiagnostics)
                if draft.input.includesDiagnostics {
                    ForEach(draft.diagnostics.lines, id: \.name) { LabeledContent($0.name, value: $0.value) }
                    if let opening = draft.diagnostics.opening {
                        LabeledContent("Last film", value: opening.summary)
                        ForEach(opening.lines, id: \.name) { LabeledContent($0.name, value: $0.value) }.font(.footnote)
                        ForEach(opening.server?.lines ?? [], id: \.name) { LabeledContent("Server: \($0.name)", value: $0.value) }.font(.footnote)
                    }
                }
            } header: { Text("Sent with your report") } footer: { Text(draft.privacy) }
            .listRowBackground(Color(.surface))
            if draft.isKept {
                Section {
                    Button("Discard Saved Report", role: .destructive) { if draft.discard() { dismiss() } }
                }
                .listRowBackground(Color(.surface))
            }
        }
        .disabled(draft.isSending)
        .scrollContentBackground(.hidden)
        .scrollDismissesKeyboard(.interactively)
        .interactiveDismissDisabled(draft.isSending || draft.hasChanges)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") { if draft.hasChanges { isLeaving = true } else { dismiss() } }.disabled(draft.isSending)
            }
            ToolbarItem(placement: .confirmationAction) {
                if draft.isSending { ProgressView() } else {
                    Button(draft.sendLabel) { isWriting = false; Task { await draft.send() } }
                        .disabled(!draft.canSend).accessibilityIdentifier("feedback-send")
                }
            }
        }
        .confirmationDialog(draft.isKept ? "Discard your changes to the saved report?" : "Discard this report?", isPresented: $isLeaving, titleVisibility: .visible) {
            Button("Discard", role: .destructive) { dismiss() }
        }
        .onChange(of: chosen) { _, item in
            guard let item else { return }
            chosen = nil
            draft.attach { (try? await item.loadTransferable(type: Data.self)).flatMap(FeedbackPicture.from) }
        }
    }
}

/// What the form shows is read from the report itself, so nothing else goes along.
private extension Encodable {
    var lines: [(name: String, value: String)] {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        guard let data = try? encoder.encode(self), let sent = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return [] }
        return sent.filter { !($0.value is [String: Any]) }.sorted { $0.key < $1.key }.map { name, value in
            let words = ["arch": "architecture", "os": "OS", "os_version": "OS version"][name] ?? name.replacingOccurrences(of: "_", with: " ")
            let text = (value as? NSNumber).map { CFGetTypeID($0) == CFBooleanGetTypeID() ? ($0.boolValue ? "yes" : "no") : $0.stringValue }
            return (words.prefix(1).uppercased() + words.dropFirst(), text ?? "\(value)")
        }
    }
}

private extension FeedbackReport.Opening {
    /// Nil until a film was opened since the app has started.
    init?(_ opening: TVOpening) {
        guard opening.url != nil || opening.ready != nil || opening.picture != nil else { return nil }
        let server = opening.server.map { Server(master: $0.master, playlist: $0.playlist, `init`: $0.`init`, segment: $0.segment) }
        self.init(copied: opening.copied, retried: opening.retried, url: opening.url, ready: opening.ready, picture: opening.picture, server: server)
    }

    var summary: String {
        let time = picture.map { "first picture after \((Double($0) / 1000).formatted(.number.precision(.fractionLength(1)))) s" } ?? "no picture"
        return time + (copied ? ", copied" : ", encoded") + (retried ? " at the second try" : "")
    }
}

extension AppModel {
    func feedbackDraft(screen: Data?) -> FeedbackDraft {
        let info = Bundle.main.infoDictionary ?? [:]
        let text = { (key: String) in info[key] as? String ?? "unknown" }
        let system = ProcessInfo.processInfo.operatingSystemVersion
        let version = [system.majorVersion, system.minorVersion, system.patchVersion].map(String.init).joined(separator: ".")
        #if arch(arm64)
        let arch = "aarch64"
        #else
        let arch = "x86_64"
        #endif
        let meta = FeedbackReport.Metadata(version: text("CFBundleShortVersionString"), build: text("CFBundleVersion"),
                                           source: text("OKPSourceSHA"), os: "iOS", osVersion: version, arch: arch, channel: "preview")
        let size = UIScreen.main.bounds.size
        let status = switch link.state?.status {
        case .opening: "loading"
        case .playing: "playing"
        case .paused: "paused"
        case .ended: "ended"
        case .error: "error"
        case .idle, nil: "idle"
        }
        let diagnostics = FeedbackReport.Diagnostics(playback: status, fullscreen: false, width: Int(size.width), height: Int(size.height),
                                                     opening: own.session.privateSession ? nil : .init(own.session.opening))
        // With a picture of the screen, when a report could not be sent.
        let directory = URL.inNoBackup("Feedback")
        return FeedbackDraft(screen: screen, client: FeedbackClient(directory: directory.path, testPort: Self.feedbackTestPort),
                             meta: meta, diagnostics: diagnostics)
    }

    /// Debug builds can send to a made-up tracker on this Mac: `-OKPFeedbackPort <port>`.
    private static var feedbackTestPort: UInt16 {
        #if DEBUG
        UInt16(exactly: UserDefaults.standard.integer(forKey: "OKPFeedbackPort")) ?? 0
        #else
        0
        #endif
    }
}
