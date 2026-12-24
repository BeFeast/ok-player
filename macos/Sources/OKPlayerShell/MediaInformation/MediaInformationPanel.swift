import AppKit
import SwiftUI

/// A YouTube, Facebook or Instagram video adds its About tab (the page's facts
/// and full description, #1328, #1128) after the two diagnostics tabs.
enum MediaInformationTab: Int, CaseIterable {
    case streams, stats, videoDescription

    var title: String {
        switch self {
        case .streams: "Streams"
        case .stats: "Stats"
        case .videoDescription: "About"
        }
    }
}

struct MediaInformationPresentation: Equatable {
    let generation: UInt64
    let status: Status
    let information: MediaInfoSheet?

    var publicPage: URL? {
        switch status {
        case .idle, .opening: nil
        case .playing, .paused, .ended: information?.publicPage
        }
    }
}

@MainActor
final class MediaInformationPanel: NSPanel, NSWindowDelegate {
    let tabs = NSSegmentedControl(labels: [MediaInformationTab.streams.title, MediaInformationTab.stats.title],
                                  trackingMode: .selectOne,
                                  target: nil, action: nil)
    let copyButton = NSButton(title: "Copy All", target: nil, action: nil)
    let browserButton = NSButton(title: "Open in Browser", target: nil, action: nil)
    var openInBrowser: (URL) -> Void = { NSWorkspace.shared.open($0) }
    /// Seek the playing video to a time code of its description.
    var seek: (Double) -> Void = { _ in }
    /// The reader was on About when its video went away, and has chosen no other tab since.
    private var returnsToAbout = false
    private let sourceLabel = NSTextField(labelWithString: "")
    /// The footer path, as the Linux window shows it.
    let pathLabel = NSTextField(labelWithString: "")
    private let model = MediaInformationModel()
    private var timer: Timer?
    private(set) var presentation: MediaInformationPresentation?
    var readInformation: () -> MediaInformationPresentation?
    var selectedTab: MediaInformationTab { model.tab }
    var displayedDescription: String? { model.content.about?.description }
    var displayedAbout: VideoAbout? { model.content.about }

    init(readInformation: @escaping () -> MediaInformationPresentation?) {
        self.readInformation = readInformation
        super.init(contentRect: NSRect(x: 0, y: 0, width: 660, height: 510),
                   styleMask: [.titled, .closable, .resizable, .utilityWindow],
                   backing: .buffered, defer: false)
        title = "Media Information"
        contentMinSize = NSSize(width: 420, height: 300)
        isReleasedWhenClosed = false
        hidesOnDeactivate = false
        isFloatingPanel = false
        isExcludedFromWindowsMenu = false
        collectionBehavior.insert(.fullScreenAuxiliary)
        delegate = self
        build()
        center()
    }

    required init?(coder: NSCoder) { fatalError("Use init(readInformation:)") }

    /// `tab` is shown when the current media has it; About exists only for a
    /// video's public page, so another item keeps the tab the reader last chose.
    func present(selecting tab: MediaInformationTab? = nil) {
        refresh()
        if tab != nil { returnsToAbout = false }
        if let tab, tab.rawValue < tabs.segmentCount, model.tab != tab {
            model.tab = tab
            tabs.selectedSegment = tab.rawValue
            updateContent()
        }
        makeKeyAndOrderFront(nil)
        guard timer == nil else { return }
        let refreshTimer = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.refresh() }
        }
        RunLoop.main.add(refreshTimer, forMode: .common)
        timer = refreshTimer
    }

    func windowWillClose(_ notification: Notification) {
        timer?.invalidate()
        timer = nil
    }

    func refresh() {
        let next = readInformation()
        guard next != presentation else { return }
        presentation = next
        sourceLabel.stringValue = next?.information?.title ?? ""
        sourceLabel.toolTip = next?.information?.title
        pathLabel.stringValue = next?.information?.path ?? ""
        pathLabel.toolTip = next?.information?.path
        copyButton.isEnabled = next?.information != nil
        let hasPage = next?.publicPage != nil
        browserButton.isHidden = !hasPage
        browserButton.isEnabled = hasPage
        browserButton.toolTip = "Open this video on \(next?.information?.publicSite ?? "the web") in the default browser"
        let descriptionTab = MediaInformationTab.videoDescription
        let count = descriptionTab.rawValue + (hasPage ? 1 : 0)
        if tabs.segmentCount != count {
            // Between two videos there is no page for a moment.
            if !hasPage && model.tab == descriptionTab {
                model.tab = .streams
                returnsToAbout = true
            } else if hasPage && returnsToAbout {
                model.tab = descriptionTab
                returnsToAbout = false
            }
            tabs.segmentCount = count
            if hasPage { tabs.setLabel(descriptionTab.title, forSegment: descriptionTab.rawValue) }
            tabs.selectedSegment = model.tab.rawValue
        }
        updateContent()
    }

    @objc private func openVideo() {
        // A new item can load between a refresh and the click. Do not send
        // either video to the browser if the displayed item has changed.
        guard let shown = presentation, let page = shown.publicPage else { return }
        refresh()
        guard presentation?.generation == shown.generation, presentation?.publicPage == page else { return }
        openInBrowser(page)
    }

    /// A click on a link of the About tab. A time code moves only the video it
    /// was shown for, which may have been replaced since the last refresh.
    func follow(_ url: URL) {
        guard let seconds = VideoAbout.seconds(from: url) else {
            if VideoAbout.isWeb(url) { openInBrowser(url) }
            return
        }
        guard let shown = presentation else { return }
        refresh()
        guard presentation?.generation == shown.generation, presentation?.publicPage == shown.publicPage else { return }
        seek(seconds)
    }

    @objc private func changeTab() {
        guard let tab = MediaInformationTab(rawValue: tabs.selectedSegment) else { return }
        returnsToAbout = false
        model.tab = tab
        updateContent()
    }

    @objc private func copyInformation() {
        // Read again at invocation so Copy All cannot race an outstanding open.
        refresh()
        guard let text = presentation?.information?.clipboardText else { return }
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        if pasteboard.setString(text, forType: .string) {
            NSAccessibility.post(element: copyButton, notification: .announcementRequested,
                                 userInfo: [.announcement: "Media information copied",
                                            .priority: NSAccessibilityPriorityLevel.medium.rawValue])
        }
    }

    private func updateContent() {
        let info = presentation?.information
        let sections: [MediaInfoSheet.Section]
        let empty: String?
        switch model.tab {
        case .streams:
            sections = info?.streams ?? []
            empty = info?.streamsEmpty
        case .stats:
            sections = info?.stats ?? []
            empty = info?.statsEmpty
        case .videoDescription:
            sections = []
            empty = "No details available."
        }
        let tracks = model.tab == .streams ? info?.trackGroups ?? [] : []
        let placeholder: String
        switch presentation?.status {
        case .opening: placeholder = "Loading media information…"
        case nil, .idle: placeholder = "Open media to view its information."
        default: placeholder = empty ?? "No \(model.tab.title.lowercased()) available."
        }
        let content = MediaInformationContent(generation: presentation?.generation,
                                              readings: MediaReadings(sections, tab: model.tab),
                                              tracks: tracks, placeholder: placeholder,
                                              about: model.tab == .videoDescription ? info?.videoAbout : nil)
        if model.content != content { model.content = content }
    }

    private func build() {
        let root = PalettePanel(fill: SettingsStyle.canvas, border: .clear, radius: 0)
        contentView = root
        backgroundColor = SettingsStyle.canvas
        sourceLabel.font = .systemFont(ofSize: 18, weight: .semibold)
        sourceLabel.textColor = .labelColor
        sourceLabel.lineBreakMode = .byTruncatingMiddle
        sourceLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        sourceLabel.setAccessibilityLabel("Media title")

        tabs.selectedSegment = MediaInformationTab.streams.rawValue
        tabs.segmentStyle = .automatic
        tabs.setContentHuggingPriority(.required, for: .horizontal)
        tabs.setContentCompressionResistancePriority(.required, for: .horizontal)
        tabs.target = self
        tabs.action = #selector(changeTab)
        tabs.setAccessibilityLabel("Media information tabs")

        let body = NSHostingView(rootView: MediaInformationBody(model: model) { [weak self] in self?.follow($0) })
        body.sizingOptions = []
        let done = NSButton(title: "Done", target: self, action: #selector(performClose(_:)))
        done.bezelStyle = .rounded
        done.keyEquivalent = "\u{1b}"
        pathLabel.font = .systemFont(ofSize: 12)
        pathLabel.textColor = .secondaryLabelColor
        pathLabel.lineBreakMode = .byTruncatingMiddle
        pathLabel.isSelectable = true
        pathLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        pathLabel.setAccessibilityLabel("Path")
        browserButton.bezelStyle = .rounded
        browserButton.target = self
        browserButton.action = #selector(openVideo)
        browserButton.isHidden = true
        browserButton.isEnabled = false
        let footer = NSStackView(views: [browserButton, copyButton, done])
        footer.alignment = .centerY
        footer.spacing = 8

        [sourceLabel, tabs, body, pathLabel, footer].forEach {
            $0.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview($0)
        }

        copyButton.bezelStyle = .rounded
        copyButton.image = NSImage(systemSymbolName: "document.on.document", accessibilityDescription: nil)
        copyButton.imagePosition = .imageLeading
        copyButton.target = self
        copyButton.action = #selector(copyInformation)
        copyButton.isEnabled = false

        let split = NSBox()
        split.boxType = .separator
        split.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(split)

        NSLayoutConstraint.activate([
            sourceLabel.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            sourceLabel.trailingAnchor.constraint(equalTo: tabs.leadingAnchor, constant: -14),
            sourceLabel.centerYAnchor.constraint(equalTo: tabs.centerYAnchor),
            tabs.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            tabs.topAnchor.constraint(equalTo: root.topAnchor, constant: 14),
            body.topAnchor.constraint(equalTo: tabs.bottomAnchor, constant: 6),
            body.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            body.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            body.bottomAnchor.constraint(equalTo: split.topAnchor),
            split.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            split.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            split.bottomAnchor.constraint(equalTo: footer.topAnchor, constant: -10),
            footer.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            footer.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -12),
            pathLabel.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            pathLabel.trailingAnchor.constraint(lessThanOrEqualTo: footer.leadingAnchor, constant: -12),
            pathLabel.centerYAnchor.constraint(equalTo: footer.centerYAnchor),
        ])
    }
}

/// Pull a few readings out of the session's table without reformatting their
/// values. Match both section and row so a file tag cannot become a diagnostic.
struct MediaReadings: Equatable {
    var headline: [MediaInfoSheet.Row] = []
    var details: [MediaInfoSheet.Section]

    init(_ sections: [MediaInfoSheet.Section], tab: MediaInformationTab) {
        let candidates = tab == .streams
            ? [("Video", "Resolution"), ("Video", "Container FPS"), ("Video", "Bit Depth"),
               ("File", "Duration"), ("File", "Size"), ("File", "Average Bitrate")]
            : [("Live · Performance", "A/V Sync"), ("Live · Performance", "Dropped Frames"),
               ("Display · Output", "Presented FPS"), ("Display · Output", "Display FPS"),
               ("Live · Performance", "Cache")]
        details = sections
        for (title, label) in candidates {
            guard let index = details.firstIndex(where: { $0.title == title }) else { continue }
            var rows = details[index].rows
            guard let match = rows.firstIndex(where: { $0.label == label }) else { continue }
            headline.append(rows.remove(at: match))
            if rows.isEmpty {
                details.remove(at: index)
            } else {
                details[index] = .init(title: title, rows: rows)
            }
            if headline.count == 3 { break }
        }
    }
}

private struct MediaInformationContent: Equatable {
    var generation: UInt64?
    var readings = MediaReadings([], tab: .streams)
    var tracks: [MediaInfoSheet.TrackGroup] = []
    var placeholder = "Open media to view its information."
    var about: VideoAbout?
}

private final class MediaInformationModel: ObservableObject {
    @Published var tab = MediaInformationTab.streams
    @Published var content = MediaInformationContent()
}

private struct MediaInformationBody: View {
    @ObservedObject var model: MediaInformationModel
    let follow: (URL) -> Void

    var body: some View {
        let readings = model.content.readings
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                if let about = model.content.about {
                    VideoAboutView(about: about, follow: follow)
                } else if !readings.headline.isEmpty {
                    summary(readings.headline)
                } else if readings.details.isEmpty && model.content.tracks.isEmpty {
                    Text(model.content.placeholder)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 40)
                }
                ForEach(Array(readings.details.enumerated()), id: \.offset) { index, section in
                    if index > 0 { Divider() }
                    heading(section.title, symbol: symbol(for: section.title))
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 284), spacing: 24, alignment: .topLeading)],
                              alignment: .leading, spacing: 9) {
                        ForEach(Array(section.rows.enumerated()), id: \.offset) { _, row in
                            HStack(alignment: .firstTextBaseline, spacing: 10) {
                                Text(row.label).foregroundStyle(.secondary)
                                    .frame(width: 111, alignment: .leading)
                                Text(row.value)
                                    .fontWeight(row.highlight ? .semibold : .medium)
                                    .foregroundStyle(row.highlight ? Color.accentColor : Color.primary)
                                    .monospacedDigit()
                                    .textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .font(.callout)
                            .accessibilityElement(children: .combine)
                        }
                    }
                }
                ForEach(model.content.tracks, id: \.title) { group in
                    Divider()
                    heading(group.title, symbol: group.kind == .audio ? "waveform" : "captions.bubble")
                    tracks(group)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 20)
            .padding(.top, 10)
            .padding(.bottom, 20)
        }
        .id(ScrollIdentity(generation: model.content.generation, tab: model.tab))
    }

    private struct ScrollIdentity: Hashable {
        let generation: UInt64?
        let tab: MediaInformationTab
    }

    private func summary(_ rows: [MediaInfoSheet.Row]) -> some View {
        HStack(alignment: .top, spacing: 12) {
            ForEach(Array(rows.enumerated()), id: \.offset) { index, row in
                if index > 0 { Divider() }
                VStack(alignment: .leading, spacing: 5) {
                    Text(row.label).font(.caption.weight(.medium)).foregroundStyle(.secondary)
                    Text(row.value)
                        .font(.system(size: 22, weight: .semibold, design: .rounded))
                        .monospacedDigit()
                        .minimumScaleFactor(0.68)
                        .lineLimit(1)
                        .textSelection(.enabled)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityElement(children: .combine)
            }
        }
        .padding(16)
        .background(LinearGradient(colors: [Color.accentColor.opacity(0.14), Color.accentColor.opacity(0.055)],
                                   startPoint: .topLeading, endPoint: .bottomTrailing),
                    in: RoundedRectangle(cornerRadius: 15))
    }

    private func symbol(for section: String) -> String {
        switch section {
        case "File": "doc"
        case "Video": "film"
        case "Tags": "tag"
        case "Decode · Render": "cpu"
        case "Live · Performance": "waveform.path.ecg"
        case "Display · Output": "display"
        default: "info.circle"
        }
    }

    private func heading(_ title: String, symbol: String) -> some View {
        Label(title, systemImage: symbol)
            .font(.system(size: 15, weight: .semibold))
            .accessibilityAddTraits(.isHeader)
            .padding(.bottom, -6)
    }

    private func tracks(_ group: MediaInfoSheet.TrackGroup) -> some View {
        VStack(spacing: 2) {
            // External tracks share the same label.
            ForEach(Array(group.tracks.enumerated()), id: \.offset) { _, track in
                HStack(spacing: 12) {
                    Text(track.idLabel).font(.callout.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .frame(width: 44, alignment: .leading)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(track.title).fontWeight(track.selected ? .semibold : .regular)
                        if !track.detail.isEmpty {
                            Text(track.detail).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    Spacer(minLength: 8)
                    if let badge = track.badge {
                        Label(badge, systemImage: "checkmark.circle.fill").font(.caption.weight(.semibold))
                            .foregroundStyle(Color.accentColor)
                            .fixedSize()
                    }
                }
                .padding(10)
                .background(Color.accentColor.opacity(track.selected ? 0.1 : 0), in: RoundedRectangle(cornerRadius: 10))
                .accessibilityElement(children: .combine)
                .accessibilityAddTraits(track.selected ? .isSelected : [])
            }
        }
    }
}

@MainActor
extension PlayerApp {
    func showMediaInformation(selecting tab: MediaInformationTab? = nil) {
        if mediaInformationPanel == nil {
            mediaInformationPanel = MediaInformationPanel { [weak self] in
                let identity = MediaInfoSheet.clipboardIdentity()
                let query = Query.mediaInformationWithPage(appBuild: identity.appBuild, platform: identity.platform)
                guard case .mediaInformationWithPage(let generation, let status, let information)? =
                        self?.client?.query(query) else { return nil }
                return MediaInformationPresentation(generation: generation, status: status, information: information)
            }
            mediaInformationPanel?.seek = { [weak self] seconds in
                _ = self?.client?.dispatch(.seek(seconds: seconds, mode: .absolute, precision: .exact))
            }
        }
        mediaInformationPanel?.present(selecting: tab)
    }
}
