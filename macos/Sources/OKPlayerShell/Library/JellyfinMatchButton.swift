import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// Compare one hand-picked file with the edition displayed on this page.
/// No filename, path or digest is sent to the server.
struct JellyfinMatchButton: View {
    let library: JellyfinLibrary
    let item: JellyfinTitle
    let play: (MediaSource, Double) -> Void
    var openSeparate: ((MediaSource) -> Void)? = nil

    @State private var proposed: URL?
    @State private var compared: URL?
    @State private var report = false

    var body: some View {
        Group {
            if library.viewingWritable, !library.privateSession,
               let edition = library.chosen, let revision = edition.revision {
                VStack(alignment: .leading, spacing: 9) {
                    if let progress = library.comparisonProgress {
                        HStack {
                            ProgressView("Comparing originals", value: progress)
                            Text(progress, format: .percent.precision(.fractionLength(0))).monospacedDigit()
                            Button("Cancel", action: library.cancelComparison)
                        }.frame(maxWidth: 480)
                    } else if let proposed {
                        confirmation(proposed)
                    } else {
                        Button {
                            choose(revision: revision, account: library.consentEpoch)
                        } label: {
                            Label("Verify and Play a Local Copy…", systemImage: "externaldrive")
                        }.disabled(library.busy).accessibilityIdentifier("jellyfin.verifyCopy")
                        if let message = library.comparisonProblem {
                            Text(message).font(.callout).foregroundStyle(.secondary)
                            if let compared, let openSeparate {
                                Button("Open Separate Version") {
                                    openSeparate(MediaSource(kind: .local, location: compared.path))
                                }.help("Use this file’s own position. Leave Jellyfin progress unchanged.")
                            }
                        }
                    }
                }
                .onChange(of: revision) { _, _ in clear() }
                .onChange(of: library.consentEpoch) { _, _ in clear() }
                .onDisappear { clear() }
            }
        }
    }

    private func confirmation(_ file: URL) -> some View {
        VStack(alignment: .leading, spacing: 9) {
            Text("Compare “\(file.lastPathComponent)” with the selected edition?").font(.headline)
            Text("If sizes match, OK Player reads the entire movie from Jellyfin and this Mac. Only an exact SHA-256 match can use this edition’s saved position. Your file stays on this Mac.")
                .fixedSize(horizontal: false, vertical: true)
            if library.syncEnabled && !library.multipleSources {
                Toggle("Also share this playback with Jellyfin if the edition can be rechecked", isOn: $report)
            }
            HStack {
                Button("Cancel") { proposed = nil }
                Button("Compare and Play") {
                    proposed = nil
                    compared = file
                    library.verifyLocal(file, for: item,
                                        report: report && library.syncEnabled && !library.multipleSources,
                                        ready: play)
                }.buttonStyle(.borderedProminent).disabled(library.busy)
            }
        }
        .padding(14).background(.quaternary, in: RoundedRectangle(cornerRadius: 10))
    }

    @MainActor private func choose(revision: String, account: Int) {
        guard let window = NSApp.keyWindow else { return }
        let types = [UTType.movie] + ["mkv", "webm", "m2ts", "avi"].compactMap { UTType(filenameExtension: $0) }
        let configuration = OpenPanelConfiguration(canChooseFiles: true, canChooseDirectories: false,
                                                    allowsMultipleSelection: false, allowedContentTypes: types)
        configuration.present(on: window, prompt: "Choose Video") { urls in
            guard account == library.consentEpoch, library.selection == item, !library.privateSession,
                  library.chosen?.revision == revision, let file = urls.first, file.isFileURL else { return }
            proposed = file
            compared = nil
            report = false
        }
    }

    private func clear() {
        proposed = nil
        compared = nil
        report = false
        if library.comparisonProgress != nil { library.cancelComparison() }
    }
}
