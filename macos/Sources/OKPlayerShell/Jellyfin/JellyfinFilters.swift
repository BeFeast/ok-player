import SwiftUI

/// Show the three choices directly whenever the title row has room.
/// The compact menu contains actions, never another picker submenu.
struct JellyfinSortControls: View {
    let library: JellyfinLibrary

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 2) {
                ForEach(JellyfinLibrary.Order.allCases, id: \.self) { order in
                    let selected = order == library.order
                    Button { library.selectOrder(order) } label: {
                        Text(order.rawValue)
                            .font(.system(size: 12, weight: .medium))
                            .padding(.horizontal, 11).frame(height: 26)
                            .foregroundStyle((selected ? PaletteRole.text : .textMuted).swiftUI)
                            .background {
                                if selected { Capsule().fill(PaletteRole.surfaceRaised.swiftUI) }
                            }
                            .contentShape(Capsule())
                    }
                    .accessibilityAddTraits(selected ? .isSelected : [])
                    .accessibilityIdentifier("jellyfin.order." + order.key)
                    .help(orderExplanation(order))
                }
            }
            .buttonStyle(.plain).padding(3)
            .background(PaletteRole.surface.swiftUI, in: Capsule())
            .fixedSize()
            Menu {
                ForEach(JellyfinLibrary.Order.allCases, id: \.self) { order in
                    Button { library.selectOrder(order) } label: {
                        if order == library.order { Label(order.rawValue, systemImage: "checkmark") }
                        else { Text(order.rawValue) }
                    }
                }
            } label: {
                Label(library.order.rawValue, systemImage: "arrow.up.arrow.down")
            }
            .menuStyle(.borderlessButton).fixedSize()
            .help(orderExplanation(library.order))
        }
        .accessibilityElement(children: .contain).accessibilityLabel("Movie order")
    }

    private func orderExplanation(_ order: JellyfinLibrary.Order) -> String {
        switch order {
        case .year: "Newest release year first"
        case .shortest: "Least time left to watch first"
        case .title: "Alphabetical by library title"
        }
    }
}

struct JellyfinFilters: View {
    let library: JellyfinLibrary

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 12) {
                scopes(counts: true)
                Spacer(minLength: 8)
                genres
            }
            VStack(alignment: .leading, spacing: 7) {
                ViewThatFits(in: .horizontal) {
                    scopes(counts: true)
                    scopes(counts: false)
                }
                genres
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func scopes(counts: Bool) -> some View {
        HStack(spacing: counts ? 6 : 2) {
            ForEach(library.privateSession ? [JellyfinLibrary.Scope.all] : JellyfinLibrary.Scope.allCases, id: \.self) { scope in
                let selected = library.scope == scope
                let count = library.scopeCounts[scope.key]
                Button { library.selectScope(scope) } label: {
                    HStack(spacing: 6) {
                        if scope == .favorites { Image(systemName: selected ? "heart.fill" : "heart") }
                        Text(scope.rawValue).fontWeight(.medium)
                        if counts, let count {
                            Text(String(count)).font(.callout).monospacedDigit()
                                .foregroundStyle((selected ? PaletteRole.link : .textMuted).swiftUI)
                        }
                    }
                    .foregroundStyle((selected ? PaletteRole.text : .textMuted).swiftUI)
                    .padding(.horizontal, counts ? 11 : 8).frame(height: 29)
                    .background {
                        if selected { Capsule().fill(PaletteRole.accent.swiftUI.opacity(0.16)) }
                    }
                    .overlay {
                        if selected { Capsule().stroke(PaletteRole.accent.swiftUI.opacity(0.4)) }
                    }
                    .contentShape(Capsule())
                }
                .accessibilityLabel(scope.rawValue)
                .accessibilityValue(count.map { String($0) } ?? "")
                .accessibilityAddTraits(selected ? .isSelected : [])
                .accessibilityIdentifier("jellyfin.scope." + scope.key)
            }
        }
        .fixedSize().buttonStyle(.plain)
    }

    private var genres: some View {
        let filtered = !library.genre.isEmpty
        let byYear = library.shelf == .movies && library.year != nil
        let name = filtered ? library.genre : "All genres"
        return HStack(spacing: 10) {
            Menu {
                Button { library.selectGenre("") } label: {
                    if filtered { Text("All genres") }
                    else { Label("All genres", systemImage: "checkmark") }
                }
                Divider()
                ForEach(library.genres, id: \.self) { genre in
                    let text = genre + (library.genreCounts[genre].map { "   ·   \($0)" } ?? "")
                    Button { library.selectGenre(genre) } label: {
                        if genre == library.genre { Label(text, systemImage: "checkmark") }
                        else { Text(text) }
                    }
                    .disabled(library.genreCounts[genre] == 0 && genre != library.genre)
                }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "film.stack")
                    Text(name).lineLimit(1).truncationMode(.tail).frame(maxWidth: 170, alignment: .leading)
                    Image(systemName: "chevron.down").font(.caption2.bold())
                }
                .foregroundStyle((filtered ? PaletteRole.link : .text).swiftUI)
                .frame(height: 28).contentShape(Rectangle())
            }
            .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
            .accessibilityLabel("Genre").accessibilityValue(name).help(name)
            if library.shelf == .movies && (byYear || !library.years.isEmpty) {
                years
            }
            if filtered || byYear || library.scope != .all {
                Button { library.resetFilters() } label: {
                    Image(systemName: "xmark.circle.fill").font(.system(size: 15))
                        .foregroundStyle(PaletteRole.textMuted.swiftUI).frame(width: 22, height: 26)
                }
                .buttonStyle(.plain).help("Clear filters").accessibilityLabel("Clear filters")
            }
        }
    }

    private var years: some View {
        let label = library.year.map { String($0) } ?? "Any year"
        return Menu {
            Button { library.selectYear(nil) } label: {
                if library.year == nil { Label("Any year", systemImage: "checkmark") }
                else { Text("Any year") }
            }
            Divider()
            ForEach(library.years, id: \.self) { year in
                Button { library.selectYear(year) } label: {
                    if year == library.year { Label(String(year), systemImage: "checkmark") }
                    else { Text(String(year)) }
                }
            }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: "calendar")
                Text(label).monospacedDigit()
                Image(systemName: "chevron.down").font(.caption2.bold())
            }
            .foregroundStyle((library.year == nil ? PaletteRole.text : .link).swiftUI)
            .frame(height: 28).contentShape(Rectangle())
        }
        .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
        .accessibilityLabel("Release year").accessibilityValue(label)
        .accessibilityIdentifier("jellyfin.year").help("Filter by release year")
    }
}

/// The server order of a library list, beside its search or filter field.
/// Lists with an intrinsic order, such as seasons and albums, offer none.
struct JellyfinLibrarySortPicker: View {
    let library: JellyfinLibrary
    let page: JellyfinDirectory
    var compact = false

    var body: some View {
        let options = library.sortOptions(for: page)
        let shelved = library.cinema.byLength && CinemaOrder.hasShelves(library, page)
        if let current = page.sort, !options.isEmpty {
            Menu {
                ForEach(options, id: \.self) { sort in
                    Button {
                        if shelved { library.cinema.byLength = false }
                        library.selectSort(sort, for: page)
                    } label: {
                        if sort == current && !shelved { Label(sort.label, systemImage: "checkmark") }
                        else { Text(sort.label) }
                    }
                    .help(sort.explanation)
                }
            } label: {
                HStack(spacing: 6) {
                    if !compact { Image(systemName: "arrow.up.arrow.down") }
                    if !compact { Text(current.label).lineLimit(1) }
                    Image(systemName: "chevron.down").font(.caption2.bold())
                }
                .foregroundStyle(PaletteRole.text.swiftUI)
                .frame(height: 28).contentShape(Rectangle())
            }
            .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
            .accessibilityLabel("Sort order").accessibilityValue(current.label)
            .accessibilityIdentifier("jellyfin.librarySort").help(current.explanation)
        }
    }
}
