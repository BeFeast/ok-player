import SwiftUI

extension JellyfinView {
    var cinema: CinemaModel { library.cinema }

    /// Which page of the room is open. Nil: a page without the screen, such as the songs of a playlist.
    func cinemaPage(_ width: CGFloat) -> CinemaLayout.Page? {
        let narrow = width < 665
        guard let page = library.directory else {
            if library.isOpen && (library.searchTerm.isEmpty || narrow) { return .title }
            if !library.searchTerm.isEmpty { return .library }
            return library.shelf == .home ? .overview : nil
        }
        if library.musicGrid != nil { return cinema.music == .cinema && !narrow ? .library : nil }
        if library.isOpen && narrow { return .title }
        return DirectoryLayout(page.entries) == .tracks ? nil : .library
    }

    /// What the screen shows: the title or entry that the viewer came to last.
    var cinemaSubject: CinemaSubject? {
        if library.musicGrid != nil, library.folders.count > 1, let album = library.directory?.node {
            return CinemaSubject(id: album.id, title: album.title)
        }
        if let title = library.selection { return CinemaSubject(id: title.id, title: title.shelfTitle) }
        return cinema.node.map { CinemaSubject(id: $0.id, title: DirectoryCaption($0).title) }
    }

    private var place: String { library.directory?.node.id ?? (library.searchTerm.isEmpty ? "overview" : "search") }

    var cinemaActions: CinemaActions { CinemaActions(show: cinemaShow, open: cinemaOpen, play: cinemaStart) }

    func cinemaShow(_ row: CinemaRow) {
        if let title = row.video { library.glance(title) } else if let node = row.node { library.glance(node) }
        cinema.places[place] = row.id
    }

    func cinemaOpen(_ row: CinemaRow) {
        cinema.places[place] = row.id
        if let node = row.node {
            if let library = row.library { cinemaArrive(node, in: library, plays: false) }
            else if library.musicGrid != nil, node.kind == "MusicAlbum" { library.openAlbum(node) }
            else if node.folder { library.openFolder(node) }
            else if let title = node.video { library.selection = title }
            else if node.kind == "Photo" { library.glance(node) }
        } else if let title = row.video { library.selection = title }
    }

    func cinemaStart(_ row: CinemaRow) {
        cinema.places[place] = row.id
        if let title = row.video { start(title) }
        else if let node = row.node {
            if let library = row.library { cinemaArrive(node, in: library, plays: true) }
            else if node.kind == "MusicAlbum" {
                if library.musicAlbum?.id == node.id { library.toggleMusic() } else { library.playMusic(node, from: nil) }
            } else { cinemaOpen(row) }
        }
    }

    /// An album of the overview opens in its library, as soon as that has listed it.
    private func cinemaArrive(_ album: JellyfinNode, in id: String, plays: Bool) {
        guard let root = library.libraries.first(where: { $0.id == id }) else { return }
        cinema.wanted = (album.id, plays)
        library.openLibrary(root)
        cinemaTakeWanted()
    }

    func cinemaTakeWanted() {
        guard let wanted = cinema.wanted, let grid = library.musicGrid else { return }
        guard let album = grid.entries.first(where: { $0.id == wanted.album }) else {
            if grid.nextOffset == nil { cinema.wanted = nil }
            return
        }
        cinema.wanted = nil
        library.openAlbum(album)
        if wanted.plays { library.playMusic(album, from: nil) }
    }

    func cinemaArrival(_ album: JellyfinNode) -> CinemaRow? {
        guard let arrival = library.fresh.first(where: { $0.id == album.id }) else { return nil }
        var row = CinemaRow(album)
        row.library = arrival.library
        return row
    }

    /// The first row comes on the screen by itself, or the one the viewer left.
    func cinemaSettle(_ rows: [CinemaRow]) {
        guard !rows.isEmpty, !library.isOpen, !library.busy else { return }
        let current = library.selection?.id ?? cinema.node?.id
        if let current, let row = rows.first(where: { $0.id == current }) {
            // Another page may have put its own copy of the entry on the screen. Only the one of this list opens.
            if library.selection == nil, let node = row.node, node !== cinema.node { library.glance(node) }
            return
        }
        guard let row = rows.first(where: { $0.id == cinema.places[place] }) ?? rows.first else { return }
        if let title = row.video { library.glance(title) } else if let node = row.node { library.glance(node) }
    }

    /// The details come a moment later than the picture, so that passing by asks the server for little.
    @MainActor func cinemaRead() async {
        guard (try? await Task.sleep(for: .milliseconds(library.isOpen ? 10 : 260))) != nil else { return }
        if let title = library.selection { library.loadDetails(title) }
        else if let album = cinemaAlbum, album.entries.isEmpty { library.loadMore(album) }
    }

    @ViewBuilder func cinemaRoom(_ page: CinemaLayout.Page, size: CGSize) -> some View {
        let shelves = page == .overview ? CinemaShelves.home(library) : []
        let lead = shelves.first(where: \.leads)?.rows.first ?? shelves.first?.rows.first
        let current = library.selection?.id ?? cinema.node?.id
        let row = shelves.flatMap(\.rows).first { $0.id == current }
        CinemaRoom(cinema: cinema, page: page, size: size, subject: cinemaSubject, folds: page != .library,
                   open: {
                       if let row { cinemaOpen(row) }
                       else if let title = library.selection, !library.isOpen { library.selection = title }
                       else if let node = cinema.node, !library.isOpen { cinemaOpen(CinemaRow(node)) }
                       else if cinema.folded { cinema.folded = false }
                   },
                   caption: { cinemaCaption($0, row: row).buttonStyle(.plain) },
                   list: { layout in
                       switch page {
                       case .overview: cinemaHome(shelves, width: layout.list.width)
                       case .library: cinemaList(layout)
                       case .title: cinemaTitle(layout)
                       }
                   },
                   details: { cinemaBeside($0) })
            .task(id: "\(cinemaSubject?.id ?? "")|\(library.isOpen)|\(library.busy)") { await cinemaRead() }
            .onChange(of: library.directory?.photo?.id, initial: true) { _, _ in
                // A photo that Home has opened.
                guard let photo = library.directory?.photo else { return }
                library.glance(photo)
                library.directory?.photo = nil
            }
            .onChange(of: "\(page)|\(lead?.id ?? "")|\(current == nil)", initial: true) { _, _ in
                if page == .overview, let lead { cinemaSettle([lead] + shelves.flatMap(\.rows)) }
            }
    }

    private func cinemaTitle(_ layout: CinemaLayout) -> some View {
        CinemaRoll(cinema: cinema) {
            VStack(alignment: .leading, spacing: 18) {
                if let item = library.selection {
                    if layout.narrow, let text = cinemaOverview(item), !text.isEmpty {
                        Text(text).font(.system(size: 15)).lineSpacing(4).textSelection(.enabled)
                    }
                    cinemaMore(item, width: layout.list.width - 2 * CinemaLayout.inset)
                }
            }
            .buttonStyle(.plain)
            .padding(.horizontal, layout.narrow ? 14 : CinemaLayout.inset).padding(.top, 8)
            .padding(.bottom, playingInCorner ? 236 : 32)
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .background(WindowDragBackground())
        }
    }

    @ViewBuilder private func cinemaList(_ layout: CinemaLayout) -> some View {
        if let grid = library.musicGrid {
            CinemaMusicList(library: library, page: grid, width: layout.list.width, actions: cinemaActions,
                            playingInCorner: playingInCorner,
                            settle: { if library.musicGrid === grid { cinemaSettle($0) } }, arrived: cinemaTakeWanted)
                .id(ObjectIdentifier(grid))
        } else if let page = library.directory {
            JellyfinDirectoryView(library: library, page: page, width: layout.list.width, playingInCorner: playingInCorner,
                                  playlists: playlists, actions: cinemaActions,
                                  settle: { if library.directory === page { cinemaSettle($0) } })
                .id(ObjectIdentifier(page))
        } else {
            let rows = library.items.map { CinemaRow($0) }
            CinemaRoll(cinema: cinema) {
                LazyVStack(alignment: .leading, spacing: 0) {
                    HStack(spacing: 8) {
                        Text("Results for “\(library.searchTerm)”").font(.system(size: 20, weight: .semibold)).lineLimit(2)
                        if library.loading { ProgressView().controlSize(.small) }
                    }.padding(8)
                    shelfControls(layout.list.width)
                    ForEach(rows) { row in
                        CinemaRowView(library: library, row: row, actions: cinemaActions,
                                      copies: (row.video?.copies?.count ?? 0) + 1, pick: picking(row.video))
                            .contextMenu { if let title = row.video { options(title) } }
                            .id(row.id)
                    }
                    if rows.isEmpty, !library.loading, library.problem == nil { emptyState(home: false, tonight: false) }
                }
                .padding(.horizontal, 16).padding(.bottom, playingInCorner ? 236 : 28)
                .background(WindowDragBackground())
            }
            .cinemaKeys(rows, library: library, actions: cinemaActions)
            .onChange(of: rows.map(\.id), initial: true) { _, _ in cinemaSettle(rows) }
        }
    }

    private func cinemaHome(_ shelves: [CinemaShelf], width: CGFloat) -> some View {
        let wide = width >= 665
        let others = shelves.filter { !$0.leads }
        let rows = others.flatMap(\.rows)
        return CinemaRoll(cinema: cinema) {
            VStack(alignment: .leading, spacing: 14) {
                shelfNotices
                if shelves.isEmpty {
                    if library.folderStatus == "loading" { ProgressView("Loading Jellyfin folders…").frame(maxWidth: .infinity) }
                    else if library.loading { ProgressView("Loading library…").frame(maxWidth: .infinity) }
                    else if library.problem == nil, library.folderStatus == nil { emptyState(home: true, tonight: false) }
                }
                let columns = Array(repeating: GridItem(.flexible(), spacing: 22, alignment: .top),
                                    count: wide ? max(1, min(4, others.count)) : 1)
                LazyVGrid(columns: columns, alignment: .leading, spacing: 18) {
                    ForEach(others) { shelf in
                        VStack(alignment: .leading, spacing: 10) {
                            HistoryButton("cinema.shelf:" + shelf.title, action: {
                                if let root = library.libraries.first(where: { $0.id == shelf.library }) { library.openLibrary(root) }
                            }) {
                                Text(shelf.title).font(.system(size: 15, weight: .semibold))
                                    .frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
                            }.buttonStyle(.plain).disabled(shelf.library == nil)
                            let inside = Array(repeating: GridItem(.flexible(), spacing: 14, alignment: .top),
                                               count: wide ? (others.count == 1 ? 4 : 1) : 2)
                            LazyVGrid(columns: inside, alignment: .leading, spacing: 14) {
                                ForEach(shelf.rows) { row in
                                    CinemaCard(library: library, row: row, actions: cinemaActions)
                                        .contextMenu { if let title = row.video { options(title) } }
                                }
                            }
                        }
                    }
                }
            }
            .padding(.horizontal, wide ? CinemaLayout.inset : 14).padding(.top, 4)
            .padding(.bottom, playingInCorner ? 236 : 32)
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .background(WindowDragBackground())
        }
        .cinemaKeys(rows, library: library, actions: cinemaActions)
    }
}

extension CinemaShelves {
    /// The overview. Until the core has said what came to each library, what was added last is there.
    static func home(_ library: JellyfinLibrary) -> [CinemaShelf] {
        let begun = library.privateSession ? [] : library.continuing
        var from = Hasher()
        mark(&from, begun + library.recent + library.newEpisodes + library.fresh.compactMap(\.title))
        from.combine(library.fresh.map(\.id))
        from.combine(library.privateSession)
        return library.cinema.shelves("overview", from: from.finalize()) {
            var shelves = overview(continuing: begun, fresh: library.fresh, isPrivate: library.privateSession)
            guard library.fresh.isEmpty else { return shelves }
            let seen = Set(shelves.flatMap { $0.rows.map(\.id) })
            let recent = (library.recent + library.newEpisodes).filter { !seen.contains($0.id) }.prefix(12)
            guard !recent.isEmpty else { return shelves }
            shelves.append(CinemaShelf(title: "Recently added", library: nil, leads: false, rows: recent.map { title in
                var row = CinemaRow(title)
                row.why = title.shelfLine
                return row
            }))
            return shelves
        }
    }

    /// What a shelf reads of a title.
    static func mark(_ from: inout Hasher, _ titles: [JellyfinTitle]) {
        for title in titles {
            from.combine(title.id)
            from.combine(title.position)
            from.combine(title.played)
        }
        from.combine(titles.count)
    }
}

/// Arrows go through the rows and put each on the screen. Return opens, Space plays.
private struct CinemaKeys: ViewModifier {
    let rows: [CinemaRow]
    let library: JellyfinLibrary
    let actions: CinemaActions
    @FocusState private var focused: Bool

    private var index: Int? {
        let id = library.selection?.id ?? library.cinema.node?.id
        return rows.firstIndex { $0.id == id }
    }

    func body(content: Content) -> some View {
        ScrollViewReader { proxy in
            content
                .focusable().focusEffectDisabled().focused($focused)
                .onKeyPress(keys: [.upArrow, .downArrow], phases: [.down, .repeat]) { press in
                    guard !rows.isEmpty else { return .ignored }
                    let step = press.key == .downArrow ? 1 : -1
                    let next = index.map { min(rows.count - 1, max(0, $0 + step)) } ?? 0
                    if library.isOpen { library.closeSelection() }
                    actions.show(rows[next])
                    proxy.scrollTo(rows[next].id)
                    return .handled
                }
                .onKeyPress(.return) {
                    guard let index else { return .ignored }
                    actions.open(rows[index])
                    return .handled
                }
                .onKeyPress(.space) {
                    guard let index else { return .ignored }
                    actions.play(rows[index])
                    return .handled
                }
                .onAppear { focused = true }
        }
    }
}

extension View {
    func cinemaKeys(_ rows: [CinemaRow], library: JellyfinLibrary, actions: CinemaActions) -> some View {
        modifier(CinemaKeys(rows: rows, library: library, actions: actions))
    }
}

/// The order of a list: by the time there is, or one of the orders of the server.
struct CinemaOrder: View {
    let library: JellyfinLibrary
    let page: JellyfinDirectory

    static func hasShelves(_ library: JellyfinLibrary, _ page: JellyfinDirectory) -> Bool {
        // Not whether it is the open one: a page on its way out would fall apart into a plain list.
        library.libraries.contains { $0 === page.node } && ["movies", "tvshows", "music"].contains(page.node.collection?.lowercased() ?? "")
    }

    private static func name(_ sort: JellyfinSort) -> String? {
        switch sort {
        case .dateAdded: "Newest"
        case .title: "A to Z"
        case .albumArtistYear: "By artist"
        default: nil
        }
    }

    var body: some View {
        let shelved = Self.hasShelves(library, page), byLength = shelved && library.cinema.byLength
        let sorts = library.sortOptions(for: page)
        HStack(spacing: 18) {
            if shelved {
                tab(page.node.collection?.lowercased() == "tvshows" ? "Where you stopped" : "By length",
                    id: "cinema.byLength", active: byLength) { library.cinema.byLength = true }
            }
            ForEach([JellyfinSort.albumArtistYear, .dateAdded, .title].filter { sorts.contains($0) }, id: \.self) { sort in
                tab(Self.name(sort) ?? sort.label, id: "cinema.sort:" + sort.rawValue, active: !byLength && page.sort == sort) {
                    library.cinema.byLength = false
                    library.selectSort(sort, for: page)
                }
            }
            if sorts.count > 3 || sorts.contains(where: { $0 == .year }) {
                JellyfinLibrarySortPicker(library: library, page: page, compact: true)
            }
        }
    }

    private func tab(_ name: String, id: String, active: Bool, action: @escaping () -> Void) -> some View {
        HistoryButton(id, action: action) {
            Text(name).font(.system(size: 14, weight: active ? .semibold : .regular)).lineLimit(1).fixedSize()
                .foregroundStyle((active ? PaletteRole.text : .textMuted).swiftUI)
                .frame(height: 28).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityAddTraits(active ? .isSelected : [])
    }
}

/// Albums of a music library as a list, beside the album on the screen.
struct CinemaMusicList: View {
    let library: JellyfinLibrary
    @Bindable var page: JellyfinDirectory
    let width: CGFloat
    let actions: CinemaActions
    let playingInCorner: Bool
    let settle: ([CinemaRow]) -> Void
    let arrived: () -> Void

    var body: some View {
        let term = page.term
        let entries = term.isEmpty ? page.entries : page.entries.filter { $0.matchesMusicSearch(term) }
        let shelves = CinemaShelves.list(library, page: page, entries: entries)
        let rows = shelves.flatMap(\.rows)
        VStack(spacing: 0) {
            MusicHeading(library: library, page: page, width: width)
            CinemaRoll(cinema: library.cinema) {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(shelves) { shelf in
                        ForEach(shelf.rows) { row in
                            CinemaShelfStart(shelf: shelf, row: row) {
                                CinemaRowView(library: library, row: row, actions: actions)
                            }.id(row.id)
                                .onAppear {
                                    if row.id == rows.last?.id, page.error == nil { library.loadMore(page) }
                                }
                        }
                    }
                    if !term.isEmpty && rows.isEmpty && page.error == nil && page.nextOffset == nil {
                        Text("No matching albums or artists").foregroundStyle(PaletteRole.textMuted.swiftUI).padding()
                    } else {
                        MusicPageStatus(library: library, page: page, empty: "No albums in this library")
                            .frame(maxWidth: .infinity)
                    }
                }
                .scrollTargetLayout()
                .padding(.horizontal, 16).padding(.bottom, playingInCorner ? 236 : 16)
                .background(WindowDragBackground())
            }
            .scrollPosition(id: $page.anchor, anchor: .top)
            .cinemaKeys(rows, library: library, actions: actions)
            if let message = library.musicError {
                Label(message, systemImage: "exclamationmark.circle").foregroundStyle(PaletteRole.danger.swiftUI)
                    .lineLimit(2).help(message).padding(.horizontal, 14).padding(.vertical, 6)
            }
        }
        .onChange(of: rows.first?.id, initial: true) { _, _ in settle(rows) }
        .onChange(of: page.entries.count, initial: true) { _, _ in arrived() }
        .task(id: page.nextOffset) {
            // The shelves need the whole library, and a search may match nothing on the first page.
            if page.error == nil, page.nextOffset != nil { library.loadMore(page) }
        }
    }
}

extension CinemaShelves {
    /// A list as shelves. One without a name holds a list that has none.
    static func list(_ library: JellyfinLibrary, page: JellyfinDirectory, entries: [JellyfinNode]) -> [CinemaShelf] {
        let plain = { [CinemaShelf(title: "", library: nil, leads: false, rows: entries.map { CinemaRow($0) })] }
        guard library.cinema.byLength, page.term.isEmpty, CinemaOrder.hasShelves(library, page) else { return plain() }
        // A title moves from shelf to shelf while the library is read, and would leave from under the pointer.
        if page.nextOffset != nil, page.error == nil { return [] }
        var from = Hasher()
        for entry in entries { from.combine(ObjectIdentifier(entry)) }
        mark(&from, library.continuing + library.next)
        from.combine(library.privateSession)
        return library.cinema.shelves(page.node.id, from: from.finalize()) {
            self.library(page.node, entries: entries, continuing: library.continuing, next: library.next,
                         isPrivate: library.privateSession) ?? plain()
        }
    }
}
