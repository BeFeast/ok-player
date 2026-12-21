import SwiftUI

enum LocalEditionText {
    static func clock(_ seconds: Double) -> String? {
        guard seconds.isFinite, seconds > 0, seconds < 1e12 else { return nil }
        return Duration.seconds(seconds.rounded(.down))
            .formatted(.time(pattern: seconds < 3600 ? .minuteSecond : .hourMinuteSecond))
    }

    static func caption(_ mark: LibraryMark) -> String {
        let state = mark.resumeFrom.flatMap(clock).map { "Resume at " + $0 } ?? mark.label
        return [clock(mark.duration), state].compactMap { $0 }.joined(separator: " · ")
    }

    static func serverCaption(_ title: JellyfinTitle) -> String {
        guard title.multiple != true else { return "Jellyfin · Choose a version" }
        let state = title.played == true ? "✓ Finished" : clock(title.position).map { "Resume at " + $0 }
        return ["Jellyfin", clock(title.duration), state].compactMap { $0 }.joined(separator: " · ")
    }
}

/// A film hint only suggests navigation. Each button opens its own source
/// through the same checks as its independent catalogue card.
struct LocalEditions: View {
    let item: LocalCatalogItem
    let catalog: LocalCatalog
    let library: JellyfinLibrary
    let start: (LocalCatalogItem) -> Void
    let inspect: (JellyfinTitle) -> Void

    var body: some View {
        let files = catalog.possibleEditions(of: item)
        let remote = catalog.privateSession ? [] : library.possibleEditions(of: item.filmHint)
        if !files.isEmpty || !remote.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                Divider()
                Text("Possible versions").font(.headline)
                Text("Same title and year. Each version keeps its own position.")
                    .font(.callout).foregroundStyle(.secondary)
                ForEach(files) { other in
                    HStack {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(other.filename).lineLimit(2).truncationMode(.middle)
                            let caption = catalog.mark(for: other).map(LocalEditionText.caption)
                            Text(["On this Mac", caption].compactMap { $0 }.joined(separator: " · "))
                                .font(.caption).monospacedDigit().foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Play") { start(other) }
                            .disabled(catalog.busy)
                            .accessibilityLabel("Play \(other.filename)")
                            .historyBounds("edition:" + other.path, action: { start(other) })
                    }
                }
                ForEach(remote) { other in
                    HStack {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(other.title).lineLimit(2)
                            Text(LocalEditionText.serverCaption(other))
                                .font(.caption).monospacedDigit().foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Open Jellyfin") { inspect(other) }
                    }
                }
            }
        }
    }
}

/// A related local file opens its own page. The server's resume time and
/// sharing permission never enter this route, even after a failed connection.
struct JellyfinLocalAlternatives: View {
    let item: JellyfinTitle
    let catalog: LocalCatalog
    let inspect: (LocalCatalogItem) -> Void

    var body: some View {
        let matches = catalog.possibleEditions(of: item)
        VStack(alignment: .leading, spacing: 8) {
            if !matches.isEmpty {
                Text("Other versions on this Mac").font(.headline)
                Text("Same title and year. Each file keeps its own position.")
                    .font(.callout).foregroundStyle(.secondary)
                ForEach(matches) { file in
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(file.filename).lineLimit(2).truncationMode(.middle)
                            if let mark = catalog.mark(for: file) {
                                Text(LocalEditionText.caption(mark)).monospacedDigit()
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                        Button("Open Version") { inspect(file) }
                            .accessibilityLabel("Open version " + file.filename)
                    }
                }
            }
        }
        .onAppear {
            guard !catalog.privateSession else { return }
            if catalog.loaded { catalog.refreshHistory() }
            else { catalog.refresh() }
        }
    }
}
