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
        let root = PaletteSurface(fill: .canvas)
        contentView = root

        let icon = NSImageView()
        icon.image = NSImage(systemSymbolName: "info.circle.fill", accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(pointSize: 28, weight: .regular))
        icon.contentTintColor = PaletteRole.accent.color
        icon.setAccessibilityElement(false)
        let heading = NSTextField(labelWithString: title)
        heading.font = .systemFont(ofSize: 19, weight: .semibold)
        sourceLabel.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        sourceLabel.textColor = PaletteRole.textMuted.color
        sourceLabel.lineBreakMode = .byTruncatingMiddle
        sourceLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        let headerLabels = NSStackView(views: [heading, sourceLabel])
        headerLabels.orientation = .vertical
        headerLabels.alignment = .leading
        headerLabels.spacing = 3
        let header = NSStackView(views: [icon, headerLabels])
        header.alignment = .centerY
        header.spacing = 12

        tabs.selectedSegment = MediaInformationTab.streams.rawValue
        tabs.segmentStyle = .rounded
        tabs.target = self
        tabs.action = #selector(changeTab)
        tabs.setAccessibilityLabel("Media information tabs")

        let body = NSHostingView(rootView: MediaInformationBody(model: model))
        body.sizingOptions = []
        let done = NSButton(title: "Done", target: self, action: #selector(performClose(_:)))
        done.bezelStyle = .rounded
        done.keyEquivalent = "\u{1b}"
        pathLabel.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
        pathLabel.textColor = PaletteRole.textMuted.color
        pathLabel.lineBreakMode = .byTruncatingMiddle
        pathLabel.isSelectable = true
        pathLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        pathLabel.setAccessibilityLabel("Path")
        let footer = NSStackView(views: [copyButton, done])
        footer.alignment = .centerY
        footer.spacing = 8

        [header, tabs, body, pathLabel, footer].forEach {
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
            header.topAnchor.constraint(equalTo: root.topAnchor, constant: 18),
            header.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            header.trailingAnchor.constraint(lessThanOrEqualTo: root.trailingAnchor, constant: -20),
            icon.widthAnchor.constraint(equalToConstant: 32),
            icon.heightAnchor.constraint(equalToConstant: 32),
            tabs.leadingAnchor.constraint(equalTo: header.leadingAnchor),
            tabs.topAnchor.constraint(equalTo: header.bottomAnchor, constant: 14),
            body.topAnchor.constraint(equalTo: tabs.bottomAnchor, constant: 7),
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
                    Text(model.content.placeholder).foregroundStyle(PaletteRole.textMuted.swiftUI)
                        .padding(.vertical, 14)
                }
                ForEach(model.content.sections, id: \.title) { section in
                    card(section.title) {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 280), spacing: 20, alignment: .topLeading)],
                                  alignment: .leading, spacing: 8) {
                            ForEach(section.rows, id: \.label) { row in
                                HStack(alignment: .firstTextBaseline, spacing: 12) {
                                    Text(row.label).foregroundStyle(PaletteRole.textMuted.swiftUI)
                                        .frame(width: 106, alignment: .leading)
                                    Text(row.value)
                                        .fontWeight(row.highlight ? .semibold : .regular)
                                        .foregroundStyle(row.highlight ? PaletteRole.accent.swiftUI
                                                         : PaletteRole.text.swiftUI)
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
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                        .frame(width: 44, alignment: .leading)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(track.title).fontWeight(track.selected ? .semibold : .regular)
                        if !track.detail.isEmpty {
                            Text(track.detail).font(.caption)
                                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                        }
                    }
                    Spacer(minLength: 8)
                    if let badge = track.badge {
                        Text(badge).font(.caption2.weight(.semibold))
                            .foregroundStyle(PaletteRole.accent.swiftUI)
                            .padding(.horizontal, 6).padding(.vertical, 2)
                            .overlay {
                                RoundedRectangle(cornerRadius: 4).strokeBorder(PaletteRole.accent.swiftUI)
                            }
                    }
                }
                .accessibilityElement(children: .combine)
                .accessibilityAddTraits(track.selected ? .isSelected : [])
            }
        }
    }

    private func card<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 9) {
            Text(title).font(.subheadline.weight(.semibold))
                .foregroundStyle(PaletteRole.accent.swiftUI)
                .accessibilityAddTraits(.isHeader)
            content().font(.callout).foregroundStyle(PaletteRole.text.swiftUI)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(14)
        .background(PaletteRole.surface.swiftUI, in: RoundedRectangle(cornerRadius: 8))
        .overlay {
            RoundedRectangle(cornerRadius: 8).strokeBorder(PaletteRole.borderSubtle.swiftUI)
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
