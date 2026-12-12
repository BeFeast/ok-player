import AppKit
import SwiftUI

struct HistoryView: View {
    let model: HistoryPageModel
    let posters: HistoryPosters
    var onBounds: ([String: HistoryControl]) -> Void = { _ in }
    @State private var prefersCovers = true

    /// The same items and actions stay mounted as a list in narrow windows.
    static func columns(width: CGFloat, height: CGFloat, prefersCovers: Bool) -> Int {
        guard prefersCovers, width >= 582, height >= 420 else { return 1 }
        return min(4, max(2, Int((min(width - 56, 1040) + 20) / 236)))
    }

    var body: some View {
        VStack(spacing: 0) {
            GeometryReader { viewport in
                let wide = Self.columns(width: viewport.size.width, height: viewport.size.height, prefersCovers: true)
                let margin: CGFloat = wide > 1 ? 28 : 20
                VStack(spacing: 0) {
                    header(canSwitch: wide > 1)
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
                    content(columns: prefersCovers ? wide : 1)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                .frame(width: min(1040, max(0, viewport.size.width - 2 * margin)))
                .padding(.horizontal, margin)
                .padding(.top, wide > 1 ? 14 : 6)
                .frame(maxWidth: .infinity)
            }
            HistoryFooter(privateSession: model.privateSession, onBack: model.onBack, settings: model.onShowSettings)
        }
        .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
        .background(Color(nsColor: .windowBackgroundColor))
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self, perform: onBounds)
    }

    private func header(canSwitch: Bool) -> some View {
        VStack(alignment: .leading, spacing: 9) {
            HStack(spacing: 10) {
                HistoryButton("back", action: model.onBack) {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 13, weight: .semibold))
                        .frame(width: 28, height: 28)
                        .background(.quaternary, in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Back to Continue watching")
                .help("Back to Continue watching")
                Text("History")
                    .font(.system(size: canSwitch ? 26 : 20, weight: .bold))
                    .accessibilityAddTraits(.isHeader)
                Spacer(minLength: 4)
                if canSwitch {
                    Picker("History layout", selection: $prefersCovers) {
                        Image(systemName: "square.grid.2x2").accessibilityLabel("Covers").tag(true)
                        Image(systemName: "list.bullet").accessibilityLabel("List").tag(false)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(width: 78)
                    .help("Show covers or a list")
                    Divider().frame(height: 16).padding(.horizontal, 4)
                }
                Toggle("Private session", isOn: Binding(get: { model.privateSession },
                                                        set: { model.setPrivate($0) }))
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .help("While on, new activity is not recorded")
                    .fixedSize()
                    .historyBounds("private-toggle", action: { model.setPrivate(!model.privateSession) })
            }
            .foregroundStyle(.primary)
            if canSwitch && !model.summary.isEmpty {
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
            .padding(.horizontal, 12)
            .padding(.vertical, canSwitch ? 9 : 6)
            .background(Color(nsColor: .controlBackgroundColor), in: Capsule())
            .overlay(Capsule().strokeBorder(Color(nsColor: .separatorColor), lineWidth: 0.5))
            .accessibilityHint(model.summary)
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

    @ViewBuilder private func content(columns: Int) -> some View {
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
            rows(sections, columns: columns).id(model.search)
        }
    }

    private func rows(_ sections: [HistorySection], columns: Int) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(sections, id: \.bucket) { section in
                    HStack(spacing: 10) {
                        Text(section.header)
                            .font(.system(size: 11, weight: .semibold))
                            .tracking(0.8)
                            .foregroundStyle(.secondary)
                            .accessibilityAddTraits(.isHeader)
                        Rectangle().fill(.quaternary).frame(height: 1)
                    }
                    .padding(.top, columns > 1 ? 16 : 6)
                    .padding(.bottom, columns > 1 ? 12 : 4)
                    if columns > 1 {
                        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 20), count: columns),
                                  alignment: .leading, spacing: 20) {
                            ForEach(section.entries) { entry in
                                HistoryRow(entry: entry, model: model, posters: posters, cover: true)
                                    .historyBounds(entry.id)
                            }
                        }
                    } else {
                        ForEach(section.entries) { entry in
                            HistoryRow(entry: entry, model: model, posters: posters)
                                .historyBounds(entry.id)
                        }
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
    var cover = false
    @State private var hovering = false

    var body: some View {
        Group {
            if cover { coverItem } else { listItem }
        }
        .onHover { hovering = $0 }
        .contextMenu { actions }
    }

    private var coverItem: some View {
        VStack(alignment: .leading, spacing: 7) {
            HistoryButton("resume:\(entry.id)", action: { model.open(entry, .resume) }) {
                Color.clear.aspectRatio(16.0 / 9.0, contentMode: .fit)
                    .overlay {
                        GeometryReader { size in
                            HistoryPoster(entry: entry, posters: posters, privateSession: model.privateSession,
                                          width: size.size.width, height: size.size.height)
                        }
                    }
                    .overlay {
                        if hovering && entry.isAvailable {
                            Image(systemName: "play.fill")
                                .font(.title3.bold())
                                .foregroundStyle(.black.opacity(0.8))
                                .frame(width: 40, height: 40)
                                .background(.white, in: Circle())
                                .shadow(radius: 8)
                        }
                    }
                    .overlay(alignment: .bottomTrailing) {
                        Text(entry.isAvailable ? historyStateText(entry) : "Missing")
                            .font(.caption.weight(.semibold)).monospacedDigit()
                            .foregroundStyle(.white)
                            .padding(.horizontal, 6).padding(.vertical, 3)
                            .background(.black.opacity(0.7), in: RoundedRectangle(cornerRadius: 5))
                            .padding(10)
                    }
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!entry.isAvailable)
            .accessibilityLabel("Resume \(entry.title)")
            HStack(spacing: 5) {
                Button { model.open(entry, .resume) } label: {
                    Text(entry.title).font(.body.weight(.semibold)).lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .buttonStyle(.plain)
                .disabled(!entry.isAvailable)
                .help(entry.title)
                menu
            }
            HStack(spacing: 6) {
                HistorySourceLine(entry: entry)
                Spacer(minLength: 0)
                Text(entry.whenLabel).lineLimit(1).font(.caption).foregroundStyle(.secondary)
            }
            .frame(height: 16)
        }
    }

    private var listItem: some View {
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
            .frame(minWidth: 0, maxWidth: .infinity)
            .disabled(!entry.isAvailable)
            .buttonStyle(.plain)
            .help(entry.source.kind == .local ? entry.source.location : entry.location)
            menu
        }
        .padding(.horizontal, 8)
        .frame(height: 54)
        .background {
            if hovering {
                RoundedRectangle(cornerRadius: 8).fill(Color.primary.opacity(0.06))
            }
        }
    }

    private var menu: some View {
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
