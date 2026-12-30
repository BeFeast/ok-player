import AppKit

/// The macOS menu bar (#880): App, File, Edit, View, Playback, Audio, Subtitles,
/// Window and Help, laid out by `MenuBarLayout` from the session's command
/// registry. A registry item sends `performPlayerCommand(_:)` through the
/// responder chain, whose validation takes the registry's label, check mark and
/// enabled state (`PlayerCommands.validate`). The standard items use AppKit's own
/// actions, so text fields get Undo, Cut, Copy, Paste and Select All, and the
/// Window and Help menus are AppKit's window list and help search.
final class MenuBar: NSObject, NSMenuDelegate {
    let mainMenu = NSMenu(title: "Main Menu")
    /// Each menu of the bar as last built.
    private(set) var menus: [MenuBarMenu: NSMenu] = [:]
    private(set) var servicesMenu: NSMenu?
    private let commands: PlayerCommands
    private let openRecent: NSMenuItem?
    private let history: NSMenuItem?
    private let pinPlayer: NSMenuItem?
    private weak var playerTarget: PlayerApp?
    /// The registry command each provider-filled submenu stands for.
    private var dynamic: [ObjectIdentifier: String] = [:]
    private var primaryRows: [NSMenuItem] = []
    private var replayLibraryRows: [NSMenuItem] = []

    /// `openRecent` and `history` are the items other parts of the app provide for
    /// File > Open Recent and File > History…; nil leaves them out.
    init(commands: PlayerCommands, openRecent: NSMenuItem?, history: NSMenuItem? = nil,
         pinPlayer: NSMenuItem? = nil, playerTarget: PlayerApp? = nil) {
        self.commands = commands
        self.openRecent = openRecent
        self.history = history
        self.pinPlayer = pinPlayer
        self.playerTarget = playerTarget
        super.init()
    }

    /// Build the bar from the registry as it is now and make it the app's menu
    /// bar. Call it again once the session is up: until then only the standard
    /// items are there.
    func install() {
        // AppKit would add an Enter Full Screen item of its own to the View menu,
        // next to the registry's fullscreen command.
        UserDefaults.standard.register(defaults: ["NSFullScreenMenuItemEverywhere": false])
        rebuild()
        NSApp.mainMenu = mainMenu
        NSApp.servicesMenu = servicesMenu
        NSApp.windowsMenu = menus[.window]
        NSApp.helpMenu = menus[.help]
    }

    /// Build every menu again from the registry.
    func rebuild() {
        mainMenu.removeAllItems()
        menus = [:]
        dynamic = [:]
        primaryRows = []
        servicesMenu = nil
        // The Open Recent item moves to the new File menu.
        for item in [openRecent, history, pinPlayer].compactMap({ $0 }) { item.menu?.removeItem(item) }
        for model in MenuBarLayout.build(registry: commands.registry, submenus: commands.submenuCommands) {
            let menu = NSMenu(title: model.menu.title)
            menu.delegate = self
            for entry in model.entries {
                if let item = makeItem(entry) { menu.addItem(item) }
            }
            if model.menu == .file, let playerTarget {
                if let index = menu.items.firstIndex(where: { $0.playerCommandID == "export-clip" }) {
                    for (offset, title) in ["Mark Clip Start", "Finish Clip…"].enumerated() {
                        let item = NSMenuItem(title: title, action: #selector(PlayerApp.markClipFromMenu(_:)), keyEquivalent: "")
                        item.target = playerTarget
                        item.tag = offset
                        item.image = NSImage(systemSymbolName: offset == 0 ? "arrow.right.to.line" : "scissors",
                                             accessibilityDescription: nil)
                        menu.insertItem(item, at: index + offset)
                    }
                }
                let library = NSMenuItem(title: "Jellyfin Library…",
                                         action: #selector(PlayerApp.toggleJellyfinLibrary), keyEquivalent: "")
                library.image = NSImage(systemSymbolName: "rectangle.stack", accessibilityDescription: nil)
                library.target = playerTarget
                if let history, let index = menu.items.firstIndex(of: history) {
                    menu.insertItem(library, at: index)
                } else {
                    menu.addItem(library)
                }
            }
            if model.menu == .view, let playerTarget {
                let find = NSMenuItem(title: "Find in Picture…",
                                      action: #selector(PlayerApp.findInPicture), keyEquivalent: "")
                find.target = playerTarget
                menu.addItem(.separator())
                menu.addItem(find)
                menu.addItem(playerTarget.makeFocusItem())
            }
            if model.menu == .subtitles, let playerTarget {
                menu.addItem(.separator())
                for (title, action) in [("Get Subtitles…", TrackMenuAction.openSubtitleServices),
                                        ("Transcribe with Scribe…", .openTranscription),
                                        ("Find a Scene…", .openScenes),
                                        ("Search Current Subtitle…", .openSearch)] {
                    let item = NSMenuItem(title: title, action: #selector(PlayerApp.openSubtitleTool(_:)),
                                          keyEquivalent: "")
                    item.target = playerTarget
                    item.representedObject = action
                    menu.addItem(item)
                }
            }
            if model.menu == .window, let pinPlayer {
                menu.addItem(.separator())
                menu.addItem(pinPlayer)
            }
            let item = NSMenuItem(title: model.menu.title, action: nil, keyEquivalent: "")
            item.submenu = menu
            mainMenu.addItem(item)
            menus[model.menu] = menu
        }
        refreshShortcuts()
    }

    func refreshShortcuts() {
        for item in menus.values.flatMap(\.items) {
            if item.action == #selector(PlayerApp.markClipFromMenu(_:)) {
                let key = KeyPress(key: item.tag == 0 ? "i" : "o")
                item.keyEquivalent = commands.keys.match(key, includeCommand: true) == nil ? key.key : ""
                item.keyEquivalentModifierMask = []
                continue
            }
            if item.action == #selector(PlayerApp.toggleFocus) {
                let key = KeyPress(key: "j", modifiers: ShortcutModifiers(shift: true, cmd: true))
                item.keyEquivalent = commands.keys.match(key, includeCommand: true) == nil ? key.key : ""
                item.keyEquivalentModifierMask = [.shift, .command]
                continue
            }
            if item.action == #selector(PlayerApp.toggleJellyfinLibrary) {
                let key = KeyPress(key: "j", modifiers: ShortcutModifiers(cmd: true))
                item.keyEquivalent = commands.keys.match(key, includeCommand: true) == nil ? key.key : ""
                item.keyEquivalentModifierMask = .command
                continue
            }
            guard let id = item.playerCommandID, let row = commands.row(id) else { continue }
            item.applyPlayerKeyEquivalent(MenuKeyEquivalent(chord: commands.keys.menuChord(for: row)))
        }
    }

    /// A menu is about to open: its registry items are validated against the
    /// session's state now, and a provider's submenu is filled again.
    func menuNeedsUpdate(_ menu: NSMenu) {
        commands.invalidate()
        if menu === menus[.file] {
            replayLibraryRows.forEach { item in
                if item.menu === menu { menu.removeItem(item) }
            }
            replayLibraryRows = playerTarget?.replayLibraryMenuItems() ?? []
            replayLibraryRows.forEach { menu.addItem($0) }
        }
        if menu === menus[.subtitles] {
            for entry in primaryRows where entry.menu === menu { menu.removeItem(entry) }
            primaryRows = []
            let command = TrackMenus.subtitlesCommand
            if let provider = commands.submenuProvider(for: command), let row = commands.row(command) {
                let choices = provider.submenuItems(for: row).prefix { !$0.isSeparatorItem }
                if choices.count > 1 {
                    primaryRows = Array(choices) + [NSMenuItem.separator()]
                    for (index, choice) in primaryRows.enumerated() {
                        menu.insertItem(choice, at: index)
                    }
                }
            }
            if let controls = menu.items.first(where: { $0.submenu != nil }) {
                controls.title = primaryRows.isEmpty ? "Subtitles" : "More Subtitle Controls"
            }
            return
        }
        guard let id = dynamic[ObjectIdentifier(menu)], let provider = commands.submenuProvider(for: id),
              let row = commands.row(id) else { return }
        menu.removeAllItems()
        var items = provider.submenuItems(for: row)
        if id == TrackMenus.subtitlesCommand && !primaryRows.isEmpty,
           let separator = items.firstIndex(where: { $0.isSeparatorItem }) {
            items.removeFirst(separator + 1)
        }
        for item in items { menu.addItem(item) }
    }

    private func makeItem(_ entry: MenuBarEntry) -> NSMenuItem? {
        switch entry {
        case .separator:
            return NSMenuItem.separator()
        case .standard(.openRecent):
            openRecent?.image = NSImage(systemSymbolName: "clock", accessibilityDescription: nil)
            return openRecent
        case .standard(.history):
            history?.image = NSImage(systemSymbolName: "clock.arrow.circlepath", accessibilityDescription: nil)
            return history
        case .standard(.services):
            let services = NSMenu(title: StandardMenuItem.services.title)
            servicesMenu = services
            let item = NSMenuItem(title: StandardMenuItem.services.title, action: nil, keyEquivalent: "")
            item.submenu = services
            return item
        case .standard(.close) where playerTarget != nil:
            let item = NSMenuItem(title: "Close", action: #selector(PlayerApp.closeKeyWindow(_:)), keyEquivalent: "w")
            item.target = playerTarget
            return item
        case .standard(let standard):
            let item = NSMenuItem(title: standard.title, action: standard.action,
                                  keyEquivalent: standard.keyEquivalent?.key ?? "")
            if standard == .about || standard == .audioSettings { item.target = playerTarget }
            if let keyEquivalent = standard.keyEquivalent { item.keyEquivalentModifierMask = keyEquivalent.modifiers }
            return item
        case .command(let id, let title, let keyEquivalent, let filledByProvider):
            guard filledByProvider else {
                return NSMenuItem.playerCommand(id, title: title, keyEquivalent: keyEquivalent)
            }
            let submenu = NSMenu(title: title)
            submenu.autoenablesItems = false
            submenu.delegate = self
            dynamic[ObjectIdentifier(submenu)] = id
            let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            item.image = CommandSymbols.image(for: id)
            item.submenu = submenu
            return item
        }
    }
}
