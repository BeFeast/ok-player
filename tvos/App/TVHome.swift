import SwiftUI

@MainActor
struct TVHome: View {
    let session: TVSession
    let connection: TVConnection
    @Binding var libraries: Bool
    let videoDismissals: Int
    let mayFocusFirstCard: () -> Bool
    let focusLibraries: () -> Void
    @State private var artwork: TVArtwork
    @State private var continuing: [TVCard] = []
    @State private var recent: [TVCard] = []
    @State private var removed: Set<String> = []
    @State private var selected: TVCard?
    @State private var details: TVCard?
    @State private var problem: String?
    @State private var revision = 0
    @State private var loading = true
    @State private var opening = false
    @State private var origin: String?
    @FocusState private var focus: String?
    @Namespace private var homeScope
    @Environment(\.resetFocus) private var resetHomeFocus
    @State private var launchedFromHero = false
    @State private var restoreKey: String?

    init(session: TVSession, connection: TVConnection, libraries: Binding<Bool>, videoDismissals: Int,
         mayFocusFirstCard: @escaping () -> Bool, focusLibraries: @escaping () -> Void) {
        self.videoDismissals = videoDismissals
        self.mayFocusFirstCard = mayFocusFirstCard
        self.focusLibraries = focusLibraries
        self.session = session
        self.connection = connection
        _libraries = libraries
        _artwork = State(initialValue: TVArtwork(connection))
    }

    var body: some View {
        ZStack {
            if libraries {
                LibraryScreen(artwork: artwork, inspect: { card in
                    session.cancelUpdateRestore()
                    details = continuing.first(where: { $0.id == card.id })
                        ?? recent.first(where: { $0.id == card.id }) ?? card
                }, playNow: { card in
                    let item = continuing.first(where: { $0.id == card.id }) ?? card
                    play(item, resume: true)
                }, inspecting: details != nil, videoDismissals: videoDismissals,
                   libraries: $libraries, session: session)
                .disabled(details != nil)
            } else {
                home
            }
            if let card = details {
                film(card)
                    .onExitCommand { closeDetails() }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task(id: revision) {
            if revision > 0 { await session.placeIsKept() }
            guard !Task.isCancelled else { return }
            await load()
        }
        .onChange(of: session.presentation?.id) { old, new in
            // Refresh immediately, but the cover owns focus until onDismiss.
            if old != nil && new == nil { revision += 1 }
            if new != nil { restoreKey = nil }
        }
        .onChange(of: videoDismissals) { _, _ in
            guard session.presentation == nil else { return }
            if details != nil { focus = "play" }
            else if !libraries {
                restoreKey = TVShelves.playbackFocus(fromHero: launchedFromHero,
                    hasHero: selected != nil || !continuing.isEmpty || !recent.isEmpty,
                    origin: origin, continuing: continuing, recent: recent)
            }
            launchedFromHero = false
        }
        .task(id: restoreKey) {
            guard let key = restoreKey else { return }
            defer { if !Task.isCancelled && restoreKey == key { restoreKey = nil } }
            // Let the new row enter the focus engine before requesting its button.
            await Task.yield()
            guard !Task.isCancelled, restoreKey == key, key == "hero" || selected == nil || origin == key || origin == nil,
                  !libraries, details == nil, session.presentation == nil else { return }
            // Resetting a whole scope can send an already focused card to the header
            // while its row is moving. Only ask for a reset if focus was lost.
            if focus == nil { resetHomeFocus(in: homeScope) }
            if focus != key { focus = key }
            // The focus engine can fall back to the first button during the
            // row transition. Do not redirect a viewer who chose another card.
            guard key != "hero" else { return }
            try? await Task.sleep(for: .milliseconds(120))
            guard !Task.isCancelled, restoreKey == key, origin == key,
                  focus == nil || focus == "hero", !libraries, details == nil,
                  session.presentation == nil else { return }
            focus = key
        }
        .onChange(of: libraries) { _, _ in details = nil; restoreKey = nil }
    }

    private var home: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let card = selected ?? continuing.first ?? recent.first {
                VStack(alignment: .leading, spacing: 10) {
                    Text(metadata(card)).font(.callout).foregroundStyle(.white.opacity(0.88))
                    Text(card.title).font(.system(size: 92, weight: .bold))
                        .lineLimit(1).minimumScaleFactor(0.55)
                    Button {
                        play(card, resume: card.resume, fromHero: true)
                    } label: {
                        Label(card.resume ? "Resume" : "Play", systemImage: "play.fill")
                            .font(.headline)
                    }
                    .systemLabel()
                    .focused($focus, equals: "hero")
                    .prefersDefaultFocus(restoreKey == "hero", in: homeScope)
                    .onMoveCommand { direction in
                        // The library button is diagonally above Play, outside its focus beam.
                        switch direction {
                        case .up: focusLibraries()
                        case .down: focus = problem == nil ? origin : "retry"
                        default: break
                        }
                    }
                    .onPlayPauseCommand { play(card, resume: card.resume, fromHero: true) }
                }
                .padding(.top, 24)
                .frame(maxWidth: .infinity, minHeight: 270, alignment: .leading)
            }
            if loading && continuing.isEmpty && recent.isEmpty {
                HStack(spacing: 24) {
                    ProgressView()
                    Text(session.awaitingFolderIndex ? "Checking libraries…" : "Loading Home…")
                }.frame(maxWidth: .infinity)
            } else if let problem {
                VStack(alignment: .leading, spacing: 30) {
                    Text(problem).font(.callout)
                    HStack(spacing: 32) {
                        Button("Try Again") {
                            if continuing.isEmpty && recent.isEmpty {
                                Task { await session.refresh() }
                            } else { revision += 1 }
                        }
                        .systemLabel().focused($focus, equals: "retry")
                        .onAppear {
                            if !libraries && continuing.isEmpty && recent.isEmpty && mayFocusFirstCard() {
                                focus = "retry"
                            }
                        }
                        Button("Browse Libraries") { session.cancelUpdateRestore(); libraries = true }.systemLabel()
                    }
                }
            } else if continuing.isEmpty && recent.isEmpty {
                Button("Browse Libraries") { session.cancelUpdateRestore(); libraries = true }.systemLabel()
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    shelf("Continue Watching", cards: continuing, wide: true)
                    shelf("Recently Added", cards: recent, wide: false)
                }
            }
            .padding(.trailing, -180)
        }
        .focusScope(homeScope)
        .disabled(details != nil)
        .background {
            if let card = selected ?? continuing.first ?? recent.first {
                backdrop(card)
            }
        }
    }

    private func backdrop(_ card: TVCard) -> some View {
        ZStack {
            Color.black
            TVPicture(artwork: artwork, id: card.id, wide: true)
            LinearGradient(colors: [.black.opacity(0.88), .black.opacity(0.12)], startPoint: .leading, endPoint: .trailing)
            LinearGradient(colors: [.clear, .black.opacity(0.94)], startPoint: .top, endPoint: .bottom)
        }
        .tvBackdrop()
        .allowsHitTesting(false)
    }

    @ViewBuilder private func shelf(_ title: String, cards: [TVCard], wide: Bool) -> some View {
        if !cards.isEmpty {
            Text(title).font(.headline)
            ScrollView(.horizontal) {
                LazyHStack(spacing: 32) {
                    ForEach(cards) { card in
                        let key = (wide ? "continue:" : "recent:") + card.id
                        Button {
                            origin = key
                            session.cancelUpdateRestore()
                            details = card
                        } label: {
                            tile(card, wide: wide, focused: focus == key)
                        }
                        .buttonStyle(.plain)
                        .focusEffectDisabled()
                        .focused($focus, equals: key)
                        .prefersDefaultFocus(restoreKey.map { $0 == key } ?? origin.map { $0 == key } ??
                            (card.id == cards.first?.id && (wide || continuing.isEmpty)), in: homeScope)
                        .onChange(of: focus == key) { _, active in
                            if active { selected = card; origin = key }
                        }
                        .onPlayPauseCommand { play(card, resume: card.resume) }
                        .accessibilityLabel(card.title)
                    }
                }
                .padding(.leading, 34).padding(.trailing, 180).padding(.vertical, 24)
            }
            .frame(height: wide ? 282 : 434)
            .focusSection()
        }
    }

    private func tile(_ card: TVCard, wide: Bool, focused: Bool) -> some View {
        ZStack(alignment: .bottomLeading) {
            Color(white: 0.15)
            if !wide { Text(card.title).font(.headline).lineLimit(3).padding(22) }
            TVPicture(artwork: artwork, id: card.id, enabled: card.hasImage)
            if wide {
                LinearGradient(colors: [.clear, .black.opacity(0.92)], startPoint: .center, endPoint: .bottom)
                Text(card.title).font(.headline).lineLimit(1).padding(22)
                GeometryReader { bounds in
                    Color.mint.frame(width: bounds.size.width * CGFloat(card.progress), height: 8)
                }.frame(height: 8)
            }
        }
        .foregroundStyle(.white)
        .frame(width: wide ? 400 : 245, height: wide ? 225 : 368)
        .clipShape(RoundedRectangle(cornerRadius: 16))
        .overlay(RoundedRectangle(cornerRadius: 16).stroke(.white, lineWidth: focused ? 7 : 0))
        .scaleEffect(focused ? 1.04 : 1)
    }

    private func metadata(_ card: TVCard) -> String {
        var fields = [card.subtitle].compactMap { $0 }
        if let seconds = card.duration, seconds > 0 {
            let minutes = Int(ceil((seconds - (card.resume ? card.position : 0)) / 60))
            fields.append("\(minutes) min" + (card.resume ? " left" : ""))
        }
        return fields.joined(separator: "   ·   ")
    }

    private struct FilmRows: Decodable { let items: [TVCard.Latest.Entry] }

    private func enrich(_ card: TVCard) async {
        guard let id = await artwork.choose(card.id), !Task.isCancelled,
              let row = await connection.requestData(["action": "row", "id": id], as: FilmRows.self)?.items.first,
              !Task.isCancelled, var shown = details, shown.id == card.id else { return }
        shown.overview = row.overview ?? shown.overview
        shown.duration = row.duration ?? shown.duration
        if !removed.contains(card.id), !continuing.contains(where: { $0.id == card.id }),
           shown.position == card.position {
            shown.position = row.position ?? shown.position
        }
        details = shown
    }

    private func film(_ card: TVCard) -> some View {
        VStack(alignment: .leading, spacing: 24) {
            Spacer()
            Text(metadata(card)).font(.headline)
            Text(card.title).font(.system(size: 92, weight: .bold)).lineLimit(2).minimumScaleFactor(0.6)
            Text(card.overview ?? "").lineLimit(3, reservesSpace: true)
                .frame(maxWidth: 960, alignment: .leading)
            if let problem { Text(problem).font(.callout) }
            HStack(spacing: 32) {
                Button(card.resume ? "Resume" : "Play") { play(card, resume: card.resume) }
                    .focused($focus, equals: "play")
                if card.resume {
                    Button("Play from Beginning") { play(card, resume: false) }
                }
                Button("Back") { closeDetails() }
            }
            .systemLabel().disabled(opening)
            Spacer().frame(height: 80)
        }
        .padding(48)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        .background { backdrop(card) }
        .onAppear { focus = "play" }
        .task(id: card.id) { await enrich(card) }
        .onPlayPauseCommand { play(card, resume: card.resume) }
    }

    private func closeDetails() {
        details = nil
        if !libraries { focus = origin }
    }

    private func play(_ card: TVCard, resume: Bool, fromHero: Bool = false) {
        guard !opening, session.presentation == nil else { return }
        session.cancelUpdateRestore()
        opening = true
        let before = session.opens
        let wasDetail = details != nil
        let policy = session.policies
        let inLibrary = libraries
        Task {
            defer { opening = false }
            let wanted = {
                session.opens == before && session.user != nil && session.policies == policy &&
                    inLibrary == libraries && (wasDetail ? details?.id == card.id : details == nil)
            }
            guard let id = await artwork.choose(card.id) else {
                if wanted() { problem = "This title is no longer available." }
                return
            }
            guard wanted() else { return }
            launchedFromHero = fromHero
            await session.playChosen(id, from: resume ? card.position : 0, resumes: resume, wanted: wanted) {
                problem = $0
            }
            if session.presentation == nil { launchedFromHero = false }
        }
    }

    private func updateShelves(previous: Set<String>, continuing rows: [TVCard], recent films: [TVCard]) {
        let shelves = TVShelves(previous: previous, continuing: rows, recent: films, removed: removed)
        let oldIndex = continuing.firstIndex { "continue:" + $0.id == origin }
        removed = shelves.removed
        continuing = shelves.continuing
        recent = shelves.recent
        if let card = details { details = shelves.details(for: card) }
        selected = origin.flatMap { shelves.returnCard(for: $0) } ?? shelves.banner(for: selected?.id)
        if let selected, !libraries, origin != nil {
            let key = (rows.contains { $0.id == selected.id } ? "continue:" : "recent:") + selected.id
            // Reordering the paused film also replaces its focusable view, even
            // when its key survives. Reapply focus after the row has laid out.
            let moved = oldIndex != continuing.firstIndex { "continue:" + $0.id == key }
            if origin != key || moved {
                let wasOnCard = focus == origin || focus == nil
                origin = key
                if details == nil && wasOnCard && restoreKey != "hero" { restoreKey = key }
            }
        }
    }

    private func load() async {
        loading = true
        problem = nil
        let first = continuing.isEmpty && recent.isEmpty
        let previous = Set(continuing.map(\.id))
        let data = await connection.ask(library: ["browse": ["node": "jellyfin.continue"]])
        guard !Task.isCancelled else { return }
        // When every recent film was also in Continue, the filtered recent row
        // is empty. Keep the old buttons until we have their replacements.
        var pendingRows: [TVCard]?
        if let page = data.flatMap({ try? JSONDecoder().decode(TVCard.ContinuePage.self, from: $0) }) {
            if !first && page.cards.isEmpty && recent.isEmpty {
                pendingRows = page.cards
            } else {
                updateShelves(previous: previous, continuing: page.cards, recent: recent)
                if first { focusFirstCard() }
            }
        } else { problem = "Could not load Continue Watching." }
        let latest = await connection.requestData(["action": "recent", "browse": true, "films": true], as: TVCard.Latest.self)
        guard !Task.isCancelled else { return }
        if let latest, latest.filmsMissing != true {
            updateShelves(previous: previous, continuing: pendingRows ?? continuing, recent: latest.cards)
        } else {
            if let pendingRows { updateShelves(previous: previous, continuing: pendingRows, recent: recent) }
            problem = "Could not load Recently Added."
        }
        if continuing.isEmpty && recent.isEmpty && (session.awaitingFolderIndex || problem != nil) {
            problem = "Could not check your libraries. Try again."
        }
        loading = false
        if problem != nil { await session.checkSignIn() }
        if !Task.isCancelled && first && continuing.isEmpty { focusFirstCard() }
    }

    private func focusFirstCard() {
        guard !libraries, details == nil, mayFocusFirstCard(),
              let first = continuing.first ?? recent.first else { return }
        let key = (continuing.isEmpty ? "recent:" : "continue:") + first.id
        selected = first
        origin = key
        focus = key
    }
}
