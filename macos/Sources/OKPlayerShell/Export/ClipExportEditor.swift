import AppKit
import UniformTypeIdentifiers

/// A grade is opt-in. Switching to GIF leaves the MP4 choices intact.
@MainActor
final class ClipExportEditor: NSObject {
    let stack = NSStackView()
    let lookControl = NSPopUpButton(frame: .zero, pullsDown: false)
    let crop = NSButton(checkboxWithTitle: "Crop 9:16", target: nil, action: nil)
    let position = NSSlider(value: 50, minValue: 0, maxValue: 100, target: nil, action: nil)
    let assume = NSButton(checkboxWithTitle: "Assume Rec.709 for untagged 8-bit YUV", target: nil, action: nil)
    let compare = NSButton(title: "Compare at A", target: nil, action: nil)
    let image = NSImageView()
    private let cubeButton = NSButton(title: "Choose .cube…", target: nil, action: nil)
    private let cubeLabel = NSTextField(labelWithString: "No LUT selected")
    private let cropLabel = NSTextField(labelWithString: "50%")
    private let settings = NSStackView()
    private let cropRow = NSStackView()
    private let cubeRow = NSStackView()
    private let comparison = NSStackView()
    private var cubeURL: URL?
    private var displayedPath: String?
    var onChange: (() -> Void)?

    override init() {
        super.init()
        lookControl.addItems(withTitles: ["Off", "Neutral", "Warm", "Cool", "Custom LUT"])
        lookControl.setAccessibilityLabel("SDR Rec.709 look")
        lookControl.toolTip = "Off skips the look. With ffprobe, compatible HDR10 and HLG video (including Dolby Vision 8.1 and 8.4) is converted to SDR Rec.709."
        crop.toolTip = "Choose Neutral to crop without a color effect."
        compare.toolTip = "Compare the start of the clip in SDR before and after the crop and look."
        compare.bezelStyle = .rounded
        let heading = SettingsStyle.heading("SDR · HDR → SDR", size: 12)
        let top = NSStackView(views: [heading, lookControl, NSView(), crop, compare])
        top.alignment = .centerY
        top.distribution = .fill
        top.spacing = 8
        for control in [lookControl as NSControl, crop, position, assume] {
            control.target = self
            control.action = #selector(changed)
        }
        cubeButton.target = self
        cubeButton.action = #selector(chooseCube)
        cubeLabel.lineBreakMode = .byTruncatingMiddle
        cubeLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        cubeRow.addArrangedSubview(cubeLabel)
        cubeRow.addArrangedSubview(cubeButton)
        cubeRow.distribution = .fill
        cubeRow.alignment = .centerY
        assume.controlSize = .small
        assume.toolTip = "Only enable for known SDR footage. Unknown range is treated as limited. This never overrides HDR or conflicting tags."
        position.setAccessibilityLabel("Portrait crop position")
        position.isContinuous = true
        position.setContentHuggingPriority(.defaultLow, for: .horizontal)
        cropLabel.font = .monospacedDigitSystemFont(ofSize: 11, weight: .medium)
        cropLabel.alignment = .right
        cropLabel.widthAnchor.constraint(equalToConstant: 38).isActive = true
        cropRow.alignment = .centerY
        cropRow.distribution = .fill
        for view in [caption("Left / top") as NSView, position, caption("Right / bottom"), cropLabel] {
            cropRow.addArrangedSubview(view)
        }
        image.imageScaling = .scaleProportionallyUpOrDown
        image.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        image.setContentCompressionResistancePriority(.defaultLow, for: .vertical)
        image.setAccessibilityLabel("SDR before edits on the left, SDR export preview on the right")
        let labels = NSStackView(views: [caption("Before edits (SDR)"), caption("Export preview (SDR)")])
        labels.distribution = .fillEqually
        labels.spacing = 0
        for case let label as NSTextField in labels.arrangedSubviews { label.alignment = .center }
        for section in [stack, settings, comparison] {
            section.orientation = .vertical
            section.alignment = .leading
            section.spacing = 6
        }
        for row in [top, settings, comparison] { add(row, to: stack) }
        for row in [cubeRow, cropRow, assume] { add(row, to: settings) }
        add(labels, to: comparison)
        add(image, to: comparison)
        image.heightAnchor.constraint(equalTo: image.widthAnchor, multiplier: 216.0 / 768.0).isActive = true
        comparison.spacing = 3
        comparison.isHidden = true
    }

    private func caption(_ title: String) -> NSTextField {
        let label = NSTextField(labelWithString: title)
        label.font = .systemFont(ofSize: 11, weight: .medium)
        label.textColor = .secondaryLabelColor
        return label
    }

    private func add(_ row: NSView, to section: NSStackView) {
        section.addArrangedSubview(row)
        row.widthAnchor.constraint(equalTo: section.widthAnchor).isActive = true
    }

    var edits: ClipEdits? {
        let index = lookControl.indexOfSelectedItem - 1
        guard ClipLook.allCases.indices.contains(index) else { return nil }
        let look = ClipLook.allCases[index]
        return ClipEdits(look: look, cubePath: look == .custom ? cubeURL?.path : nil,
                         portraitPosition: crop.state == .on ? UInt8(clamping: position.integerValue) : nil,
                         assumeUntagged: assume.state == .on)
    }

    var ready: Bool { edits?.look != .custom || cubeURL != nil }

    func apply(enabled: Bool, rangeReady: Bool) {
        let editing = edits != nil
        lookControl.isEnabled = enabled
        settings.isHidden = !editing
        crop.isEnabled = editing && enabled
        if !editing { crop.state = .off }
        cropRow.isHidden = crop.state != .on
        position.isEnabled = enabled && editing
        cropLabel.stringValue = "\(position.integerValue)%"
        cubeRow.isHidden = edits?.look != .custom
        cubeButton.isEnabled = enabled
        assume.isEnabled = enabled
        compare.isEnabled = enabled && editing && ready && rangeReady
    }

    func showComparison(_ path: String?) {
        guard displayedPath != path else { return }
        displayedPath = path
        image.image = path.flatMap { NSImage(contentsOfFile: $0) }
        comparison.isHidden = image.image == nil
    }

    @objc private func changed() {
        onChange?()
    }

    @objc private func chooseCube() {
        guard let window = stack.window else { return }
        let panel = NSOpenPanel()
        panel.title = "Choose a 3D LUT"
        panel.message = "Select an SDR Rec.709 .cube file with a standard 0–1 domain."
        panel.allowedContentTypes = [UTType(filenameExtension: "cube") ?? .data]
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        panel.beginSheetModal(for: window) { [weak self] response in
            guard response == .OK, let self, let url = panel.url, url.isFileURL else { return }
            self.cubeURL = url
            self.cubeLabel.stringValue = url.lastPathComponent
            self.cubeLabel.toolTip = url.lastPathComponent
            self.changed()
        }
    }
}
