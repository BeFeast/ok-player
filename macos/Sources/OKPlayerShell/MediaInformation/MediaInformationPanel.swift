import AppKit
import SwiftUI

/// The Linux window's tabs (#993): streams and tracks, then playback diagnostics.
enum MediaInformationTab: Int, CaseIterable {
    case streams, stats

    var title: String {
        switch self {
        case .streams: "Streams"
        case .stats: "Stats"
        }
    }
}

struct MediaInformationPresentation: Equatable {
    let generation: UInt64
    let status: Status
    let information: MediaInfoSheet?
}

@MainActor
final class MediaInformationPanel: NSPanel, NSWindowDelegate {
    let tabs = NSSegmentedControl(labels: MediaInformationTab.allCases.map(\.title), trackingMode: .selectOne,
                                  target: nil, action: nil)
    let copyButton = NSButton(title: "Copy All", target: nil, action: nil)
    private let sourceLabel = NSTextField(labelWithString: "")
    /// The footer path, as the Linux window shows it.
    let pathLabel = NSTextField(labelWithString: "")
    private let model = MediaInformationModel()
    private var timer: Timer?
    private(set) var presentation: MediaInformationPresentation?
    var readInformation: () -> MediaInformationPresentation?
    var selectedTab: MediaInformationTab { model.tab }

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

    func present() {
        refresh()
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
        updateContent()
    }

    @objc private func changeTab() {
        guard let tab = MediaInformationTab(rawValue: tabs.selectedSegment) else { return }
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
        }
        let tracks = model.tab == .streams ? info?.trackGroups ?? [] : []
        let placeholder: String
        switch presentation?.status {
        case .opening: placeholder = "Loading media information…"
        case nil, .idle: placeholder = "Open media to view its information."
        default: placeholder = empty ?? "No \(model.tab.title.lowercased()) available."
        }
        let content = MediaInformationContent(generation: presentation?.generation, sections: sections,
                                              tracks: tracks, placeholder: placeholder)
        if model.content != content { model.content = content }
    }

    private func build() {
        let root = PalettePanel(fill: .windowBackgroundColor, border: .clear, radius: 0)
        contentView = root
        backgroundColor = .windowBackgroundColor
        sourceLabel.font = .systemFont(ofSize: 16, weight: .semibold)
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

        let body = NSHostingView(rootView: MediaInformationBody(model: model))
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
        let footer = NSStackView(views: [copyButton, done])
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

private struct MediaInformationContent: Equatable {
    var generation: UInt64?
    var sections: [MediaInfoSheet.Section] = []
    var tracks: [MediaInfoSheet.TrackGroup] = []
    var placeholder = "Open media to view its information."
}

private final class MediaInformationModel: ObservableObject {
    @Published var tab = MediaInformationTab.streams
    @Published var content = MediaInformationContent()
}

private struct MediaInformationBody: View {
    @ObservedObject var model: MediaInformationModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                if model.content.sections.isEmpty && model.content.tracks.isEmpty {
                    Text(model.content.placeholder)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 40)
                }
                ForEach(model.content.sections, id: \.title) { section in
                    card(section.title) {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 280), spacing: 20, alignment: .topLeading)],
                                  alignment: .leading, spacing: 8) {
                            ForEach(section.rows, id: \.label) { row in
                                HStack(alignment: .firstTextBaseline, spacing: 12) {
                                    Text(row.label).foregroundStyle(Color.secondary)
                                        .frame(width: 106, alignment: .leading)
                                    Text(row.value)
                                        .fontWeight(row.highlight ? .semibold : .regular)
                                        .foregroundStyle(row.highlight ? Color.accentColor : Color.primary)
                                        .monospacedDigit()
                                        .textSelection(.enabled)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                }
                                .accessibilityElement(children: .combine)
                            }
                        }
                    }
                }
                ForEach(model.content.tracks, id: \.title) { group in
                    trackCard(group)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 20)
            .padding(.vertical, 10)
        }
        .id(ScrollIdentity(generation: model.content.generation, tab: model.tab))
    }

    private struct ScrollIdentity: Hashable {
        let generation: UInt64?
        let tab: MediaInformationTab
    }

    private func trackCard(_ group: MediaInfoSheet.TrackGroup) -> some View {
        card(group.title) {
            // External tracks share the `ext` label, so rows are identified by position.
            ForEach(Array(group.tracks.enumerated()), id: \.offset) { _, track in
                HStack(alignment: .firstTextBaseline, spacing: 14) {
                    Text(track.idLabel).monospacedDigit()
                        .foregroundStyle(Color.secondary)
                        .frame(width: 44, alignment: .leading)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(track.title).fontWeight(track.selected ? .semibold : .regular)
                        if !track.detail.isEmpty {
                            Text(track.detail).font(.caption)
                                .foregroundStyle(Color.secondary)
                        }
                    }
                    Spacer(minLength: 8)
                    if let badge = track.badge {
                        Label(badge, systemImage: "checkmark").font(.caption.weight(.medium))
                            .foregroundStyle(Color.accentColor)
                            .fixedSize()
                    }
                }
                .accessibilityElement(children: .combine)
                .accessibilityAddTraits(track.selected ? .isSelected : [])
            }
        }
    }

    private func card<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 9) {
            Text(title).font(.body.weight(.semibold))
                .accessibilityAddTraits(.isHeader)
            Divider()
            content().font(.callout).foregroundStyle(.primary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(14)
        .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 12))
        .overlay {
            RoundedRectangle(cornerRadius: 12).strokeBorder(Color.primary.opacity(0.08))
                .allowsHitTesting(false)
        }
    }
}

@MainActor
extension PlayerApp {
    func showMediaInformation() {
        if mediaInformationPanel == nil {
            mediaInformationPanel = MediaInformationPanel { [weak self] in
                let identity = MediaInfoSheet.clipboardIdentity()
                guard case .mediaInformation(let generation, let status, let information)? =
                        self?.client?.query(.mediaInformation(appBuild: identity.appBuild,
                                                              platform: identity.platform)) else { return nil }
                return MediaInformationPresentation(generation: generation, status: status, information: information)
            }
        }
        mediaInformationPanel?.present()
    }
}
