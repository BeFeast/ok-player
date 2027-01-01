import AppKit

/// The audio layout in the player window. The queue reuses the standard
/// Up Next panel and takes the artwork's space when expanded.
final class MusicView: NSView {
    static let defaultSize = CGSize(width: 366, height: 560)
    static let minimumSize = CGSize(width: 320, height: 494)

    let artwork = MusicArtworkView()
    let queueHost = NSView()
    let lyricsHost = NSView()
    let play = TransportOverlay.iconButton("play.circle.fill", "Play")
    let previous = TransportOverlay.iconButton("backward.end.fill", "Previous Item")
    let next = TransportOverlay.iconButton("forward.end.fill", "Next Item")
    let queue = TransportOverlay.iconButton("list.bullet.rectangle", "Chapters & Up Next")
    let lyrics = TransportOverlay.iconButton("quote.bubble", "Lyrics")
    let karaoke = TransportOverlay.iconButton("music.mic", "Karaoke")
    /// Karaoke job status under the metadata; owned by `KaraokeController`.
    var karaokeStrip: KaraokeStripView? {
        didSet {
            oldValue?.removeFromSuperview()
            if let karaokeStrip { addSubview(karaokeStrip) }
            needsLayout = true
        }
    }
    let more = TransportOverlay.iconButton("ellipsis", "More commands")
    let mute = TransportOverlay.iconButton("speaker.wave.2.fill", "Mute")
    let seek = ScrubberView()
    let volume = VolumeSliderView()
    let switchToVideo = NSButton(title: "Switch to Video", target: nil, action: nil)
    let title = NSTextField(labelWithString: "")
    let detail = NSTextField(labelWithString: "")

    private let material = NSVisualEffectView()
    private let backdrop = MusicBackdrop()
    private let header = MusicTitleBar()
    private let controls = MusicControlsPlane()
    private let elapsed = NSTextField(labelWithString: "00:00")
    private let remaining = NSTextField(labelWithString: "--:--")

    var reduceTransparency = false {
        didSet {
            material.isHidden = reduceTransparency
            backdrop.isHidden = reduceTransparency || panelExpanded
            needsDisplay = true
        }
    }
    var queueShown = false {
        didSet {
            guard oldValue != queueShown else { return }
            if queueShown && lyricsShown { lyricsShown = false }
            queueHost.isHidden = !queueShown
            needsLayout = true
            queue.state = queueShown ? .on : .off
            queue.contentTintColor = queueShown ? .controlAccentColor : .labelColor
            queue.toolTip = queueShown ? "Hide Chapters & Up Next" : "Chapters & Up Next"
            queue.setAccessibilityLabel(queue.toolTip)
        }
    }
    var lyricsShown = false {
        didSet {
            guard oldValue != lyricsShown else { return }
            if lyricsShown && queueShown { queueShown = false }
            lyricsHost.isHidden = !lyricsShown
            needsLayout = true
            lyrics.state = lyricsShown ? .on : .off
            lyrics.contentTintColor = lyricsShown ? .controlAccentColor : .labelColor
            lyrics.toolTip = lyricsShown ? "Hide Lyrics" : "Lyrics"
            lyrics.setAccessibilityLabel(lyrics.toolTip)
        }
    }
    var panelExpanded: Bool { queueShown || lyricsShown }
    var controlsShown: Bool { !controls.isHidden }

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    init() {
        super.init(frame: .zero)
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Compact Music")

        material.material = .windowBackground
        material.blendingMode = .behindWindow
        material.state = .followsWindowActiveState
        ([material, backdrop, header, artwork, title, detail, controls, queueHost, lyricsHost] as [NSView]).forEach(addSubview)
        artwork.onArtworkChanged = { [weak self] image in self?.backdrop.show(image) }
        ([play, previous, next, queue, lyrics, karaoke, more, mute, seek, elapsed, remaining, volume, switchToVideo] as [NSView])
            .forEach(controls.addSubview)
        queueHost.isHidden = true
        lyricsHost.isHidden = true
        queue.setButtonType(.onOff)
        lyrics.setButtonType(.onOff)
        play.image = play.image?.withSymbolConfiguration(.init(pointSize: 34, weight: .medium))
        header.label.stringValue = "Music"
        karaoke.setButtonType(.onOff)
        for button in [play, previous, next, queue, lyrics, karaoke, more, mute] {
            button.contentTintColor = .labelColor
            button.refusesFirstResponder = false
        }
        switchToVideo.controlSize = .small
        seek.onThemedSurface = true
        volume.onThemedSurface = true
        detail.font = .systemFont(ofSize: 13)
        detail.textColor = .secondaryLabelColor
        for label in [elapsed, remaining] {
            label.font = .monospacedDigitSystemFont(ofSize: 11, weight: .regular)
            label.textColor = .secondaryLabelColor
        }
        remaining.alignment = .right
        for label in [title, detail, header.label] { label.lineBreakMode = .byTruncatingTail }
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.windowBackgroundColor.setFill()
        bounds.fill()
    }

    override func layout() {
        super.layout()
        let inset: CGFloat = 20
        let width = bounds.width - 2 * inset
        material.frame = bounds
        backdrop.frame = bounds
        backdrop.isHidden = reduceTransparency || panelExpanded
        header.frame = NSRect(x: 0, y: 0, width: bounds.width, height: 36)
        header.label.frame = NSRect(x: 82, y: 8, width: max(0, bounds.width - 164), height: 17)

        let stripExtra: CGFloat = karaokeStrip.map { $0.isHidden ? 0 : $0.preferredHeight + 6 } ?? 0
        // Reserve the same space when transport controls temporarily hide. A track
        // without embedded art gets a small glyph and a centered metadata group.
        let available = max(80, bounds.height - 236 - stripExtra)
        let side = panelExpanded ? 64 : min(width, available, artwork.hasImage ? width : 144)
        let top = panelExpanded ? 42 : 42 + floor((available - side) / 2)
        artwork.frame = NSRect(x: panelExpanded ? inset : bounds.midX - side / 2,
                               y: top, width: side, height: side)
        let titleX = panelExpanded ? artwork.frame.maxX + 12 : inset
        let titleTop = panelExpanded ? artwork.frame.minY + 9 : artwork.frame.maxY + 12
        let titleSize: CGFloat = panelExpanded ? 15 : 20
        if title.font?.pointSize != titleSize { title.font = .systemFont(ofSize: titleSize, weight: .semibold) }
        title.alignment = panelExpanded || artwork.hasImage ? .left : .center
        detail.alignment = title.alignment
        title.frame = NSRect(x: titleX, y: titleTop, width: bounds.width - inset - titleX, height: 25)
        detail.frame = NSRect(x: titleX, y: titleTop + 26, width: title.frame.width, height: 17)

        var metadataEnd = max(detail.frame.maxY, artwork.frame.maxY)
        if let karaokeStrip, !karaokeStrip.isHidden {
            karaokeStrip.frame = NSRect(x: inset, y: metadataEnd + 6, width: width, height: karaokeStrip.preferredHeight)
            metadataEnd = karaokeStrip.frame.maxY
        }
        controls.frame = NSRect(x: inset, y: metadataEnd + 6, width: width, height: 111)
        seek.frame = NSRect(x: 0, y: 0, width: width, height: 22)
        elapsed.frame = NSRect(x: 0, y: 19, width: 72, height: 16)
        remaining.frame = NSRect(x: width - 72, y: 19, width: 72, height: 16)
        play.frame = NSRect(x: width / 2 - 22, y: 31, width: 44, height: 44)
        previous.frame = NSRect(x: play.frame.minX - 44, y: 37, width: 34, height: 32)
        next.frame = NSRect(x: play.frame.maxX + 10, y: 37, width: 34, height: 32)
        queue.frame = NSRect(x: 0, y: 37, width: 32, height: 32)
        karaoke.frame = NSRect(x: 34, y: 37, width: 32, height: 32)
        lyrics.frame = NSRect(x: width - 66, y: 37, width: 32, height: 32)
        more.frame = NSRect(x: width - 32, y: 37, width: 32, height: 32)
        mute.frame = NSRect(x: 0, y: 80, width: 28, height: 26)
        volume.frame = NSRect(x: 30, y: 80, width: switchToVideo.isHidden ? width - 30 : width - 155, height: 26)
        switchToVideo.frame = NSRect(x: width - 120, y: 81, width: 120, height: 24)

        let panelTop = controls.frame.maxY + 8
        let panelFrame = NSRect(x: 10, y: panelTop, width: bounds.width - 20,
                                height: max(0, bounds.height - panelTop - 12))
        queueHost.frame = panelFrame
        lyricsHost.frame = panelFrame
    }

    func show(title name: String, detail subtitle: String, hasVideo: Bool) {
        if title.stringValue != name {
            title.stringValue = name
            title.toolTip = name
        }
        if detail.stringValue != subtitle {
            detail.stringValue = subtitle
            detail.toolTip = subtitle
        }
        if switchToVideo.isHidden == hasVideo {
            switchToVideo.isHidden = !hasVideo
            needsLayout = true
        }
    }

    func showTransport(_ transport: TransportView, playing: Bool, canNext: Bool, canPrevious: Bool) {
        elapsed.stringValue = transport.elapsed
        remaining.stringValue = transport.remaining
        seek.isEnabled = transport.seekable
        seek.progress = transport.progress
        seek.buffered = transport.buffered
        seek.ticks = transport.chapterTicks
        seek.showAccessibilityPosition(transport)
        volume.volume = transport.volume
        volume.setAccessibilityValue(transport.volume.readout)
        previous.isEnabled = canPrevious
        next.isEnabled = canNext
        setSymbol(play, playing ? "pause.circle.fill" : "play.circle.fill", playing ? "Pause" : "Play")
        setSymbol(mute, transport.volume.muted ? "speaker.slash.fill" : "speaker.wave.2.fill",
                  transport.volume.muted ? "Unmute" : "Mute")
    }

    func showControls(_ shown: Bool) {
        if !shown, let responder = window?.firstResponder as? NSView, responder.isDescendant(of: controls) {
            window?.makeFirstResponder(self)
        }
        seek.allowsFocus = shown
        controls.isHidden = !shown
    }

    func pointerOverControls(_ location: NSPoint) -> Bool {
        controlsShown && controls.bounds.contains(controls.convert(location, from: nil))
    }

    private func setSymbol(_ button: NSButton, _ symbol: String, _ label: String) {
        guard button.toolTip != label else { return }
        button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: label)?
            .withSymbolConfiguration(.init(pointSize: button === play ? 34 : 14, weight: .medium))
        button.toolTip = label
        button.setAccessibilityLabel(label)
    }
}

private class MusicControlsPlane: NSView {
    override var isFlipped: Bool { true }
}

private final class MusicTitleBar: MusicControlsPlane {
    let label = NSTextField(labelWithString: "")

    override init(frame: NSRect) {
        super.init(frame: frame)
        label.font = .systemFont(ofSize: 12, weight: .medium)
        label.textColor = .secondaryLabelColor
        label.alignment = .center
        addSubview(label)
    }

    convenience init() { self.init(frame: .zero) }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func mouseDown(with event: NSEvent) { window?.performDrag(with: event) }
}
