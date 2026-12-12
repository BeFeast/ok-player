import AppKit
import SwiftUI

struct HistoryView: View {
    let model: HistoryPageModel
    let posters: HistoryPosters
    var onBounds: ([String: HistoryControl]) -> Void = { _ in }

    var body: some View {
        VStack(spacing: 0) {
            VStack(spacing: 0) {
                header
                if model.privateSession {
                    banner("Private session is on. New items won’t be added to this history.",
                           symbol: "eye.slash", role: .secondary)
                }
                if let readFailure = model.readFailure {
                    banner(readFailure, symbol: "exclamationmark.triangle", role: .orange)
                }
                if let notice = model.notice {
                    banner(notice, symbol: "exclamationmark.circle", role: .red)
                }
                Divider()
                content
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .frame(maxWidth: 740)
            .padding(.horizontal, 24)
            .padding(.top, 12)
            HistoryFooter(privateSession: model.privateSession, onBack: model.onBack, settings: model.onShowSettings)
        }
        .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
        .background(Color(nsColor: .windowBackgroundColor))
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self, perform: onBounds)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 9) {
            HStack(spacing: 10) {
                HistoryButton("back", action: model.onBack) {
                    Image(systemName: "chevron.left")
                }
                .buttonStyle(.bordered)
                .accessibilityLabel("Back to Continue watching")
                .help("Back to Continue watching")
                Text("History")
                    .font(.system(size: 20, weight: .semibold))
                    .accessibilityAddTraits(.isHeader)
                Spacer(minLength: 4)
                Toggle("Private session", isOn: Binding(get: { model.privateSession },
                                                        set: { model.setPrivate($0) }))
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .help("While on, new activity is not recorded")
                    .fixedSize()
                    .historyBounds("private-toggle", action: { model.setPrivate(!model.privateSession) })
            }
            .foregroundStyle(.primary)
            if !model.summary.isEmpty {
                Text(model.summary)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
                HistorySearchField(text: Binding(get: { model.search }, set: { model.setSearch($0) }))
                    .frame(maxWidth: .infinity)
                    .frame(height: 17)
                    .historyBounds("search")
                if !model.search.isEmpty {
                    HistoryButton("clear", action: { model.setSearch("") }) {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Clear search")
                    .help("Clear search")
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 7))
            .overlay(RoundedRectangle(cornerRadius: 7).strokeBorder(Color(nsColor: .separatorColor), lineWidth: 0.5))
        }
        .padding(.bottom, 12)
    }

    private func banner(_ text: String, symbol: String, role: Color) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: symbol)
                .foregroundStyle(role)
                .accessibilityHidden(true)
            Text(text)
                .font(.callout)
                .foregroundStyle(.primary)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 8))
        .padding(.bottom, 10)
    }

    @ViewBuilder private var content: some View {
        switch model.content {
        case .loading:
            ProgressView("Loading history…")
        case .failed(let message):
            HistoryStateCard(symbol: "exclamationmark.triangle", title: "Couldn’t read your history just now",
                             message: message, retry: { model.retry() })
        case .empty:
            HistoryStateCard(symbol: model.privateSession ? "eye.slash" : "clock.arrow.circlepath",
                             title: model.cleared ? "History cleared" : "No history yet",
                             message: model.privateSession ? "New items aren’t saved in a private session."
                                 : "Files you open will appear here.")
        case .noMatch(let search):
            HistoryStateCard(symbol: "magnifyingglass", title: "No matches",
                             message: "Nothing in your history matches “\(search)”.")
        case .sections(let sections):
            rows(sections).id(model.search)
        }
    }

    private func rows(_ sections: [HistorySection]) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(sections, id: \.bucket) { section in
                    Text(section.header)
                        .font(.callout.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 12)
                        .padding(.top, 12)
                        .padding(.bottom, 6)
                        .accessibilityAddTraits(.isHeader)
                    ForEach(section.entries) { entry in
                        HistoryRow(entry: entry, model: model, posters: posters)
                            .historyBounds(entry.id)
                    }
                }
                Group {
                    if model.hasMore {
                        HistoryButton("show-more", action: model.loadMore) { Text("Show more") }
                    } else if !model.endCap.isEmpty {
                        Text(model.endCap)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 16)
                .overlay(alignment: .top) {
                    Divider()
                }
                .padding(.top, 12)
            }
        }
    }
}

/// A centred icon, title and message, with Retry for the error state.
struct HistoryStateCard: View {
    let symbol: String
    let title: String
    let message: String
    var retry: (() -> Void)?

    var body: some View {
        VStack(spacing: 6) {
            Image(systemName: symbol)
                .font(.system(size: 28))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text(title)
                .font(.headline)
                .foregroundStyle(.primary)
            Text(message)
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 340)
            if let retry {
                Button("Retry", action: retry)
                    .padding(.top, 4)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
    }
}

struct HistoryRow: View {
    let entry: HistoryEntry
    let model: HistoryPageModel
    let posters: HistoryPosters
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 8) {
            Button { model.open(entry, .resume) } label: {
                HStack(spacing: 12) {
                    HistoryPoster(entry: entry, posters: posters, privateSession: model.privateSession,
                                  width: 64, height: 36)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(entry.title)
                            .font(.body.weight(.medium))
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                        HistorySourceLine(entry: entry)
                    }
                    Spacer(minLength: 4)
                    VStack(alignment: .trailing, spacing: 3) {
                        Text(entry.whenLabel)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Text(entry.isAvailable ? historyStateText(entry) : "Missing")
                            .font(.caption.weight(.semibold))
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                    }
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                }
                .contentShape(Rectangle())
            }
            .disabled(!entry.isAvailable)
            .buttonStyle(.plain)
            .help(entry.source.location)
            Menu {
                actions
            } label: {
                Image(systemName: "ellipsis")
                    .foregroundStyle(.secondary)
                    .frame(width: 24, height: 24)
                    .contentShape(Rectangle())
            }
            .menuStyle(.button)
            .buttonStyle(.borderless)
            .menuIndicator(.hidden)
            .fixedSize()
            .accessibilityLabel("Actions for \(entry.title)")
            .help("History actions")
            .historyBounds("actions:\(entry.id)")
        }
        .padding(.horizontal, 12)
        .frame(height: 54)
        .background {
            if hovering {
                RoundedRectangle(cornerRadius: 8).fill(Color.primary.opacity(0.06))
            }
        }
        .onHover { hovering = $0 }
        .contextMenu { actions }
    }

    @ViewBuilder private var actions: some View {
        Button("Resume", systemImage: "play.fill") { model.open(entry, .resume) }
            .disabled(!entry.isAvailable)
        Button("Play from Start", systemImage: "backward.end.fill") { model.open(entry, .fromStart) }
            .disabled(!entry.isAvailable)
        if entry.hasKaraoke {
            Button("Open in Karaoke", systemImage: "music.mic") { model.openInKaraoke(entry) }
        }
        Divider()
        Button("Remove from History", systemImage: "minus.circle") { model.remove(entry) }
        if model.canSaveVideo(entry) {
            Button("Save Video…", systemImage: "square.and.arrow.down") { model.saveVideo(entry) }
        }
        Button("Reveal in Finder", systemImage: "folder") { model.reveal(entry) }
            .disabled(!model.canReveal(entry))
        if model.canMoveToTrash(entry) {
            Divider()
            Button("Move to Trash…", systemImage: "trash", role: .destructive) { model.requestMoveToTrash(entry) }
        }
    }
}

/// Keep the marker on the canvas alongside the source, clear of the artwork.
struct HistorySourceLine: View {
    let entry: HistoryEntry

    var body: some View {
        HStack(spacing: 6) {
            Text(entry.location)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            if entry.hasKaraoke {
                KaraokeBadge()
                    .historyBounds("karaoke-badge:\(entry.id)")
            }
        }
        .frame(minHeight: 16)
    }
}

/// The small mark of a history entry whose karaoke result is cached.
struct KaraokeBadge: View {
    var compact = false

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: "music.mic")
            if !compact { Text("Karaoke") }
        }
        .font(.system(size: 12, weight: .medium))
        .foregroundStyle(Color(nsColor: .labelColor))
        .fixedSize()
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Karaoke ready")
        .help("Karaoke is ready for this file")
    }
}

final class HistorySearchTextField: NSTextField {}

private struct HistorySearchField: NSViewRepresentable {
    @Binding var text: String

    func makeNSView(context: Context) -> HistorySearchTextField {
        let field = HistorySearchTextField(frame: .zero)
        field.placeholderString = "Search history"
        field.setAccessibilityLabel("Search history")
        field.font = .systemFont(ofSize: NSFont.systemFontSize)
        field.textColor = .labelColor
        field.isEditable = true
        field.isSelectable = true
        field.isBezeled = false
        field.drawsBackground = false
        field.setContentHuggingPriority(.defaultLow, for: .horizontal)
        field.delegate = context.coordinator
        return field
    }

    func updateNSView(_ field: HistorySearchTextField, context: Context) {
        context.coordinator.text = $text
        if field.stringValue != text {
            field.stringValue = text
            field.currentEditor()?.string = text
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(text: $text) }

    final class Coordinator: NSObject, NSTextFieldDelegate {
        var text: Binding<String>

        init(text: Binding<String>) {
            self.text = text
        }

        func controlTextDidChange(_ notification: Notification) {
            guard let field = notification.object as? NSTextField else { return }
            text.wrappedValue = field.stringValue
        }
    }
}
