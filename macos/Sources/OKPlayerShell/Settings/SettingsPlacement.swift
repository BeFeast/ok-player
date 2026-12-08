import CoreGraphics

/// Where Settings (and About, its last page) opens (#1011): on the screen the
/// player window is on. A frame saved on another display, or one that no
/// longer reaches any display, would show the window where the user is not
/// looking, so the first Settings or About seemed to do nothing.
enum SettingsPlacement {
    /// The frame to move a Settings window at `frame` to, so it opens on the
    /// player's screen with visible frame `anchor`; nil keeps `frame`, which
    /// already lies mostly on that screen.
    static func frame(for frame: CGRect, on anchor: CGRect) -> CGRect? {
        guard !anchor.isEmpty, !frame.isEmpty else { return nil }
        let shared = frame.intersection(anchor)
        if !shared.isNull, shared.width * shared.height * 2 >= frame.width * frame.height { return nil }
        let size = CGSize(width: min(frame.width, anchor.width), height: min(frame.height, anchor.height))
        return CGRect(x: (anchor.midX - size.width / 2).rounded(), y: (anchor.midY - size.height / 2).rounded(),
                      width: size.width, height: size.height)
    }
}
