import AppKit

// The player window's decisions as plain values, so XCTest can check them
// without a window: which key or click asks for fullscreen, what size a resize
// settles on, and what the chrome shows. `PlayerWindowController` applies them
// to AppKit. The fit an open is owed is the session's (`initial_window_fit`).

/// A window operation a key or a click asks for.
enum WindowCommand: Equatable {
    case toggleFullscreen
    /// Leave fullscreen; nothing when the window is not fullscreen.
    case exitFullscreen

    /// Whether the command toggles native fullscreen on a window that is
    /// (`isFullscreen`) or is not fullscreen now.
    func togglesFullscreen(isFullscreen: Bool) -> Bool {
        switch self {
        case .toggleFullscreen: return true
        case .exitFullscreen: return isFullscreen
        }
    }
}

/// The keys the player window handles itself: F toggles fullscreen, Escape
/// leaves it, and Control-Command-F is the system's Enter/Exit Full Screen
/// equivalent (`toggleFullScreen:`).
enum WindowKeys {
    static let escapeKeyCode: UInt16 = 53
    private static let chordModifiers: NSEvent.ModifierFlags = [.command, .control, .option, .shift]

    /// The command for a key press the window received, if it has one.
    static func command(forKey characters: String?, keyCode: UInt16, modifiers: NSEvent.ModifierFlags,
                        isRepeat: Bool, isFullscreen: Bool) -> WindowCommand? {
        guard !isRepeat, modifiers.intersection(chordModifiers).isEmpty else { return nil }
        if keyCode == escapeKeyCode { return isFullscreen ? .exitFullscreen : nil }
        return characters?.lowercased() == "f" ? .toggleFullscreen : nil
    }

    /// The command for a key equivalent (a chord with Command), if it has one.
    static func command(forKeyEquivalent characters: String?, modifiers: NSEvent.ModifierFlags) -> WindowCommand? {
        guard modifiers.intersection(chordModifiers) == [.command, .control],
              characters?.lowercased() == "f" else { return nil }
        return .toggleFullscreen
    }
}

/// The aspect a resize keeps while video shows: the video area's, which is the
/// window content less the room the window's own controls take (`chrome`), not
/// the whole content's. AppKit's `contentAspectRatio` can only lock the whole
/// content, so the window applies this from `windowWillResize(_:to:)`.
enum VideoAreaAspect {
    /// The aspect to keep for `video`: its display size. Nil leaves resizing
    /// free (no video, an audio file, nothing open).
    static func lock(for video: VideoGeometry?) -> CGSize? {
        guard let video, video.width > 0, video.height > 0 else { return nil }
        return CGSize(width: CGFloat(video.width), height: CGFloat(video.height))
    }

    /// The content size a resize from `current` towards `proposed` settles on, so
    /// the video area (content less `chrome`) has the aspect of `video`. The
    /// dimension the user changed more leads and the other follows; neither
    /// goes below `minimum`. Sizes are window content sizes in points.
    static func constrain(proposed: CGSize, current: CGSize, video: CGSize, chrome: CGSize,
                          minimum: CGSize, maximum: CGSize? = nil) -> CGSize {
        guard video.width > 0, video.height > 0 else { return proposed }
        let aspect = video.width / video.height
        func height(forWidth width: CGFloat) -> CGFloat { max(1, width - chrome.width) / aspect + chrome.height }
        func width(forHeight height: CGFloat) -> CGFloat { max(1, height - chrome.height) * aspect + chrome.width }
        var size = abs(proposed.width - current.width) >= abs(proposed.height - current.height)
            ? CGSize(width: proposed.width, height: height(forWidth: proposed.width))
            : CGSize(width: width(forHeight: proposed.height), height: proposed.height)
        if size.width < minimum.width { size = CGSize(width: minimum.width, height: height(forWidth: minimum.width)) }
        if size.height < minimum.height {
            size = CGSize(width: width(forHeight: minimum.height), height: minimum.height)
        }
        if let maximum {
            let availableWidth = min(size.width, maximum.width)
            let availableHeight = min(size.height, maximum.height)
            let scaledWidth = min(availableWidth, width(forHeight: availableHeight))
            let scaledHeight = height(forWidth: scaledWidth)
            // A narrow portrait can reach the display's edge before there is
            // room for the controls. Leave room for AppKit and let mpv pillarbox.
            size = CGSize(width: min(maximum.width, max(minimum.width, scaledWidth)),
                          height: min(maximum.height, max(minimum.height, scaledHeight)))
        }
        return CGSize(width: size.width.rounded(), height: size.height.rounded())
    }
}

/// What the window chrome shows. The traffic lights and the title strip hide and
/// show with the OSC; in fullscreen the system owns the title bar, so the lights
/// stay as it shows them and the strip stays hidden.
struct WindowChromeState: Equatable {
    var oscVisible = true
    var fullscreen = false
    var hasMedia = false

    var trafficLightsVisible: Bool { !hasMedia || oscVisible || fullscreen }
    var titleChromeVisible: Bool { (!hasMedia || oscVisible) && !fullscreen }
}

extension CGRect {
    /// Keep the entire frame on the active work area, including the title controls.
    func fitted(inside area: CGRect) -> CGRect {
        let width = min(self.width, area.width)
        let height = min(self.height, area.height)
        return CGRect(x: min(max(minX, area.minX), area.maxX - width),
                      y: min(max(minY, area.minY), area.maxY - height),
                      width: width, height: height)
    }
}

/// Persist only the normal player rectangle in AppKit points. Screen layout
/// and window limits may change between runs.
enum PlayerWindowFrame {
    static let key = "playerWindowFrame"
    private static let savedAfterResizeFix = "playerWindowFrameV2"

    /// Old releases saved the small startup rectangle even without a drag.
    /// Once the new version saves a frame, even an exact 960 x 580 is a choice.
    static func launch(saved: CGRect?, defaults: UserDefaults, areas: [CGRect], fallback: CGRect) -> CGRect {
        let old = CGSize(width: 960, height: 580)
        if let saved, saved.size != old || defaults.bool(forKey: savedAfterResizeFix) { return saved }
        let center = CGPoint(x: saved?.midX ?? fallback.midX, y: saved?.midY ?? fallback.midY)
        let area = areas.first { $0.contains(center) } ?? fallback
        let width = min(1280, max(old.width, (area.width * 0.9).rounded()))
        let height = min(800, max(old.height, (area.height * 0.9).rounded()))
        return CGRect(x: (center.x - width / 2).rounded(), y: (center.y - height / 2).rounded(),
                      width: width, height: height).fitted(inside: area)
    }

    static func save(_ frame: CGRect, to defaults: UserDefaults) {
        guard !frame.isEmpty, let data = try? JSONEncoder().encode(frame) else { return }
        defaults.set(data, forKey: key)
        defaults.set(true, forKey: savedAfterResizeFix)
    }

    static func restore(from defaults: UserDefaults, minimum: CGSize, maximum: CGSize,
                        areas: [CGRect], fallback: CGRect) -> CGRect? {
        guard let data = defaults.data(forKey: key),
              var frame = try? JSONDecoder().decode(CGRect.self, from: data),
              frame.size.width > 0, frame.size.height > 0, frame.maxX.isFinite, frame.maxY.isFinite else { return nil }
        let screen = areas.first { $0.contains(CGPoint(x: frame.midX, y: frame.midY)) }
        let area = screen ?? fallback
        frame.size.width = min(max(frame.width, minimum.width), maximum.width)
        frame.size.height = min(max(frame.height, minimum.height), maximum.height)
        if screen == nil {
            frame.origin = CGPoint(x: (area.midX - frame.width / 2).rounded(),
                                   y: (area.midY - frame.height / 2).rounded())
        }
        return frame.fitted(inside: area)
    }
}

/// The window chrome that follows the transport OSC: the traffic lights and the
/// title strip. The OSC (#879) calls it whenever its own visibility changes;
/// until something does, the chrome stays visible.
protocol WindowChromeVisibility: AnyObject {
    func oscVisibilityChanged(_ visible: Bool, animated: Bool)
}
