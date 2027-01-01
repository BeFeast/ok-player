import UIKit

/// Every subtitle track of the film, at the top of the player. AVKit has no place for a button of an app,
/// so this one stands between its own and comes and goes with them.
final class SubtitleButton: UIButton {
    /// It shows itself at the start of a film, before anybody has touched the screen.
    private static let greeting: TimeInterval = 5

    private let choose: (TVSubtitleChoice) -> Void
    private var rows: TVCaptionRows?
    private let made = Date()
    private var isShown = true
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
        // On its side an iPhone has no safe area at the top.
        let top = topAnchor.constraint(equalTo: player.safeAreaLayoutGuide.topAnchor)
        top.priority = .defaultHigh
        NSLayoutConstraint.activate([
            top,
            topAnchor.constraint(greaterThanOrEqualTo: player.topAnchor, constant: 12),
            centerXAnchor.constraint(equalTo: player.centerXAnchor),
            widthAnchor.constraint(equalToConstant: 48),
            heightAnchor.constraint(equalToConstant: 44),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("made in code only") }

    func show(_ rows: TVCaptionRows) {
        guard rows != self.rows else { return }
        self.rows = rows
        configuration?.image = UIImage(systemName: rows.chosen == nil ? "text.bubble" : "text.bubble.fill")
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

    /// `controlsShown`: AVKit shows its buttons. VoiceOver and Switch Control find only what is there, so it stays then.
    func follow(controlsShown: Bool) {
        let shows = controlsShown || isOpen || UIAccessibility.isVoiceOverRunning || UIAccessibility.isSwitchControlRunning
            || -made.timeIntervalSinceNow < Self.greeting
        guard shows != isShown else { return }
        isShown = shows
        if shows { superview?.bringSubviewToFront(self) }
        UIView.animate(withDuration: 0.2) { self.alpha = shows ? 1 : 0 }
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
    }
}
