import AppKit
import SwiftUI

enum MediaInformationTab: Int, CaseIterable {
    case summary, streams, statistics

    var title: String {
        switch self {
        case .summary: "Summary"
        case .streams: "Streams"
        case .statistics: "Statistics"
        }
    }
}

struct MediaInformationPresentation: Equatable {
    let generation: UInt64
    let status: Status
    let information: MediaInformation?
}

@MainActor
final class MediaInformationPanel: NSPanel, NSWindowDelegate {
    let tabs = NSSegmentedControl(labels: MediaInformationTab.allCases.map(\.title), trackingMode: .selectOne,
                                  target: nil, action: nil)
    let copyButton = NSButton(title: "Copy All", target: nil, action: nil)
    private let sourceLabel = NSTextField(labelWithString: "")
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
        let sections: [MediaInformation.Section]
        switch model.tab {
        case .summary: sections = info?.summary ?? []
        case .streams: sections = info?.streams ?? []
        case .statistics: sections = info?.statistics ?? []
        }
        let tracks = model.tab == .streams ? info?.tracks ?? [] : []
        let placeholder: String
        switch presentation?.status {
        case .opening: placeholder = "Loading media information…"
        case nil, .idle: placeholder = "Open media to view its information."
        default: placeholder = "No \(model.tab.title.lowercased()) available."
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

        tabs.selectedSegment = MediaInformationTab.summary.rawValue
        tabs.segmentStyle = .rounded
        tabs.target = self
        tabs.action = #selector(changeTab)
        tabs.setAccessibilityLabel("Media information tabs")

        let body = NSHostingView(rootView: MediaInformationBody(model: model))
        body.sizingOptions = []
        let done = NSButton(title: "Done", target: self, action: #selector(performClose(_:)))
        done.bezelStyle = .rounded
        done.keyEquivalent = "\u{1b}"
        let footer = NSStackView(views: [copyButton, done])
        footer.alignment = .centerY
        footer.spacing = 8

        [header, tabs, body, footer].forEach {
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
        ])
    }
}

private struct MediaInformationContent: Equatable {
    var generation: UInt64?
    var sections: [MediaInformation.Section] = []
    var tracks: [MediaInformation.Stream] = []
    var placeholder = "Open media to view its information."
}

private final class MediaInformationModel: ObservableObject {
    @Published var tab = MediaInformationTab.summary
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
                                    Text(row.value).frame(maxWidth: .infinity, alignment: .leading)
                                }
                                .accessibilityElement(children: .combine)
                            }
                        }
                    }
                }
                trackCard(.audio, name: "Audio Tracks")
                trackCard(.subtitle, name: "Subtitle Tracks")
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

    @ViewBuilder private func trackCard(_ kind: TrackKind, name: String) -> some View {
        let tracks = model.content.tracks.filter { $0.kind == kind }
        if !tracks.isEmpty {
            card(name) {
                ForEach(tracks, id: \.id) { track in
                    HStack(alignment: .firstTextBaseline, spacing: 14) {
                        Text("#\(track.id)").monospacedDigit()
                            .foregroundStyle(PaletteRole.textMuted.swiftUI)
                            .frame(width: 35, alignment: .leading)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(track.title).fontWeight(track.selected ? .semibold : .regular)
                            if !track.detail.isEmpty {
                                Text(track.detail).font(.caption)
                                    .foregroundStyle(PaletteRole.textMuted.swiftUI)
                            }
                        }
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityAddTraits(track.selected ? .isSelected : [])
                }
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
                guard case .mediaInformation(let generation, let status, let information)? =
                        self?.client?.query(.mediaInformation) else { return nil }
                return MediaInformationPresentation(generation: generation, status: status, information: information)
            }
        }
        mediaInformationPanel?.present()
    }
}
