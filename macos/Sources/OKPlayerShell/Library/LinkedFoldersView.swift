import AppKit
import SwiftUI

extension LinkCard {
    var playlistPick: PlaylistVideoPick? {
        guard state == .ready, isVideo, let target else { return nil }
        return PlaylistVideoPick(id: id, title: link.name, source: .saved(.local(path: target)))
    }
}

/// Links stand in their own row above the videos.
struct LinkedFoldersRow: View {
    let links: LinkedFolders
    let catalog: LocalCatalog
    let play: (MediaSource) -> Void
    var picker: PlaylistVideoSelection? = nil
    var picks: () -> [PlaylistVideoPick] = { [] }

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            Text(links.cards.contains(where: \.isVideo) ? "Links" : "Linked folders").font(.headline)
                .accessibilityAddTraits(.isHeader)
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 270), spacing: 12)],
                      alignment: .leading, spacing: 10) {
                ForEach(links.cards) { card in
                    LinkCardView(card: card, links: links, catalog: catalog, play: play,
                                 pick: PlaylistPickCard(selection: picker, row: card.playlistPick, rows: picks))
                }
            }
        }
    }
}

private struct LinkCardView: View {
    let card: LinkCard
    let links: LinkedFolders
    let catalog: LocalCatalog
    let play: (MediaSource) -> Void
    let pick: PlaylistPickCard

    var body: some View {
        HStack(spacing: 10) {
            pick.decorate(Button { pick.activate(or: activate) } label: {
                HStack(spacing: 10) {
                    Image(systemName: card.isVideo ? "film" : "folder").font(.title2)
                        .foregroundStyle(card.state == .ready ? PaletteRole.accent.swiftUI : PaletteRole.textMuted.swiftUI)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(card.link.name).font(.headline).lineLimit(1).truncationMode(.middle)
                        Text(card.caption).font(.callout).lineLimit(1)
                            .foregroundStyle(PaletteRole.textMuted.swiftUI)
                    }
                    Spacer(minLength: 0)
                    if card.state == .ready {
                        Image(systemName: "arrow.up.right").foregroundStyle(PaletteRole.accent.swiftUI)
                            .accessibilityHidden(true)
                    }
                }.contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(card.link.name), link, \(card.caption)")
            .accessibilityIdentifier("catalog.link"))
            if card.state == .offline && !pick.picking {
                Button("Retry") { links.check(card.link, asked: true) }.buttonStyle(.link)
                    .accessibilityIdentifier("catalog.link-retry")
            }
        }
        .padding(.horizontal, 12).padding(.vertical, 10)
        .background(PaletteRole.surface.swiftUI, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(PaletteRole.borderSubtle.swiftUI))
        .help([card.link.path, card.target ?? card.link.target].compactMap { $0 }.joined(separator: "\n→ "))
        .contextMenu {
            pick.menu
            if !pick.picking {
                Button(card.isVideo ? "Watch Now" : "Open", action: activate).disabled(card.state != .ready)
                if !card.isVideo, !card.inLibrary, !catalog.privateSession {
                    Button("Add to Library…") { catalog.addLinked(card.target, name: card.link.name) }
                        .disabled(card.state != .ready || catalog.busy)
                }
                Button("Show Link in Finder") { LocalFilePath.reveal(card.link.path) }
            }
        }
    }

    private func activate() {
        guard card.state == .ready else { return links.check(card.link, asked: true) }
        if card.isVideo, let target = card.target { links.confirm(target, perform: play) } else { links.open(card) }
    }
}

/// One level of a linked folder. Looking inside adds nothing to the library.
struct LinkedFolderView: View {
    let links: LinkedFolders
    let catalog: LocalCatalog
    let play: (MediaSource) -> Void
    let enqueue: ((MediaSource) -> Void)?
    var picker: PlaylistVideoSelection? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 14) {
                Button(action: links.back) {
                    Label(links.levels.dropLast().last?.name ?? catalog.shelf.rawValue, systemImage: "chevron.left").lineLimit(1)
                }.buttonStyle(.link).accessibilityIdentifier("catalog.link-back")
                Spacer(minLength: 0)
                if links.loading && links.problem == nil { ProgressView().controlSize(.small) }
                if let level = links.levels.last, links.inLibrary(level.path) {
                    Text("In Library").foregroundStyle(.secondary)
                } else if !catalog.privateSession {
                    Button("Add to Library…") { catalog.addLinked(links.levels.last?.path, name: links.levels.last?.name) }
                        .disabled(links.loading || links.problem != nil || catalog.busy)
                        .accessibilityIdentifier("catalog.link-add")
                }
            }
            if let level = links.levels.last {
                Text(level.name).font(.title2.bold()).lineLimit(1).truncationMode(.middle)
                Text(verbatim: links.levels.count == 1 ? "\(links.opened?.link.path ?? "") → \(level.path)" : level.path)
                    .font(.caption).foregroundStyle(.secondary).lineLimit(2).textSelection(.enabled)
            }
            if let problem = links.problem ?? (links.partial ? "Some items in this folder could not be read." : nil) {
                HStack {
                    Label(problem, systemImage: "exclamationmark.triangle")
                    Button("Retry", action: links.reload).buttonStyle(.link)
                }.foregroundStyle(PaletteRole.textMuted.swiftUI)
            }
            ScrollViewReader { scroll in
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    if !links.subfolders.isEmpty {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 270), spacing: 12)],
                                  alignment: .leading, spacing: 10) {
                            ForEach(links.subfolders) { folder in
                                Button { links.open(folder) } label: {
                                    HStack(spacing: 10) {
                                        Image(systemName: "folder").foregroundStyle(PaletteRole.accent.swiftUI)
                                        Text(folder.name).lineLimit(1).truncationMode(.middle)
                                        Spacer(minLength: 0)
                                    }
                                    .padding(.horizontal, 12).padding(.vertical, 9)
                                    .background(PaletteRole.surface.swiftUI, in: RoundedRectangle(cornerRadius: 9))
                                    .contentShape(Rectangle())
                                }.buttonStyle(.plain).help(folder.name).accessibilityIdentifier("catalog.link-folder")
                                    .disabled(picker?.picking == true)
                            }
                        }
                    }
                    if !links.items.isEmpty {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 154, maximum: 240), spacing: 16, alignment: .top)],
                                  alignment: .leading, spacing: 22) {
                            ForEach(links.items) { item in tile(item) }
                        }
                    }
                    if !links.loading, links.problem == nil, !links.partial, links.subfolders.isEmpty, links.items.isEmpty {
                        Text("No videos in this folder").foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity).padding(.top, 40)
                    }
                }.padding(.vertical, 4).background(WindowDragBackground())
            }
            .onChange(of: links.subfolders, initial: true) { _, folders in
                guard let landing = links.landing, folders.contains(where: { $0.path == landing }) else { return }
                // The lazy grid lays its rows out before it can scroll to one.
                DispatchQueue.main.async { scroll.scrollTo(landing, anchor: .center) }
            }
            }.frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func tile(_ item: LocalCatalogItem) -> some View {
        let pick = PlaylistPickCard(selection: picker, row: PlaylistVideoPick(item),
                                   rows: { links.items.map(PlaylistVideoPick.init) })
        return pick.decorate(Button { pick.activate { links.confirm(item.path, perform: play) } } label: {
            VStack(alignment: .leading, spacing: 6) {
                LocalCover(item: item, catalog: catalog, iconWithoutFrame: true)
                Text(item.title).font(.headline).lineLimit(1)
                // Two copies of one film differ only in their file names.
                if links.items.contains(where: { $0.title == item.title && $0.path != item.path }) {
                    Text(item.filename).font(.callout).lineLimit(2).truncationMode(.middle)
                }
                Text([item.year.map { String($0) }, catalog.mark(for: item)?.label ?? links.opened?.place]
                    .compactMap { $0 }.joined(separator: " · "))
                    .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
            }.contentShape(Rectangle())
        }
        .buttonStyle(.plain).help(item.filename).accessibilityIdentifier("catalog.link-video"))
        .contextMenu {
            pick.menu
            if !pick.picking {
                Button("Watch Now") { links.confirm(item.path, perform: play) }
                if let enqueue { Button("Play Next") { links.confirm(item.path, perform: enqueue) } }
                Button("Show in Finder") { links.confirm(item.path) { LocalFilePath.reveal($0.location) } }
                Button("Copy Path") { LocalFilePath.copy(item.source) }
            }
        }
    }
}
