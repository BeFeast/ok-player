import AppKit
import SwiftUI

/// The grid stays mounted under a detail card, including during playback.
struct LocalCatalogView: View {
    @Bindable var catalog: LocalCatalog
    let library: JellyfinLibrary
    let play: (MediaSource, Double?) -> Void
    var enqueue: ((MediaSource) -> Void)? = nil
    let inspect: (JellyfinTitle) -> Void
    var playlists: SavedPlaylistsModel? = nil

    private var picker: PlaylistVideoSelection? {
        guard !catalog.privateSession, let playlists, !playlists.isPrivate else { return nil }
        return playlists.localSelection
    }

    private var picks: [PlaylistVideoPick] {
        if catalog.browsingLink { return catalog.links.items.map(PlaylistVideoPick.init) }
        let links = catalog.showsLinks ? catalog.links.cards.compactMap(\.playlistPick) : []
        return links + catalog.visibleItems.map(PlaylistVideoPick.init)
    }

    var body: some View {
        VStack(spacing: 8) {
            if let problem = catalog.problem {
                Label(problem, systemImage: "exclamationmark.circle")
                    .foregroundStyle(PaletteRole.danger.swiftUI).padding(.horizontal)
            }
            ZStack(alignment: .top) {
                grid
                    .opacity(catalog.selection == nil ? 1 : 0)
                    .accessibilityHidden(catalog.selection != nil)
                    .disabled(catalog.selection != nil)
                    .allowsHitTesting(catalog.selection == nil)
                if let item = catalog.selection {
                    details(item).id(item.id)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(WindowDragBackground())
        .background(PaletteRole.canvas.swiftUI)
        .foregroundStyle(PaletteRole.text.swiftUI)
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self) { catalog.gridControls?($0) }
        .sheet(isPresented: $catalog.managingFolders) { CatalogFolders(catalog: catalog) }
        .onAppear { if !catalog.loaded { catalog.refresh() } }
        .onChange(of: catalog.links.levels.last?.path) { _, _ in picker?.stop() }
        .onChange(of: catalog.shelf) { _, _ in picker?.stop() }
    }

    private var grid: some View {
        let rows = catalog.visibleItems
        let years = Set(catalog.items.compactMap(\.year)).sorted(by: >)
        let editions = Dictionary(grouping: rows.compactMap(\.filmHint), by: { $0 }).mapValues(\.count)
        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                TextField("Find a title or file", text: $catalog.query)
                    .textFieldStyle(.roundedBorder)
                    .browserFindTarget(.local)
                    .accessibilityLabel("Search videos on this Mac")
                    .accessibilityIdentifier("catalog.search")
                Button(action: catalog.refresh) { Image(systemName: "arrow.clockwise") }
                    .buttonStyle(.plain).accessibilityLabel("Refresh folders")
                    .disabled(catalog.busy).help("Scan folders again")
                if !catalog.privateSession {
                    HistoryButton("catalog-folders", action: catalog.manageFolders) {
                        Label("Folders", systemImage: "folder").fixedSize()
                    }.buttonStyle(.link).accessibilityIdentifier("catalog.folders")
                }
            }
            HStack {
                Picker("Videos", selection: $catalog.shelf) {
                    ForEach(LocalCatalog.Shelf.allCases, id: \.self) { shelf in
                        Text(shelf.rawValue).tag(shelf)
                    }
                }.labelsHidden().pickerStyle(.segmented).fixedSize()
                Spacer(minLength: 2)
                if !years.isEmpty {
                    Picker("Year", selection: $catalog.year) {
                        Text("Any year").tag(nil as Int?)
                        ForEach(years, id: \.self) { year in Text(String(year)).tag(Optional(year)) }
                    }.labelsHidden().fixedSize()
                }
                if catalog.busy { ProgressView().controlSize(.small) }
            }
            if let warning = catalog.folderWarning {
                HStack(alignment: .top) {
                    ScrollView {
                        Label(warning, systemImage: "exclamationmark.triangle")
                            .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
                            .fixedSize(horizontal: false, vertical: true)
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 86)
                    // Take the height of the text, not all of the allowance.
                    .fixedSize(horizontal: false, vertical: true)
                    .scrollBounceBehavior(.basedOnSize)
                    if !catalog.privateSession {
                        Button("Review Folders", action: catalog.manageFolders).buttonStyle(.link)
                    }
                    Button("Refresh", action: catalog.refresh).disabled(catalog.busy)
                }
            }
            if let playlists, let picker, picker.picking || !picks.isEmpty {
                PlaylistVideoControls(selection: picker, playlists: playlists, width: 550, prefix: "catalog.videos") {
                    playlists.addVideos(picker, picker.ordered(in: picks),
                                        catalog.links.levels.last?.name ?? catalog.shelf.rawValue, $0)
                }
            }
            if catalog.browsingLink {
                LinkedFolderView(links: catalog.links, catalog: catalog, play: { play($0, nil) }, enqueue: enqueue,
                                 picker: picker)
            } else if rows.isEmpty && !catalog.showsLinks {
                empty
            } else {
                ScrollView {
                    if catalog.showsLinks {
                        LinkedFoldersRow(links: catalog.links, catalog: catalog, play: { play($0, nil) },
                                         picker: picker, picks: { picks })
                            .padding(.bottom, 14)
                        if let problem = catalog.links.problem {
                            Label(problem, systemImage: "exclamationmark.triangle")
                                .foregroundStyle(PaletteRole.textMuted.swiftUI)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        if !rows.isEmpty {
                            Text("Videos").font(.headline).accessibilityAddTraits(.isHeader)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        } else if !catalog.busy {
                            emptyShelf
                        }
                    }
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 154, maximum: 240), spacing: 16, alignment: .top)],
                              alignment: .leading, spacing: 22) {
                        ForEach(rows) { item in
                            tile(item, showVersion: item.filmHint.map { editions[$0, default: 0] > 1 } ?? false)
                        }
                    }
                    .padding(.vertical, 4)
                    .background(WindowDragBackground())
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .padding(.horizontal, 20).padding(.vertical, 10)
    }

    /// Say why a tab is empty right where the way to more films is.
    private var emptyShelf: some View {
        VStack(spacing: 8) {
            Text(catalog.shelf == .movies ? "No movies on this Mac" :
                 catalog.shelf == .series ? "No series on this Mac" : "No videos on this Mac").font(.title3.bold())
            Text("Open a linked folder to watch from it, or add it to the library to list its videos here.")
                .foregroundStyle(PaletteRole.textMuted.swiftUI).multilineTextAlignment(.center)
            if !catalog.items.isEmpty {
                Button("Show All Files") { catalog.shelf = .files }.padding(.top, 4)
            }
        }.frame(maxWidth: .infinity).padding(.top, 48)
    }

    private var empty: some View {
        VStack(spacing: 12) {
            if !catalog.busy {
                Image(systemName: "folder").font(.largeTitle).foregroundStyle(.secondary)
                if catalog.folders.isEmpty {
                    Text("No folders connected").font(.title3.bold())
                    if !catalog.privateSession {
                        Text("Include videos you haven’t played yet in Library and Search.")
                            .foregroundStyle(.secondary).multilineTextAlignment(.center)
                        Button("Choose a Folder…", action: catalog.manageFolders)
                            .buttonStyle(.borderedProminent)
                    }
                } else {
                    Text("No matching videos").font(.title3.bold())
                    if !catalog.items.isEmpty {
                        Button("Show All Files") {
                            catalog.query = ""
                            catalog.year = nil
                            catalog.shelf = .files
                        }
                    }
                }
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func tile(_ item: LocalCatalogItem, showVersion: Bool) -> some View {
        let pick = PlaylistPickCard(selection: picker, row: PlaylistVideoPick(item), rows: { picks })
        return pick.decorate(Button { pick.activate { catalog.select(item) } } label: {
            VStack(alignment: .leading, spacing: 6) {
                LocalCover(item: item, catalog: catalog, iconWithoutFrame: item.path.hasPrefix("/Volumes/"))
                Text(item.title).font(.headline).lineLimit(1)
                if showVersion {
                    Text(item.filename).font(.caption).lineLimit(1).truncationMode(.middle)
                        .foregroundStyle(.secondary)
                }
                Text([item.year.map { String($0) }, item.isOffline ? "Unavailable" : catalog.mark(for: item)?.label ?? catalog.place(of: item)]
                    .compactMap { $0 }.joined(separator: " · "))
                    .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI).lineLimit(1)
            }.contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("catalog.video")
        .historyBounds("tile:" + item.path, action: { pick.activate { catalog.select(item) } })
        .help(item.filename))
        .contextMenu {
            pick.menu
            if !pick.picking {
                Button("Watch Now") { start(item) }
                if let enqueue { Button("Play Next") { catalog.open(item, perform: enqueue) } }
                Button("Show Details") { catalog.select(item) }
                Button("Show in Finder") { reveal(item) }
                Button("Copy Path") { LocalFilePath.copy(item.source) }
                if catalog.previews[item.path]?.failed == true {
                    Button("Retry Preview") { catalog.retryPreview(item) }
                }
            }
        }
    }

    private func reveal(_ item: LocalCatalogItem) {
        // Revalidate the grant on the folder worker, just as playback does.
        catalog.open(item) { source in
            LocalFilePath.reveal(source.location)
        }
    }

    private func start(_ item: LocalCatalogItem, preview: Bool = false) {
        catalog.open(item) { source in
            let start = preview ? catalog.mark(for: item)?.previewFrom : nil
            catalog.select(nil)
            play(source, start)
        }
    }

    private func details(_ item: LocalCatalogItem) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 15) {
                Button { catalog.select(nil) } label: {
                    Label("Back to Library", systemImage: "chevron.left")
                }.buttonStyle(.link)
                HStack(alignment: .top, spacing: 18) {
                    if let bytes = catalog.details?.poster, let image = NSImage(data: bytes) {
                        Image(nsImage: image).resizable().scaledToFit()
                            .frame(maxWidth: 138, maxHeight: 200)
                            .clipShape(RoundedRectangle(cornerRadius: 10))
                    } else {
                        VStack {
                            LocalCover(item: item, catalog: catalog)
                            if catalog.previews[item.path]?.failed == true {
                                Button("Retry Preview") { catalog.retryPreview(item) }.buttonStyle(.link)
                            }
                        }.frame(maxWidth: 168)
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        Text(item.title).font(.title.bold()).lineLimit(3)
                        if let year = item.year { Text(String(year)).foregroundStyle(.secondary) }
                        if let path = LocalFilePath.display(item.source) {
                            Text(verbatim: path).font(.callout).foregroundStyle(.secondary)
                                .lineLimit(nil).fixedSize(horizontal: false, vertical: true)
                                .textSelection(.enabled).help(path)
                                .accessibilityLabel("Path")
                                .accessibilityValue(path)
                                .accessibilityIdentifier("catalog.path")
                            HStack(spacing: 14) {
                                Button("Show in Finder") { reveal(item) }
                                    .disabled(catalog.busy)
                                    .accessibilityIdentifier("catalog.reveal")
                                Button("Copy Path") { LocalFilePath.copy(item.source) }
                                    .accessibilityIdentifier("catalog.copy-path")
                            }.buttonStyle(.link)
                        }
                        if let mark = catalog.mark(for: item) {
                            Text(LocalEditionText.caption(mark)).font(.callout).monospacedDigit()
                        }
                    }
                    Spacer(minLength: 0)
                }
                HStack {
                    HistoryButton("play:" + item.path, action: { start(item) }) { Label("Watch Now", systemImage: "play.fill") }
                        .buttonStyle(.borderedProminent).accessibilityIdentifier("catalog.play")
                    if let enqueue {
                        Button { catalog.open(item, perform: enqueue) } label: {
                            Label("Play Next", systemImage: "plus")
                        }
                    }
                    if catalog.busy { ProgressView().controlSize(.small) }
                }.controlSize(.large).disabled(catalog.busy)
                if let mark = catalog.mark(for: item), let main = mark.resumeFrom, let preview = mark.previewFrom {
                    ResumeChoices(main: main, preview: preview, resume: { start(item) },
                                  show: { start(item, preview: true) })
                }
                LocalEditions(item: item, catalog: catalog, library: library, start: { start($0) }, inspect: inspect)
                if let details = catalog.details {
                    if !details.overview.isEmpty { Text(details.overview).textSelection(.enabled) }
                    if !details.cast.isEmpty {
                        Text("Cast").font(.headline)
                        Text(details.cast.joined(separator: " · "))
                    }
                    Text("Cinemeta · MetaHub").font(.caption).foregroundStyle(.secondary)
                } else if !catalog.privateSession, let title = item.lookupTitle {
                    Button { catalog.loadDetails(for: item) } label: {
                        Label("Look up “\(title)” on Cinemeta", systemImage: "cloud")
                    }.buttonStyle(.link).disabled(catalog.busy)
                }
            }.frame(maxWidth: .infinity, alignment: .leading).padding(24)
        }
    }
}

struct LocalCover: View {
    let item: LocalCatalogItem
    let catalog: LocalCatalog
    /// Frames are never read from a server, so a film there has no preview to miss.
    var iconWithoutFrame = false

    var body: some View {
        Rectangle().fill(PaletteRole.surfaceRaised.swiftUI)
            .aspectRatio(16.0 / 9.0, contentMode: .fit)
            .overlay {
                let preview = catalog.previews[item.path]
                if catalog.privateSession || (iconWithoutFrame && preview?.failed == true) {
                    Image(systemName: item.kind == .episode ? "tv" : "film")
                        .font(.title).foregroundStyle(.secondary)
                } else if let frame = preview?.image {
                    Image(decorative: frame, scale: 1).resizable().scaledToFill()
                        .historyBounds("local-poster:" + item.path)
                } else if preview?.failed == true {
                    Label("No preview", systemImage: "photo.badge.exclamationmark")
                        .font(.caption).foregroundStyle(.secondary)
                } else if catalog.waitsForFilm(item) {
                    Image(systemName: item.kind == .episode ? "tv" : "film")
                        .font(.title).foregroundStyle(.secondary)
                } else {
                    VStack(spacing: 5) {
                        ProgressView().controlSize(.small)
                        Text("Loading preview…").font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            .overlay(alignment: .bottom) {
                if let mark = catalog.mark(for: item), mark.state == .progress {
                    WatchedBar(fraction: mark.progress)
                        .padding(.horizontal, 7).padding(.bottom, 6)
                        .shadow(color: .black.opacity(0.35), radius: 1)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 10))
            .onAppear { catalog.showPreview(item) }
            .onDisappear { catalog.hidePreview(item) }
    }
}

private struct CatalogFolders: View {
    @Bindable var catalog: LocalCatalog

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Folders on this Mac").font(.title2.bold())
            Text("Library and Search include videos in these folders and their subfolders. Removing a folder leaves its files and History intact.")
                .fixedSize(horizontal: false, vertical: true).foregroundStyle(.secondary)
            if let problem = catalog.problem {
                Text(problem).foregroundStyle(PaletteRole.danger.swiftUI)
            }
            if let candidate = catalog.candidateFolder {
                Text("Online descriptions for \(catalog.candidateName ?? candidate.lastPathComponent)?").font(.headline)
                Text("On request, Cinemeta receives the suggested title only. The year is checked on this Mac. MetaHub receives the matching catalog ID for artwork. Files and paths stay on this Mac.")
                    .fixedSize(horizontal: false, vertical: true)
                HStack {
                    Button("Cancel", action: catalog.cancelCandidate).keyboardShortcut(.cancelAction)
                    Spacer()
                    HistoryButton("catalog-local", action: { add(candidate, online: false) }) { Text("Keep Local") }
                        .keyboardShortcut(.defaultAction)
                    Button("Allow") { add(candidate, online: true) }
                }
            } else {
                if !catalog.folders.isEmpty {
                    ScrollView {
                        VStack(spacing: 13) {
                            ForEach(catalog.folders) { folder in
                                HStack(alignment: .top) {
                                    VStack(alignment: .leading, spacing: 5) {
                                        Text(folder.name).font(.headline)
                                        Text(verbatim: folder.path).font(.caption)
                                            .fixedSize(horizontal: false, vertical: true)
                                            .textSelection(.enabled).foregroundStyle(.secondary)
                                        if folder.pending == true {
                                            Text("Waiting for this disk or server…").foregroundStyle(.secondary)
                                        } else if !folder.available {
                                            Text("Unavailable").foregroundStyle(PaletteRole.danger.swiftUI)
                                        } else if folder.partial == true {
                                            Text("Only part of this folder could be listed.")
                                                .foregroundStyle(PaletteRole.danger.swiftUI)
                                            Text(LocalCatalog.partialHelp).font(.caption)
                                                .fixedSize(horizontal: false, vertical: true)
                                                .foregroundStyle(.secondary)
                                            Button("Refresh") { catalog.refresh() }
                                                .controlSize(.small).disabled(catalog.busy)
                                                .accessibilityIdentifier("catalog.recheck")
                                        }
                                        if let skipped = folder.skipped, skipped > 0 {
                                            Text(skipped == 1 ? "1 subfolder belongs to another user and is skipped."
                                                 : "\(skipped) subfolders belong to another user and are skipped.")
                                                .font(.caption).foregroundStyle(.secondary)
                                                .fixedSize(horizontal: false, vertical: true)
                                        }
                                        Toggle("Online descriptions", isOn: Binding(
                                            get: { folder.online },
                                            set: { catalog.setOnline($0, for: folder) }
                                        )).toggleStyle(.switch).controlSize(.small).disabled(catalog.busy)
                                    }
                                    Spacer()
                                    Button("Remove") { catalog.remove(folder) }.disabled(catalog.busy)
                                }
                            }
                        }.padding(.trailing, 8)
                    }.frame(height: min(220, CGFloat(catalog.folders.count) * 100))
                    Text("Online descriptions send the suggested title to Cinemeta only when you ask. Artwork uses the catalog ID on MetaHub.")
                        .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
                HStack {
                    Button { chooseFolder() } label: { Label("Add Folder…", systemImage: "plus") }
                        .accessibilityIdentifier("catalog.add").disabled(catalog.busy)
                    if catalog.busy { ProgressView().controlSize(.small) }
                    Spacer()
                    HistoryButton("catalog-done", action: { catalog.managingFolders = false }) { Text("Done") }
                        .keyboardShortcut(.defaultAction)
                }
            }
        }
        .disabled(catalog.privateSession)
        .padding(24).frame(width: 434)
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self) { catalog.folderControls?($0) }
    }

    private func add(_ url: URL, online: Bool) {
        guard !catalog.privateSession else { return }
        catalog.candidateFolder = nil
        catalog.add(url, online: online)
    }

    @MainActor private func chooseFolder() {
        guard let window = NSApp.keyWindow, !catalog.privateSession else { return }
        var configuration = OpenPanelConfiguration.folders
        configuration.allowsMultipleSelection = false
        configuration.present(on: window, prompt: "Add Folder", open: catalog.selectedFolders)
    }
}
