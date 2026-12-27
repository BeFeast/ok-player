import AppKit
import SwiftUI

struct HistoryView: View {
    let model: HistoryPageModel
    let posters: HistoryPosters
    var chrome: BrowserChrome? = nil
    var onBounds: ([String: HistoryControl]) -> Void = { _ in }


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
                    header(canSwitch: wide > 1, showFilters: viewport.size.height > 320)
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
                    if let kept = model.kept {
                        banner(kept, symbol: "info.circle", role: .secondary)
                    }
                    content(columns: model.prefersCovers ? wide : 1)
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
        .background(WindowDragBackground())
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self, perform: onBounds)
    }

    private func header(canSwitch: Bool, showFilters: Bool) -> some View {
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
                .accessibilityLabel("Back to Home")
                .help("Back to Home")
                historySearch
                if canSwitch { Spacer(minLength: 4) }
                if canSwitch {
                    Picker("History layout", selection: Binding(get: { model.prefersCovers }, set: { model.prefersCovers = $0 })) {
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
            if !model.privateSession && showFilters {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 5) { mainFilters; missingFilter }
                    VStack(alignment: .leading, spacing: 5) {
                        HStack(spacing: 5) { mainFilters }
                        missingFilter
                    }
                }.buttonStyle(.plain)
                if model.showMoreFilters {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 8) { extraCategories; extraFilters }
                        VStack(alignment: .leading, spacing: 5) { extraCategories; extraFilters }
                    }
                } else if moreSelected {
                    Button("Clear filters", action: model.clearFilters).buttonStyle(.link)
                }
            }
            if model.showsMissing {
                if model.listsAllMissing { missingBar }
            } else if (canSwitch || !model.search.isEmpty) && !model.summary.isEmpty {
                Text(model.summary)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.bottom, 12)
    }

    @ViewBuilder private var mainFilters: some View {
        filter("All", nil)
        filter("Movies", .movie)
        filter("Series", .series)
        filter("YouTube", .youtube)
        Button { model.showMoreFilters.toggle() } label: {
            HStack(spacing: 3) {
                Text("More")
                Image(systemName: model.showMoreFilters ? "chevron.down" : "chevron.right")
                    .font(.caption2)
            }
            .font(.system(size: 12, weight: .medium))
            .padding(.horizontal, 9).frame(height: 26)
            .background(moreSelected ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.08),
                        in: Capsule())
            .contentShape(Capsule())
        }.accessibilityLabel("More filters")
    }

    /// Offered only while there are files to find or remove.
    @ViewBuilder private var missingFilter: some View {
        if model.missingCount > 0 {
            HistoryButton("filter-missing", action: model.showMissing) {
                chip("Missing \(model.missingCount)", active: model.showsMissing)
            }
            .fixedSize()
            .accessibilityAddTraits(model.showsMissing ? .isSelected : [])
            .help("Files that are no longer where you opened them")
        }
    }

    private var missingBar: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(model.missingCount == 1 ? "1 file is no longer where you opened it"
                    : "\(model.missingCount) files are no longer where you opened them")
                    .font(.callout.weight(.semibold))
                Text("Removing them also forgets their saved positions. Nothing is deleted from disk.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
            HistoryButton("remove-missing", action: model.requestRemoveMissing) {
                Text(model.missingCount == 1 ? "Remove…" : "Remove All \(model.missingCount)…").foregroundStyle(.red)
            }.fixedSize()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 9))
        .overlay(RoundedRectangle(cornerRadius: 9).strokeBorder(PaletteRole.borderSubtle.swiftUI, lineWidth: 0.5))
    }

    private var historySearch: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            HistorySearchField(text: Binding(get: { model.search }, set: { model.setSearch($0) }),
                               onCreate: { chrome?.historyField = $0 })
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
        .padding(.vertical, 7)
        .background(PaletteRole.surfaceRaised.swiftUI, in: Capsule())
        .overlay(Capsule().strokeBorder(PaletteRole.borderSubtle.swiftUI, lineWidth: 0.5))
        .accessibilityHint(model.summary)
    }

    private var moreSelected: Bool {
        model.showMoreFilters || !model.filters.isEmpty
            || model.category == .clip || model.category == .concert || model.category == .other
    }

    private var extraCategories: some View {
        HStack(spacing: 5) {
            filter("Clips", .clip)
            filter("Concerts", .concert)
            filter("Other", .other)
        }.buttonStyle(.plain).fixedSize()
    }

    private var extraFilters: some View {
        HStack(spacing: 6) {
            ForEach(HistoryPageModel.Facet.allCases, id: \.self) { facet in
                Menu(model.filters[facet] ?? facet.rawValue) {
                    Button("Any \(facet.rawValue.lowercased())") { model.setFilter(facet, to: nil) }
                    ForEach(facet.options, id: \.self) { option in
                        Button(option) { model.setFilter(facet, to: option) }
                    }
                }.fixedSize().accessibilityLabel(facet.rawValue)
            }
            Button("Reset", action: model.clearFilters).buttonStyle(.link)
        }.controlSize(.small).fixedSize()
    }

    private func filter(_ title: String, _ value: HistoryCategory?) -> some View {
        let active = model.category == value && !model.showsMissing
        return Button { model.setCategory(value) } label: { chip(title, active: active) }
            .accessibilityAddTraits(active ? .isSelected : [])
    }

    private func chip(_ title: String, active: Bool) -> some View {
        Text(title).font(.system(size: 12, weight: active ? .semibold : .medium))
            .padding(.horizontal, 10).frame(height: 26)
            .background(active ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.08), in: Capsule())
            .contentShape(Capsule())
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
            ScrollViewReader { reader in
                rows(sections, columns: columns)
                    .id(model.search + "/" + (model.showsMissing ? "missing" : model.category?.rawValue ?? ""))
                    .onChange(of: model.scrollTarget, initial: true) { _, target in
                        guard let target else { return }
                        reader.scrollTo(target)
                        model.scrollTarget = nil
                    }
            }
        }
    }

    private func listRows(_ entries: [HistoryEntry]) -> some View {
        ForEach(entries) { entry in
            HistoryRow(entry: entry, model: model, posters: posters)
                .historyBounds(entry.id).id(entry.id)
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
                        ForEach(HistoryCluster.rows(section.entries)) { cluster in
                            if let key = cluster.key {
                                let expanded = model.expanded.contains(key)
                                let toggle: () -> Void = {
                                    if expanded { model.expanded.remove(key) }
                                    else { model.expanded.insert(key) }
                                }
                                HistoryButton("group:\(key)", action: toggle) {
                                    HStack {
                                        Image(systemName: expanded ? "chevron.down" : "chevron.right")
                                        Text(cluster.title).font(.headline).lineLimit(1)
                                        Spacer()
                                        Text(cluster.entries[0].whenLabel).font(.caption).foregroundStyle(.secondary)
                                    }
                                    .padding(10)
                                    .background(.quaternary, in: RoundedRectangle(cornerRadius: 9))
                                    .contentShape(Rectangle())
                                }.buttonStyle(.plain)
                                if expanded { listRows(cluster.entries) }
                            } else {
                                listRows(cluster.entries)
                            }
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
            .background(WindowDragBackground())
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
            VStack(alignment: .leading, spacing: 2) {
                if cover { coverItem } else { listItem }
                if let preview = entry.previewFrom, entry.isAvailable {
                    ResumeChoices(main: entry.position, preview: preview,
                                  resume: { model.open(entry, .resume) },
                                  show: { model.open(entry, .resume, preview: true) })
                        .padding(.leading, cover ? 0 : 84).padding(.bottom, 6)
                }
            }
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
                        Text(entry.isAvailable ? historyStateText(entry) : entry.unavailableLabel)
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
            .overlay(alignment: .bottomLeading) {
                if entry.isMissing { findButton.padding(10) }
            }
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
            if entry.isMissing {
                HStack(spacing: 12) {
                    listLead.opacity(0.6)
                    findButton
                    listTrail
                }
                .frame(maxWidth: .infinity, minHeight: 54)
                .help(entry.source.location)
            } else {
                Button { model.open(entry, .resume) } label: {
                    HStack(spacing: 12) {
                        listLead
                        listTrail
                    }
                    .frame(maxWidth: .infinity, minHeight: 54)
                    .contentShape(Rectangle())
                }
                .frame(minWidth: 0, maxWidth: .infinity)
                .disabled(!entry.isAvailable)
                .buttonStyle(.plain)
                .help(entry.source.kind == .local ? entry.source.location : entry.location)
            }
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

    private var listLead: some View {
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
        }
    }

    private var listTrail: some View {
        VStack(alignment: .trailing, spacing: 3) {
            Text(entry.whenLabel)
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(entry.isAvailable ? historyStateText(entry) : entry.unavailableLabel)
                .font(.caption.weight(.semibold))
                .monospacedDigit()
                .foregroundStyle(.secondary)
        }
        .lineLimit(1)
        .fixedSize(horizontal: true, vertical: false)
    }

    private var findButton: some View {
        HistoryButton("find:\(entry.id)", action: { model.requestFind(entry) }) { Text("Find…") }
            .controlSize(.small)
            .fixedSize()
            .accessibilityLabel("Find \(entry.title)")
            .help("Choose where this file is now")
    }

    private var menu: some View {
        Menu {
            actions
        } label: {
            Image(systemName: "ellipsis")
                .foregroundStyle(.secondary)
                .frame(width: 28, height: 28)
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
        if entry.isMissing {
            Button("Find File…", systemImage: "magnifyingglass") { model.requestFind(entry) }
            Divider()
        }
        Button("Resume", systemImage: "play.fill") { model.open(entry, .resume) }
            .disabled(!entry.isAvailable)
        Button("Play from Start", systemImage: "backward.end.fill") { model.open(entry, .fromStart) }
            .disabled(!entry.isAvailable)
        if entry.hasKaraoke {
            Button("Open in Karaoke", systemImage: "music.mic") { model.openInKaraoke(entry) }
        }
        Divider()
        Button("Play Next", systemImage: "text.insert") { model.enqueue(entry) }.disabled(!entry.isAvailable)
        Button(entry.hiddenFromContinue == true ? "Show in Continue" : "Hide from Continue") {
            model.hide(entry, fromHistory: false)
        }
        Button("Hide from History", systemImage: "eye.slash") { model.hide(entry, fromHistory: true) }
        if entry.remoteId == nil {
            Menu("Media Type") {
                Button("Automatic") { model.changeCategory(entry, to: nil) }
                ForEach(HistoryCategory.allCases, id: \.self) { category in
                    let title = category == .youtube ? "YouTube" : category.rawValue.capitalized
                    Button {
                        model.changeCategory(entry, to: category)
                    } label: {
                        if category == entry.category {
                            Label(title, systemImage: "checkmark")
                        } else {
                            Text(title)
                        }
                    }
                }
            }
            Divider()
            Button("Forget Saved Position and History", role: .destructive) { model.remove(entry) }
        }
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
            Text([entry.device, entry.location].compactMap { $0 }.joined(separator: " · "))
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

struct HistorySearchField: NSViewRepresentable {
    @Binding var text: String
    var placeholder = "Search history"
    var onCreate: ((NSTextField) -> Void)?
    /// Escape in the field; returns whether it was handled.
    var onCancel: () -> Bool = { false }

    func makeNSView(context: Context) -> HistorySearchTextField {
        let field = HistorySearchTextField(frame: .zero)
        field.placeholderString = placeholder
        field.setAccessibilityLabel(placeholder)
        field.font = .systemFont(ofSize: NSFont.systemFontSize)
        field.textColor = .labelColor
        field.isEditable = true
        field.isSelectable = true
        field.isBezeled = false
        field.drawsBackground = false
        field.setContentHuggingPriority(.defaultLow, for: .horizontal)
        field.delegate = context.coordinator
        onCreate?(field)
        return field
    }

    func updateNSView(_ field: HistorySearchTextField, context: Context) {
        context.coordinator.text = $text
        context.coordinator.onCancel = onCancel
        if field.stringValue != text {
            field.stringValue = text
            field.currentEditor()?.string = text
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(text: $text) }

    final class Coordinator: NSObject, NSTextFieldDelegate {
        var text: Binding<String>
        var onCancel: () -> Bool = { false }

        init(text: Binding<String>) {
            self.text = text
        }

        func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
            selector == #selector(NSResponder.cancelOperation(_:)) && !textView.hasMarkedText() && onCancel()
        }

        func controlTextDidChange(_ notification: Notification) {
            guard let field = notification.object as? NSTextField else { return }
            text.wrappedValue = field.stringValue
        }
    }
}

/// Only group keys supplied by the session join rows. Never infer identity
/// from titles, years, paths, durations or devices in the view.
struct HistoryCluster: Identifiable {
    let key: String?
    var entries: [HistoryEntry]
    var id: String { key ?? entries[0].id }
    var title: String {
        if key?.hasPrefix("short:") == true { return "\(entries.count) short views" }
        if key?.hasPrefix("copies:") == true { return "\(entries[0].title) · \(entries.count) views" }
        return "\(entries[0].title) · \(entries.count) episodes"
    }

    static func rows(_ entries: [HistoryEntry]) -> [HistoryCluster] {
        var rows: [HistoryCluster] = []
        for entry in entries {
            if let group = entry.group, rows.last?.key == group {
                rows[rows.count - 1].entries.append(entry)
            } else {
                rows.append(HistoryCluster(key: entry.group, entries: [entry]))
            }
        }
        return rows
    }
}

struct ResumeChoices: View {
    let main: Double
    let preview: Double
    let resume, show: () -> Void
    private func label(_ seconds: Double) -> String {
        let s = Int(seconds.rounded(.down))
        return String(format: "%02d:%02d", s / 60, s % 60)
    }

    var body: some View {
        HStack(spacing: 6) {
            Button(action: resume) { Label(label(main), systemImage: "play.fill") }.help("Resume")
            Button(action: show) { Label(label(preview), systemImage: "clock.arrow.circlepath") }.help("Short viewing")
        }.controlSize(.small).monospacedDigit()
    }
}
