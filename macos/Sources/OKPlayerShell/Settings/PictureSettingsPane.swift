import AppKit

/// Projects the shared Video Settings and command registry above the Screenshots card.
final class PictureSettingsPane: NSView {
    let hardwareSwitch = NSSwitch()
    let decoderLabel = NSTextField(wrappingLabelWithString: "")
    let hdrLabel = NSTextField(wrappingLabelWithString: "")
    let geometryButton = NSButton(title: "Geometry…", target: nil, action: nil)
    let problemLabel = NSTextField(wrappingLabelWithString: "")
    private(set) var adjustmentRows: [PictureAdjustment: PictureAdjustmentRow] = [:]

    var onEdit: ((VideoSettingsEdit) -> Void)?
    var geometryCommands: () -> [RegistryCommand] = { [] }
    var onGeometryCommand: ((String) -> Void)?

    init() {
        super.init(frame: .zero)
        build()
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ view: VideoSettingsView?, problem: String?) {
        hardwareSwitch.state = view?.hardwareDecodeEnabled == true ? .on : .off
        hardwareSwitch.isEnabled = view?.hardwareDecodeEditable == true
        hardwareSwitch.toolTip = hardwareSwitch.isEnabled ? nil : "The decoder is set by engine configuration."
        decoderLabel.stringValue = view.map {
            "Requested: \($0.requestedDecoder) · Effective: \($0.effectiveDecoderLabel)"
        } ?? "Decoder information unavailable"
        hdrLabel.stringValue = view.map {
            let source = $0.hasVideo ? ($0.sourceDynamicRange ?? "Unknown") : "No video"
            return "\($0.hdrHandling) · Source: \(source)\n\($0.hdrDetail)"
        } ?? "HDR information unavailable"
        geometryButton.isEnabled = view?.hasVideo == true
        for (adjustment, row) in adjustmentRows {
            row.show(value: view?.adjustments[adjustment], minimum: view?.adjustmentMinimum,
                     maximum: view?.adjustmentMaximum)
        }
        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
    }

    func makeGeometryMenu() -> NSMenu {
        let menu = NSMenu(title: "Video Geometry")
        menu.autoenablesItems = false
        for command in geometryCommands() where command.available {
            let item = NSMenuItem(title: command.label, action: #selector(selectGeometry(_:)), keyEquivalent: "")
            item.target = self
            item.representedObject = command.id
            item.state = command.checked ? .on : .off
            item.isEnabled = command.enabled
            menu.addItem(item)
        }
        return menu
    }

    @objc private func hardwareChanged() {
        onEdit?(.setHardwareDecode(enabled: hardwareSwitch.state == .on))
    }

    @objc private func showGeometry() {
        let menu = makeGeometryMenu()
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: geometryButton.bounds.height), in: geometryButton)
    }

    @objc private func selectGeometry(_ sender: NSMenuItem) {
        guard let id = sender.representedObject as? String else { return }
        onGeometryCommand?(id)
    }

    private func build() {
        let panel = PalettePanel(radius: 8)
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        hardwareSwitch.target = self
        hardwareSwitch.action = #selector(hardwareChanged)
        hardwareSwitch.setAccessibilityLabel("Hardware decode")
        geometryButton.target = self
        geometryButton.action = #selector(showGeometry)
        geometryButton.bezelStyle = .rounded
        geometryButton.setAccessibilityLabel("Video geometry commands")

        for label in [decoderLabel, hdrLabel, problemLabel] {
            label.font = .systemFont(ofSize: 12)
            label.textColor = PaletteRole.textMuted.color
        }
        decoderLabel.setAccessibilityLabel("Requested and effective decoder")
        hdrLabel.setAccessibilityLabel("HDR handling and source")
        problemLabel.textColor = PaletteRole.danger.color

        let title = pictureLabel("Video", muted: true, weight: .semibold)
        let hardware = NSStackView(views: [pictureColumn([pictureLabel("Hardware decode"), decoderLabel]),
                                          hardwareSwitch])
        hardware.alignment = .centerY
        hardware.distribution = .equalSpacing
        hardwareSwitch.setContentCompressionResistancePriority(.required, for: .horizontal)
        let hdr = pictureColumn([pictureLabel("HDR handling"), hdrLabel])
        var rows: [NSView] = [title, hardware, hdr]
        for adjustment in PictureAdjustment.allCases {
            let row = PictureAdjustmentRow(adjustment)
            row.onEdit = { [weak self] value in
                self?.onEdit?(.setPictureAdjustment(adjustment: adjustment, value: value))
            }
            adjustmentRows[adjustment] = row
            rows.append(row)
        }
        rows.append(contentsOf: [pictureColumn([geometryButton]), problemLabel])
        let stack = pictureColumn(rows)
        stack.spacing = 12
        stack.edgeInsets = NSEdgeInsets(top: 14, left: 17, bottom: 17, right: 17)
        stack.translatesAutoresizingMaskIntoConstraints = false
        panel.addSubview(stack)

        NSLayoutConstraint.activate([
            panel.leadingAnchor.constraint(equalTo: leadingAnchor),
            panel.trailingAnchor.constraint(equalTo: trailingAnchor),
            panel.topAnchor.constraint(equalTo: topAnchor),
            panel.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: panel.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: panel.trailingAnchor),
            stack.topAnchor.constraint(equalTo: panel.topAnchor),
            stack.bottomAnchor.constraint(equalTo: panel.bottomAnchor),
        ])
        for row in rows {
            row.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -34).isActive = true
        }
    }
}

final class PictureAdjustmentRow: NSStackView {
    let slider = NSSlider(value: 0, minValue: 0, maxValue: 1, target: nil, action: nil)
    let reset = NSButton(title: "Reset", target: nil, action: nil)
    let valueLabel = NSTextField(labelWithString: "")
    var onEdit: ((Double) -> Void)?

    init(_ adjustment: PictureAdjustment) {
        super.init(frame: .zero)
        orientation = .vertical
        alignment = .leading
        spacing = 2
        slider.target = self
        slider.action = #selector(pictureSliderChanged)
        slider.isContinuous = false
        slider.setAccessibilityLabel(adjustment.label)
        reset.target = self
        reset.action = #selector(resetValue)
        reset.bezelStyle = .rounded
        reset.setAccessibilityLabel("Reset \(adjustment.rawValue)")
        valueLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .regular)
        valueLabel.textColor = PaletteRole.textMuted.color
        valueLabel.alignment = .right
        let heading = NSStackView(views: [pictureLabel(adjustment.label), NSView(), valueLabel, reset])
        heading.alignment = .centerY
        addArrangedSubview(heading)
        addArrangedSubview(slider)
        heading.widthAnchor.constraint(equalTo: widthAnchor).isActive = true
        slider.widthAnchor.constraint(equalTo: widthAnchor).isActive = true
    }

    required init?(coder: NSCoder) { fatalError("Use init(_:)") }

    func show(value: Double?, minimum: Double?, maximum: Double?) {
        if let minimum, let maximum {
            slider.minValue = minimum
            slider.maxValue = maximum
        }
        slider.doubleValue = value ?? 0
        slider.isEnabled = value != nil
        valueLabel.stringValue = value.map { String(format: "%+.0f", $0) } ?? "—"
        if value == 0 { valueLabel.stringValue = "0" }
        reset.isEnabled = value.map { $0 != 0 } == true
    }

    @objc private func pictureSliderChanged() { onEdit?(slider.doubleValue.rounded()) }
    @objc private func resetValue() { onEdit?(0) }
}

private func pictureColumn(_ views: [NSView]) -> NSStackView {
    let stack = NSStackView(views: views)
    stack.orientation = .vertical
    stack.alignment = .leading
    stack.spacing = 2
    return stack
}

private func pictureLabel(_ text: String, muted: Bool = false, weight: NSFont.Weight = .regular) -> NSTextField {
    let label = NSTextField(labelWithString: text)
    label.font = .systemFont(ofSize: 12, weight: weight)
    label.textColor = (muted ? PaletteRole.textMuted : .text).color
    return label
}
