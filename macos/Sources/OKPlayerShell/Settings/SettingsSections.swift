import AppKit

/// Scroll within the mounted page. Editors remain live when moving between
/// sections, including an unsaved service token or a keyboard recording.
final class SettingsSections: NSPopUpButton {
    private weak var scroll: NSScrollView?
    private var targets: [NSView] = []

    init(scroll: NSScrollView) {
        self.scroll = scroll
        super.init(frame: .zero, pullsDown: true)
        bezelStyle = .rounded
        setAccessibilityLabel("Go to section")
        toolTip = "Go to section"
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError("Use init(scroll:)") }

    func show(_ sections: [(String, NSView)]) {
        removeAllItems()
        targets.removeAll()
        isHidden = sections.count < 2
        guard !isHidden else { return }
        addItem(withTitle: "Sections")
        item(at: 0)?.image = NSImage(systemSymbolName: "list.bullet", accessibilityDescription: nil)
        for (title, view) in sections {
            let item = NSMenuItem(title: title, action: #selector(jump(_:)), keyEquivalent: "")
            item.target = self
            item.tag = targets.count
            targets.append(view)
            menu?.addItem(item)
        }
    }

    @objc private func jump(_ item: NSMenuItem) {
        guard targets.indices.contains(item.tag) else { return }
        reveal(targets[item.tag])
    }

    func reveal(_ section: NSView) {
        guard let scroll, let document = scroll.documentView, section.isDescendant(of: document) else { return }
        document.layoutSubtreeIfNeeded()
        let clip = scroll.contentView
        let top = section.convert(section.bounds, to: document).minY - 8
        let end = max(0, document.bounds.height - clip.bounds.height)
        clip.scroll(to: NSPoint(x: 0, y: min(end, max(0, top))))
        scroll.reflectScrolledClipView(clip)
    }
}
