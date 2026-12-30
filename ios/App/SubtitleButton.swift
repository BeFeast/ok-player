import UIKit

/// Every subtitle track of the film, at the top of the player. AVKit has no place for a button of an app
/// and does not tell when its own are shown, so this one comes with a touch and goes after a while.
final class SubtitleButton: UIButton, UIGestureRecognizerDelegate {
    private static let stays: TimeInterval = 5

    private let choose: (TVSubtitleChoice) -> Void
    private var rows: TVCaptionRows?
    private var leaves: Timer?
    private var isOpen = false

    init(over player: UIView, choose: @escaping (TVSubtitleChoice) -> Void) {
        self.choose = choose
        super.init(frame: .zero)
        var look = UIButton.Configuration.filled()
        look.baseBackgroundColor = UIColor.black.withAlphaComponent(0.55)
        look.baseForegroundColor = .white
        look.cornerStyle = .capsule
        configuration = look
        showsMenuAsPrimaryAction = true
        accessibilityLabel = "Subtitles"
        accessibilityIdentifier = "player-subtitles"
        translatesAutoresizingMaskIntoConstraints = false
        player.addSubview(self)
        NSLayoutConstraint.activate([
            topAnchor.constraint(equalTo: player.safeAreaLayoutGuide.topAnchor, constant: 8),
            centerXAnchor.constraint(equalTo: player.centerXAnchor),
            widthAnchor.constraint(equalToConstant: 48),
            heightAnchor.constraint(equalToConstant: 44),
        ])
        let touch = UITapGestureRecognizer(target: self, action: #selector(touched))
        touch.cancelsTouchesInView = false
        touch.delegate = self
        player.addGestureRecognizer(touch)
        come()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("made in code only") }

    func show(_ rows: TVCaptionRows) {
        guard rows != self.rows else { return }
        self.rows = rows
        configuration?.image = UIImage(systemName: rows.chosen == nil ? "captions.bubble" : "captions.bubble.fill")
        accessibilityValue = rows.chosen ?? "Off"
        let off = UIAction(title: "Off", state: rows.chosen == nil ? .on : .off) { [weak self] _ in self?.choose(.off) }
        let tracks = rows.names.map { name in
            let isOn = name == rows.chosen
            return UIAction(title: name, subtitle: isOn ? rows.trouble : nil, state: isOn ? .on : .off) { [weak self] _ in
                self?.choose(.track(name))
            }
        }
        var parts: [UIMenuElement] = [UIMenu(options: [.displayInline, .singleSelection], children: [off] + tracks)]
        if let remark = rows.remark {
            parts.append(UIMenu(options: .displayInline, children: [UIAction(title: remark, attributes: .disabled) { _ in }]))
        }
        menu = UIMenu(title: "Subtitles", children: parts)
    }

    // MARK: Coming and going

    @objc private func touched() { come() }

    private func come() {
        superview?.bringSubviewToFront(self)
        UIView.animate(withDuration: 0.2) { self.alpha = 1 }
        leaves?.invalidate()
        leaves = .scheduledTimer(withTimeInterval: Self.stays, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.leave() }
        }
    }

    private func leave() {
        // VoiceOver finds only what is there.
        guard !isOpen, !UIAccessibility.isVoiceOverRunning else { return }
        UIView.animate(withDuration: 0.3) { self.alpha = 0 }
    }

    override func contextMenuInteraction(_ interaction: UIContextMenuInteraction, willDisplayMenuFor configuration: UIContextMenuConfiguration,
                                         animator: UIContextMenuInteractionAnimating?) {
        super.contextMenuInteraction(interaction, willDisplayMenuFor: configuration, animator: animator)
        isOpen = true
    }

    override func contextMenuInteraction(_ interaction: UIContextMenuInteraction, willEndFor configuration: UIContextMenuConfiguration,
                                         animator: UIContextMenuInteractionAnimating?) {
        super.contextMenuInteraction(interaction, willEndFor: configuration, animator: animator)
        isOpen = false
        come()
    }

    /// The touch belongs to the player as well.
    func gestureRecognizer(_ gesture: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
}
