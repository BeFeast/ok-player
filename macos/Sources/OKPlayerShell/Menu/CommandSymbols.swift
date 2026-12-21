import AppKit

/// One set of visual cues for the menu bar, right-click menu and command search.
/// The registry still supplies the title, shortcut, availability and state.
enum CommandSymbols {
    static func image(for id: String) -> NSImage? {
        guard let name = symbols[id] else { return nil }
        return NSImage(systemSymbolName: name, accessibilityDescription: nil)
    }

    static func image(for page: CommandMenu) -> NSImage? {
        let name: String
        switch page {
        case .topLevel: return nil
        case .video: name = "rectangle.on.rectangle"
        case .playback: name = "play.circle"
        case .window: name = "macwindow"
        case .toolsAdvanced: name = "slider.horizontal.3"
        }
        return NSImage(systemSymbolName: name, accessibilityDescription: nil)
    }

    private static let symbols = [
        "open-file": "doc", "open-folder": "folder", "open-url": "link", "open-playlist": "list.bullet",
        "play-pause": "playpause.fill", "subtitles": "captions.bubble", "audio-track": "waveform",
        "chapters-up-next": "list.bullet.rectangle", "save-frame": "camera", "copy-frame": "doc.on.doc",
        "fullscreen": "arrow.up.left.and.arrow.down.right", "close-media": "xmark.circle",
        "open-settings": "gearshape", "send-feedback": "bubble.left", "media-info": "info.circle",
        "save-video": "arrow.down.circle", "export-clip": "scissors", "private-session": "eye.slash",
        "playback-speed": "speedometer", "repeat-mode": "repeat", "shuffle": "shuffle",
        "previous-item": "backward.end.fill", "next-item": "forward.end.fill",
        "go-to-time": "clock", "add-bookmark": "bookmark", "add-subtitle": "plus",
        "volume-up": "speaker.wave.3", "volume-down": "speaker.wave.1", "mute": "speaker.slash",
        "lyrics": "quote.bubble", "mini-player": "pip", "compact-music": "music.note",
        "zoom-in": "plus.magnifyingglass", "zoom-out": "minus.magnifyingglass",
        "rotate-clockwise": "rotate.right", "show-commands": "command",
    ]
}
