import SwiftUI

struct JellyfinSidebarLayout {
    let width: CGFloat
    let height: CGFloat
    let count: Int

    var compact: Bool { width < 700 }
    var sidebarWidth: CGFloat { compact ? width : min(244, max(194, (width * 0.18).rounded())) }
    var columns: Int { compact && width >= 355 ? 2 : 1 }
    // Search, Overview and two group headings stay legible. Shorter windows
    // scroll just the destinations instead of shrinking their hit targets.
    var rowHeight: CGFloat {
        if compact { return 36 }
        return max(24, min(34, floor((height - 250) / CGFloat(max(count, 1)))))
    }
}

struct JellyfinSidebar: View {
    let library: JellyfinLibrary
    let layout: JellyfinSidebarLayout
    let close: () -> Void
    /// Goes on with the last title that was begun.
    var resume: (JellyfinTitle) -> Void = { _ in }
    @FocusState private var focused: Bool

    private var navigator: JellyfinNavigator { library.navigator }
    private var active: JellyfinNode? { library.folders.first?.node }

    var body: some View {
        @Bindable var model = navigator
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 7) {
                Button { focused = true } label: {
                    Image(systemName: "magnifyingglass").frame(width: 18, height: 24)
                }
                .keyboardShortcut("/", modifiers: [])
                .accessibilityLabel("Find library")
                .help("Find library  /")
                TextField("Find library", text: $model.query)
                    .textFieldStyle(.plain).focused($focused)
                    .foregroundStyle(PaletteRole.text.swiftUI)
                    .accessibilityIdentifier("jellyfin.library.find")
                    .onSubmit { if let first = model.firstMatch { choose(first) } }
                    .onExitCommand {
                        if model.query.isEmpty { focused = false }
                        else { model.query = "" }
                    }
                if !model.query.isEmpty {
                    Button { model.query = ""; focused = true } label: {
                        Image(systemName: "xmark.circle.fill")
                    }.accessibilityLabel("Clear library search")
                } else {
                    Text("/").font(.caption.monospaced()).accessibilityHidden(true)
                }
            }
            .foregroundStyle(PaletteRole.textMuted.swiftUI)
            .padding(.horizontal, 9).frame(height: 30)
            .background(PaletteRole.text.swiftUI.opacity(0.08), in: RoundedRectangle(cornerRadius: 4))
            .overlay(RoundedRectangle(cornerRadius: 4).stroke(focused ? PaletteRole.focus.swiftUI : .clear))
            .historyBounds("library.find")
            .padding(.top, 10).padding(.bottom, 6)

            ForEach(JellyfinLibrary.Shelf.allCases, id: \.self) { shelf in
                let current = active == nil && library.shelf == shelf && library.searchTerm.isEmpty
                HistoryButton(shelf == .home ? "library.overview" : "shelf:" + shelf.rawValue, action: {
                    navigator.query = ""
                    library.show(shelf)
                    focused = false
                    close()
                }) {
                    JellyfinSidebarLabel(library: library, title: shelf.label, symbol: shelf.symbol, current: current)
                        .frame(maxWidth: .infinity, minHeight: 28, alignment: .leading)
                        .background(PaletteRole.text.swiftUI.opacity(current ? 0.1 : 0), in: RoundedRectangle(cornerRadius: 4))
                        .contentShape(Rectangle())
                }
                .accessibilityAddTraits(current ? .isSelected : [])
            }
            ScrollViewReader { proxy in
                GeometryReader { viewport in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 0) {
                            if !model.pinned.isEmpty { group("Favorites", model.pinned) }
                            if !model.others.isEmpty {
                                group(model.pinned.isEmpty ? "Libraries" : "More libraries", model.others)
                            }
                            if model.firstMatch == nil {
                                Text("No matching libraries").foregroundStyle(PaletteRole.textMuted.swiftUI)
                                    .padding(.vertical, 16).padding(.horizontal, 9)
                            }
                        }
                        .frame(maxWidth: .infinity, minHeight: viewport.size.height, alignment: .topLeading)
                        .background(WindowDragBackground())
                    }
                }
                .onChange(of: active?.id, initial: true) { _, id in
                    if let id { proxy.scrollTo(id) }
                }
                .onChange(of: model.query) { _, term in
                    if let id = term.isEmpty ? active?.id : model.firstMatch?.id { proxy.scrollTo(id) }
                }
                .onChange(of: model.favorites) { _, _ in
                    if let id = active?.id { proxy.scrollTo(id) }
                }
            }
            if let last = library.begun, library.selection?.id != last.id { goOn(last) }
        }
        .buttonStyle(.plain)
        .font(.system(size: 13, weight: .medium))
        .padding(.horizontal, 10).padding(.bottom, 6)
        .frame(width: layout.sidebarWidth, height: layout.height, alignment: .top)
        .background(WindowDragBackground())
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Jellyfin libraries")
    }

    private func goOn(_ title: JellyfinTitle) -> some View {
        HistoryButton("library.resume", action: { resume(title) }) {
            HStack(spacing: 9) {
                Image(systemName: "play.fill").font(.system(size: 12)).frame(width: 17)
                VStack(alignment: .leading, spacing: 1) {
                    Text(title.shelfTitle).fontWeight(.semibold).lineLimit(1)
                    Text((CinemaText.span(title.remaining) ?? "") + " left").font(.system(size: 12))
                        .foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 9).padding(.vertical, 7).contentShape(Rectangle())
        }
        .help("Resume " + title.shelfTitle).accessibilityLabel("Resume " + title.shelfTitle)
    }

    private func group(_ name: String, _ items: [JellyfinNode]) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(name).font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                .padding(.leading, 9).frame(height: 29)
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 4), count: layout.columns), spacing: 0) {
                ForEach(items) { item in
                    JellyfinSidebarRow(library: library, item: item, current: active === item,
                                       height: layout.rowHeight, choose: { choose(item) })
                        .id(item.id)
                }
            }
        }
    }

    private func choose(_ node: JellyfinNode) {
        library.openLibrary(node)
        navigator.query = ""
        focused = false
        close()
    }
}

/// A name in the list of libraries. A short line in the light of the room marks the open one.
struct JellyfinSidebarLabel: View {
    let library: JellyfinLibrary
    let title, symbol: String
    let current: Bool
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: symbol).frame(width: 17)
                .foregroundStyle(current ? library.cinema.light.lit(dark: scheme == .dark) : PaletteRole.textMuted.swiftUI)
            Text(title).lineLimit(1).fontWeight(current ? .semibold : .regular)
                .foregroundStyle((current ? PaletteRole.text : .textMuted).swiftUI)
        }
        .padding(.leading, 9)
    }
}

/// A narrow window has the libraries in a row on top, still one click away.
struct JellyfinStrip: View {
    static let height: CGFloat = 40
    let library: JellyfinLibrary
    let close: () -> Void

    var body: some View {
        let active = library.folders.first?.node
        ScrollViewReader { proxy in
            ScrollView(.horizontal) {
                HStack(spacing: 2) {
                    ForEach(JellyfinLibrary.Shelf.allCases, id: \.self) { shelf in
                        name(shelf.label, id: shelf == .home ? "library.overview" : "shelf:" + shelf.rawValue,
                             current: active == nil && library.shelf == shelf && library.searchTerm.isEmpty) {
                            library.show(shelf)
                        }
                    }
                    ForEach(library.navigator.pinned + library.navigator.others) { root in
                        name(root.title, id: "root:" + root.id, owner: root, current: active === root) {
                            library.openLibrary(root)
                        }.id(root.id)
                    }
                }
                .padding(.horizontal, 10)
            }
            .scrollIndicators(.never)
            .onChange(of: active?.id, initial: true) { _, id in if let id { proxy.scrollTo(id) } }
        }
        .frame(height: Self.height)
        .accessibilityElement(children: .contain).accessibilityLabel("Jellyfin libraries")
    }

    private func name(_ title: String, id: String, owner: AnyObject? = nil, current: Bool,
                      action: @escaping () -> Void) -> some View {
        HistoryButton(id, owner: owner, action: { action(); close() }) {
            Text(title).font(.system(size: 14, weight: current ? .semibold : .regular)).lineLimit(1).fixedSize()
                .foregroundStyle((current ? PaletteRole.text : .textMuted).swiftUI)
                .padding(.horizontal, 8).frame(height: 32)
                .background(PaletteRole.text.swiftUI.opacity(current ? 0.1 : 0), in: RoundedRectangle(cornerRadius: 4))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityAddTraits(current ? .isSelected : [])
    }
}

private struct JellyfinSidebarRow: View {
    let library: JellyfinLibrary
    let item: JellyfinNode
    let current: Bool
    let height: CGFloat
    let choose: () -> Void
    @State private var hovering = false
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        HStack(spacing: 0) {
            HistoryButton("root:" + item.id, owner: item, action: choose) {
                JellyfinSidebarLabel(library: library, title: item.title, symbol: item.symbol, current: current)
                .frame(maxWidth: .infinity, minHeight: height, alignment: .leading)
                .contentShape(Rectangle())
            }
            .accessibilityLabel(item.title)
            .accessibilityIdentifier("jellyfin.library." + item.id)
            .accessibilityAddTraits(current ? .isSelected : [])
            .help(item.title)
            if !hovering, let count = library.newTitles[item.id], count > 0 {
                Text(String(count)).font(.system(size: 12, weight: .semibold)).monospacedDigit()
                    .foregroundStyle(library.cinema.light.lit(dark: scheme == .dark)).padding(.trailing, 2)
                    .help("New in the last 30 days").accessibilityLabel("\(count) new")
            }
            JellyfinFavoriteButton(navigator: library.navigator, item: item, reveal: hovering)
        }
        .background(PaletteRole.text.swiftUI.opacity(current ? 0.1 : hovering ? 0.06 : 0), in: RoundedRectangle(cornerRadius: 4))
        .onHover { hovering = $0 }
    }
}

struct JellyfinFavoriteButton: View {
    let navigator: JellyfinNavigator
    let item: JellyfinNode
    var reveal = true
    var prefix = "favorite:"
    @FocusState private var focused: Bool

    var body: some View {
        let favorite = navigator.favorites.contains(item.id)
        let action = favorite ? "Remove \(item.title) from Favorites" : "Add \(item.title) to Favorites"
        HistoryButton(prefix + item.id, action: { navigator.toggle(item) }) {
            Image(systemName: favorite ? "star.fill" : "star")
                .font(.system(size: 12))
                .foregroundStyle(favorite ? PaletteRole.link.swiftUI : PaletteRole.textMuted.swiftUI)
                .opacity(favorite || reveal || focused ? 1 : 0)
                .frame(width: 25, height: 24).contentShape(Rectangle())
        }
        .buttonStyle(.plain).focused($focused).accessibilityLabel(action).help(action)
    }
}
