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
        return max(24, min(34, floor((height - 138) / CGFloat(max(count, 1)))))
    }
}

struct JellyfinSidebar: View {
    let library: JellyfinLibrary
    let layout: JellyfinSidebarLayout
    let close: () -> Void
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
            .background(PaletteRole.canvas.swiftUI, in: RoundedRectangle(cornerRadius: 7))
            .overlay(RoundedRectangle(cornerRadius: 7).stroke(
                focused ? PaletteRole.focus.swiftUI : PaletteRole.borderSubtle.swiftUI))
            .historyBounds("library.find")
            .padding(.top, 10).padding(.bottom, 6)

            let overview = active == nil && library.shelf == .home && library.selection == nil && library.searchTerm.isEmpty
            HistoryButton("library.overview", action: {
                navigator.query = ""
                library.show(.home)
                focused = false
                close()
            }) {
                Label("Overview", systemImage: "rectangle.grid.2x2")
                    .frame(maxWidth: .infinity, minHeight: 28, alignment: .leading)
                    .padding(.horizontal, 9)
                    .background(overview ? PaletteRole.selected.swiftUI : .clear, in: RoundedRectangle(cornerRadius: 6))
                    .contentShape(Rectangle())
            }
            .accessibilityAddTraits(overview ? .isSelected : [])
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
        }
        .buttonStyle(.plain)
        .font(.system(size: 13, weight: .medium))
        .padding(.horizontal, 10).padding(.bottom, 6)
        .frame(width: layout.sidebarWidth, height: layout.height, alignment: .top)
        .background(WindowDragBackground())
        .background(PaletteRole.surface.swiftUI)
        .overlay(alignment: .trailing) { Rectangle().fill(PaletteRole.borderSubtle.swiftUI).frame(width: 1) }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Jellyfin libraries")
    }

    private func group(_ name: String, _ items: [JellyfinNode]) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(name).font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                .padding(.leading, 9).frame(height: 29)
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 4), count: layout.columns), spacing: 0) {
                ForEach(items) { item in
                    JellyfinSidebarRow(navigator: navigator, item: item, current: active === item,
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

private struct JellyfinSidebarRow: View {
    let navigator: JellyfinNavigator
    let item: JellyfinNode
    let current: Bool
    let height: CGFloat
    let choose: () -> Void
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 0) {
            HistoryButton("root:" + item.id, owner: item, action: choose) {
                HStack(spacing: 8) {
                    Image(systemName: item.symbol).frame(width: 17)
                        .foregroundStyle(current ? PaletteRole.link.swiftUI : PaletteRole.textMuted.swiftUI)
                    Text(item.title).lineLimit(1).fontWeight(current ? .semibold : .regular)
                }
                .frame(maxWidth: .infinity, minHeight: height, alignment: .leading)
                .padding(.leading, 9).contentShape(Rectangle())
            }
            .accessibilityLabel(item.title)
            .accessibilityIdentifier("jellyfin.library." + item.id)
            .accessibilityAddTraits(current ? .isSelected : [])
            .help(item.title)
            JellyfinFavoriteButton(navigator: navigator, item: item, reveal: hovering || current)
        }
        .background(current ? PaletteRole.selected.swiftUI : (hovering ? PaletteRole.surfaceRaised.swiftUI : .clear),
                    in: RoundedRectangle(cornerRadius: 6))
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
