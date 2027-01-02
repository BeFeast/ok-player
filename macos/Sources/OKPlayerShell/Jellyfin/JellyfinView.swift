import Accessibility
import AppKit
import SwiftUI

struct JellyfinView: View {
    @Bindable var library: JellyfinLibrary
    let close: () -> Void
    let play: (MediaSource, Double) -> Void
    var quickConnectPasteboard: NSPasteboard? = nil
    var openSeparate: ((MediaSource) -> Void)? = nil
    var playingInCorner = false
    var catalog: LocalCatalog? = nil
    var inspectLocal: ((LocalCatalogItem) -> Void)? = nil
    var playlists: SavedPlaylistsModel? = nil
    private var quickConnectCopy: QuickConnectCopy { library.quickConnectCopy }
    @State private var withPassword = false
    @State private var allowLANHTTP = false
    @State private var password = ""
    @State private var showSyncConsent = false
    @State private var consentEpoch = -1

    private var plainHTTP: Bool {
        library.server.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().hasPrefix("http://")
    }

    private var login: some View {
        VStack(spacing: playingInCorner ? 8 : 15) {
            Spacer()
            if !playingInCorner {
                Image(systemName: "play.rectangle.on.rectangle")
                    .font(.system(size: 42, weight: .light)).foregroundStyle(PaletteRole.accent.swiftUI)
            }
            if let pairing = library.pairing {
                quickConnectCode(pairing)
                if pairing.browserURL != nil {
                    HistoryButton("jellyfin.quickConnect.open", action: { library.openQuickConnect(pairing) }) {
                        Label("Open in Browser", systemImage: "arrow.up.right.square")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent).controlSize(.large)
                    .accessibilityIdentifier("jellyfin.quickConnect.open")
                    .help("Open Jellyfin with this code filled in. Check the code before you authorize access.")
                    if library.browserFailed {
                        Text("Couldn’t open your browser. Try again or use Copy to enter the code manually.")
                            .foregroundStyle(PaletteRole.danger.swiftUI)
                            .multilineTextAlignment(.center)
                            .onAppear { AccessibilityNotification.Announcement("Couldn’t open your browser.").post() }
                    } else {
                        Text("Sign in if needed, check the code in Jellyfin, then choose Authorize.")
                            .multilineTextAlignment(.center)
                    }
                }
                Text("On another device, open your profile in Jellyfin, choose Quick Connect and enter this code.")
                    .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
                    .multilineTextAlignment(.center)
                HistoryButton("jellyfin.quickConnect.cancel", action: library.signOut) { Text("Cancel") }
            } else {
                Text("Your Jellyfin library").font(.title.weight(.semibold))
                Text(library.isConfiguredServer ? "Server configured on this Mac" : "Jellyfin server address")
                    .font(.callout).foregroundStyle(PaletteRole.textMuted.swiftUI)
                    .frame(maxWidth: .infinity, alignment: .leading)
                TextField("https://jellyfin.example.com", text: $library.server)
                    .accessibilityLabel("Jellyfin server address")
                    .onChange(of: library.server) { _, _ in
                        allowLANHTTP = false
                        library.clearLoginProblem()
                        if plainHTTP {
                            password = ""
                            withPassword = false
                        }
                    }
                    .disabled(library.busy)
                if plainHTTP {
                    Toggle("Allow HTTP on a trusted private network", isOn: $allowLANHTTP)
                    Text("Use HTTPS to sign in with a password. HTTP sends the pairing code, access token and video without encryption.")
                        .font(.caption).foregroundStyle(PaletteRole.textMuted.swiftUI)
                } else if withPassword {
                    TextField("Username", text: $library.username)
                    SecureField("Password", text: $password)
                }
                Button {
                    library.connect(password: withPassword && !plainHTTP ? password : nil, allowLANHTTP: allowLANHTTP)
                    password = ""
                } label: {
                    Text(withPassword && !plainHTTP ? "Sign In" : "Quick Connect").frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent).controlSize(.large)
                .keyboardShortcut(.defaultAction)
                .disabled(library.busy || library.server.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                          || (plainHTTP ? !allowLANHTTP : (withPassword && library.username.isEmpty)))
                if !plainHTTP {
                    Button(withPassword ? "Use Quick Connect" : "Use username and password") {
                        password = ""
                        library.clearLoginProblem()
                        withPassword.toggle()
                    }.buttonStyle(.link).disabled(library.busy)
                }
                if !plainHTTP && !library.privateSession && library.supportsSavedLogin {
                    Toggle("Keep me signed in on this Mac", isOn: $library.keepSignedIn)
                        .accessibilityIdentifier("jellyfin.keepSignedIn")
                        .disabled(library.busy)
                        .help("Save your Jellyfin session in Keychain. Sign Out removes it from this Mac.")
                } else if library.privateSession || plainHTTP {
                    Text(library.privateSession ? "Private Session won’t save this sign-in." :
                            "Use HTTPS to stay signed in after closing OK Player.")
                        .font(.caption).foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
            }
            if library.busy { ProgressView().controlSize(.small) }
            Spacer()
        }
        .textFieldStyle(.roundedBorder)
        .frame(maxWidth: 350)
    }

    private func quickConnectCode(_ pairing: JellyfinPairing) -> some View {
        HStack(spacing: 12) {
            Text(pairing.code).monospacedDigit().font(.largeTitle.bold()).textSelection(.enabled)
                .speechSpellsOutCharacters()
            HistoryButton("jellyfin.quickConnect.copy", action: {
                guard library.pairing == pairing else { return }
                quickConnectCopy.copy(pairing.code, to: quickConnectPasteboard ?? .general)
                let message = quickConnectCopy.copied ? "Quick Connect code copied." : "Could not copy Quick Connect code."
                AccessibilityNotification.Announcement(message).post()
                if !quickConnectCopy.copied { NSSound.beep() }
            }) {
                Label(quickConnectCopy.copied ? "Copied" : "Copy",
                      systemImage: quickConnectCopy.copied ? "checkmark" : "doc.on.doc")
                    .frame(minWidth: 58)
            }
            .controlSize(.small)
            .accessibilityIdentifier("jellyfin.quickConnect.copy")
            .accessibilityLabel("Copy Quick Connect code")
            .accessibilityValue(quickConnectCopy.copied ? "Copied" : "")
            .help("Copy the code on this Mac for up to one minute")
        }
        .onDisappear { quickConnectCopy.dismiss() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in
            quickConnectCopy.dismiss()
        }
    }

    @FocusState private var searching: Bool

    @State private var gridPlace: String?
    private var hasLibraries: Bool {
        library.user != nil && !library.applyingVisibility && !library.libraries.isEmpty
    }

    var body: some View {
        GeometryReader { space in
            let layout = JellyfinSidebarLayout(width: space.size.width, height: space.size.height,
                                               count: library.libraries.count)
            let beside = hasLibraries && !layout.compact
            let strip: CGFloat = hasLibraries && layout.compact ? JellyfinSidebarLayout.strip : 0
            HStack(spacing: 0) {
                if beside {
                    JellyfinSidebar(library: library, layout: layout, close: { searching = false },
                                    resume: { start($0) }, account: { account })
                }
                let width = max(0, layout.width - (beside ? layout.sidebarWidth : 0))
                VStack(spacing: 0) {
                    if strip > 0 { JellyfinStrip(library: library, close: { searching = false }, account: { account }) }
                    content(width: width, height: max(0, layout.height - strip))
                        .frame(width: width, height: max(0, layout.height - strip), alignment: .top)
                }
            }
        }
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self) { library.directoryControls?($0) }
        .background(WindowDragBackground())
        .background { CinemaWalls(cinema: cinema) }
        .foregroundStyle(PaletteRole.text.swiftUI)
        .alert(JellyfinSharing.title, isPresented: $showSyncConsent) {
            Button("Cancel", role: .cancel) {}
            Button("Allow") { library.setSyncEnabled(true, for: consentEpoch) }
        } message: {
            Text(JellyfinSharing.detail)
        }
        .onChange(of: library.privateSession) { _, _ in
            showSyncConsent = false
            password = ""
            allowLANHTTP = false
            withPassword = false
        }
        .onDisappear { password = "" }
        .onChange(of: library.user) { _, _ in
            showSyncConsent = false
            allowLANHTTP = false
            password = ""
        }
        .onChange(of: library.shelf) { _, _ in playlists?.jellyfinSelection.stop() }
        .onChange(of: library.searchTerm) { _, _ in playlists?.jellyfinSelection.stop() }
        .onChange(of: library.directory?.node.id) { _, _ in playlists?.jellyfinSelection.stop() }
        .onChange(of: library.isOpen) { _, opened in if opened { searching = false } }
    }

    private func content(width: CGFloat, height: CGFloat) -> some View {
        VStack(spacing: 0) {
            if showsRow {
                navigation(width)
            } else if !(library.musicGrid != nil && library.folders.count > 1 && width < 665) {
                // The libraries and the page itself lead back. Escape does too.
                Color.clear.frame(height: 4).historyBounds("jellyfin.back", action: goBack)
            }
            if let notice = library.sessionNotice, !library.privateSession {
                HStack {
                    Text(notice).font(.callout).textSelection(.enabled)
                        .onChange(of: notice, initial: true) { _, message in
                            AccessibilityNotification.Announcement(message).post()
                        }
                    Spacer()
                    if library.canRetryRestore {
                        Button("Retry sign-in", action: library.retryRestore)
                    }
                    if library.canForgetSignIn {
                        Button("Forget sign-in", action: library.signOut)
                    }
                }.padding(.horizontal, 22).padding(.vertical, 8)
            }
            if library.revokePending {
                HStack {
                    Text(library.reportingSummary)
                    Button("Retry Saving") { library.setSyncEnabled(false, for: library.consentEpoch) }
                        .disabled(!library.canChangeSync)
                }.padding(.horizontal, 22).padding(.vertical, 8)
            }
            if !library.policyOwed, let problem = library.problem {
                HStack {
                    Image(systemName: "exclamationmark.circle")
                    Text(problem).textSelection(.enabled)
                    Spacer()
                }
                .foregroundStyle(PaletteRole.danger.swiftUI).padding(.horizontal, 22).padding(.vertical, 8)
            }
            if library.applyingVisibility {
                ProgressView("Applying Jellyfin content filter…")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if library.restoring {
                ProgressView("Signing in to Jellyfin…")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if library.user == nil {
                // Keep sign-in controls above the movie in either corner.
                let inset = playingInCorner ? min(180, width * 0.36 * 9 / 16) + 56 : 0
                ScrollView {
                    login.padding(.horizontal, 18).padding(.vertical, playingInCorner ? 6 : 18)
                        .frame(maxWidth: .infinity, minHeight: max(0, height - 94 - inset))
                        .background(WindowDragBackground())
                }
                .frame(maxWidth: .infinity)
                .padding(.bottom, inset)
            } else if library.policyOwed {
                // The bar above stays: a search or another shelf asks the server again too.
                VStack(spacing: 12) {
                    Text(library.policyProblem ?? "").textSelection(.enabled).multilineTextAlignment(.center)
                    // The button stays where it is, with the keyboard on it: the player asks by itself too.
                    Button("Try Again", action: library.refresh)
                        .overlay(alignment: .trailing) {
                            ProgressView().controlSize(.small).opacity(library.payingPolicy ? 1 : 0)
                                .accessibilityHidden(!library.payingPolicy).offset(x: 26)
                        }
                }
                .padding(22).frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                GeometryReader { space in
                    let width = space.size.width
                    if let room = cinemaPage(width) {
                        cinemaRoom(room, size: space.size)
                    } else if let grid = library.musicGrid {
                        JellyfinMusicView(library: library, page: grid, width: width, playingInCorner: playingInCorner)
                            .id(ObjectIdentifier(grid))
                            .onChange(of: grid.entries.count, initial: true) { _, _ in cinemaTakeWanted() }
                    } else if let page = library.directory {
                        JellyfinDirectoryView(library: library, page: page, width: width, playingInCorner: playingInCorner,
                                              playlists: playlists, actions: cinemaActions)
                            .id(ObjectIdentifier(page))
                    } else {
                        collection(width)
                    }
                }
            }
        }
    }

    func goBack() {
        if library.isOpen { library.closeSelection() }
        else if library.directory?.playlistSelection.stop() == true { return }
        else if library.directory != nil { library.backToParent() }
        else if playlists?.jellyfinSelection.stop() == true { return }
        else if !library.query.isEmpty || !library.searchTerm.isEmpty {
            searching = false
            library.show(library.shelf)
        } else { close() }
    }

    /// Where Back leads, in words.
    var backLabel: String {
        if library.isOpen {
            return library.directory?.node.title ?? (library.searchTerm.isEmpty ? library.shelf.label : "Results")
        }
        if library.folders.count > 1 { return library.folders[library.folders.count - 2].node.title }
        return library.directory != nil || !library.searchTerm.isEmpty ? "Overview" : "Player"
    }

    /// A row of its own only for what the list of libraries does not lead to.
    private var showsRow: Bool {
        guard library.user != nil, !library.applyingVisibility, hasLibraries else { return true }
        if let page = library.directory { return library.musicGrid == nil && (library.folders.count > 1 || page.photo != nil) }
        return !library.searchTerm.isEmpty || (library.shelf != .home && !library.isOpen)
    }

    private func navigation(_ width: CGFloat) -> some View {
        let narrow = width < 665
        let albumHasBack = library.musicGrid != nil && library.folders.count > 1 && narrow
        return HStack(spacing: 10) {
            if !albumHasBack {
                HistoryButton("jellyfin.back", action: goBack) {
                    HStack(spacing: 5) {
                        Image(systemName: "chevron.left").font(.system(size: 12, weight: .semibold))
                        Text(backLabel).lineLimit(1).frame(maxWidth: 220, alignment: .leading).fixedSize(horizontal: true, vertical: false)
                    }
                    .frame(height: 30).contentShape(Rectangle())
                }.keyboardShortcut(.cancelAction).help("Back  Esc").accessibilityLabel("Back")
            }
            Spacer(minLength: 2)
            if library.user != nil {
                if !library.applyingVisibility && library.directory == nil && !library.isOpen {
                    searchBox.frame(minWidth: 120, maxWidth: 248)
                }
                if !hasLibraries { account }
            } else {
                Label("Jellyfin", systemImage: "rectangle.stack").font(.headline)
            }
        }
        .font(.system(size: 14))
        .frame(minHeight: 32).buttonStyle(.plain)
        .padding(.horizontal, narrow ? 14 : 24).padding(.vertical, 5)
    }

    private var account: some View {
        Menu {
            Text(library.user ?? "")
            if library.verifiedLAN { Label("Local network · HTTPS", systemImage: "network") }
            Text(library.reportingSummary)
            Toggle(JellyfinSharing.label, isOn: Binding(
                get: { library.syncEnabled },
                set: { enabled in
                    if enabled {
                        consentEpoch = library.consentEpoch
                        showSyncConsent = true
                    } else {
                        library.setSyncEnabled(false, for: library.consentEpoch)
                    }
                }
            ))
            .disabled(!library.canChangeSync || library.revokePending)
            Divider()
            Button("All Films") { library.show(.movies) }
            Button("Tonight") { library.show(.tonight) }
            Divider()
            Toggle("Show adult content", isOn: Binding(
                get: { library.showAdult }, set: { library.setShowAdult($0) }
            ))
            .disabled(!library.canChangeVisibility)
            Button("Refresh Library", action: library.refresh).disabled(library.applyingVisibility)
            Button("Sign Out", action: library.signOut)
        } label: {
            Image(systemName: "person.crop.circle").font(.system(size: 17)).foregroundStyle(PaletteRole.textMuted.swiftUI)
        }
        .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
        .accessibilityLabel("Jellyfin account").help(library.user ?? "Jellyfin")
    }

    private var searchBox: some View {
        HStack(spacing: 7) {
            Button { searching = true } label: {
                Image(systemName: "magnifyingglass")
            }.accessibilityLabel("Focus Jellyfin search")
            TextField("Search movies and episodes", text: $library.query)
                .textFieldStyle(.plain)
                .browserFindTarget(.jellyfin, focus: $searching)
                .onSubmit { if library.searchTerm != library.query { library.search() } }
                .task(id: library.query) {
                    guard library.user != nil, !library.isOpen,
                          library.query.trimmingCharacters(in: .whitespacesAndNewlines) != library.searchTerm else { return }
                    do { try await Task.sleep(for: .milliseconds(320)) } catch { return }
                    guard !Task.isCancelled, library.user != nil, !library.isOpen else { return }
                    library.search()
                }
            if !library.query.isEmpty {
                Button { library.show(library.shelf) } label: {
                    Image(systemName: "xmark.circle.fill")
                }.accessibilityLabel("Clear search")
            }
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 10).frame(height: 30)
        .background(PaletteRole.text.swiftUI.opacity(0.06), in: RoundedRectangle(cornerRadius: 4))
    }

    /// Add the chosen videos of a shelf or of search results to a playlist.
    @ViewBuilder func shelfControls(_ width: CGFloat) -> some View {
        if let playlists, let picker = shelfPicker, picker.picking || !shelfPicks.isEmpty {
            PlaylistVideoControls(selection: picker, playlists: playlists, width: width,
                                  prefix: "jellyfin.shelf", jellyfin: true) { playlist in
                let title = library.searchTerm.isEmpty ? library.shelf.rawValue : library.searchTerm
                playlists.addVideos(picker, picker.ordered(in: shelfPicks), title, playlist)
            }
            .padding(.horizontal, 8).padding(.bottom, 6)
        }
    }

    /// What the overview has to say before its shelves.
    @ViewBuilder var shelfNotices: some View {
        if !library.privateSession {
            if let error = library.viewingProblem {
                HStack {
                    Image(systemName: "exclamationmark.circle")
                    Text("Continue Watching may be out of date. \(error)").textSelection(.enabled)
                    Spacer()
                    Button("Retry", action: library.refreshViewingHistory)
                        .accessibilityLabel("Retry loading viewing history")
                }.font(.callout)
            }
            if let edit = library.continueRemoval {
                HStack {
                    Text("Removed “\(edit.title)” from Continue Watching.").lineLimit(2)
                    Spacer()
                    Button("Undo") { library.undoContinueRemoval(edit) }
                        .accessibilityIdentifier("jellyfin.continue.undo")
                }.font(.callout)
            }
        }
        if library.folderStatus == "later" {
            HStack {
                Text("Jellyfin could not list the folders. Search and Home show individually checked titles.")
                Button("Try Again", action: library.retryFolders)
            }
        }
    }

    /// The films of all libraries, and what fits tonight.
    private func collection(_ width: CGFloat) -> some View {
        let tonight = library.shelf == .tonight
        return ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                VStack(alignment: .leading, spacing: 14) {
                    controls(tonight, width: width)
                }
                shelfControls(width)
                shelfNotices
                if library.items.isEmpty {
                    if library.folderStatus == "loading" {
                        ProgressView("Loading Jellyfin folders…").frame(maxWidth: .infinity, minHeight: 148)
                    } else if library.loading {
                        ProgressView("Loading library…").frame(maxWidth: .infinity, minHeight: 148)
                    } else if library.problem == nil && library.folderStatus == nil {
                        emptyState(home: false, tonight: tonight)
                    }
                } else if library.showingTonightPicks {
                    shortlist(width)
                } else {
                    posterGrid(width)
                }
            }
            .padding(.horizontal, width < 665 ? 14 : 24).padding(.top, 6)
            .padding(.bottom, playingInCorner ? min(180, width * 0.36 * 9 / 16) + 56 : 28)
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .background(WindowDragBackground())
        }
        // A film that comes or goes above the first visible row does not move the grid.
        .scrollPosition(id: $gridPlace, anchor: .top)
        .onChange(of: library.gridOrder) { _, _ in gridPlace = nil }
        .id(library.shelf.rawValue)
        .onChange(of: library.shelf) { _, _ in gridPlace = nil }
        .onChange(of: library.searchTerm) { _, _ in gridPlace = nil }
    }

    func emptyState(home: Bool, tonight: Bool) -> some View {
        VStack(spacing: 12) {
            Image(systemName: tonight ? "moon.stars" : "film").font(.largeTitle).foregroundStyle(.secondary)
            if home {
                if let first = library.libraries.first {
                    Text("Choose a library").font(.headline)
                    Button("Open " + first.title) { library.openLibrary(first) }
                } else {
                    Text("Nothing to continue yet").font(.headline)
                    Button("Browse movies") { library.show(.movies) }
                }
            } else if !library.searchTerm.isEmpty {
                Text("No matches").font(.headline)
                Button("Clear search") { library.show(library.shelf) }
            } else {
                Text(tonight ? "No movies fit these filters" : "No matching movies").font(.headline)
                if tonight {
                    Text("Tonight needs an unfinished movie with one version and a known runtime.")
                        .multilineTextAlignment(.center).foregroundStyle(PaletteRole.textMuted.swiftUI)
                }
                Button("Clear filters") { library.resetFilters() }
            }
        }.frame(maxWidth: .infinity, minHeight: 175)
    }

    @ViewBuilder private var tonightResults: some View {
        if library.canExpandTonight {
            Picker("Tonight results", selection: $library.showAllTonight) {
                Text("\(JellyfinLibrary.quickPickLimit) quick picks").tag(false)
                Text("All \(library.tonightMatchCount) matches").tag(true)
            }
            .pickerStyle(.segmented).labelsHidden().fixedSize()
            .disabled(library.loading)
        } else if !library.loading && library.problem == nil {
            Text(library.tonightMatchCount == 1 ? "1 match" : "\(library.tonightMatchCount) matches")
                .foregroundStyle(PaletteRole.textMuted.swiftUI)
        }
    }

    @ViewBuilder private func controls(_ tonight: Bool, width: CGFloat) -> some View {
        HStack(spacing: 12) {
            Text(tonight ? "How much time do you have?" : "Movies").font(.title.bold())
            if library.loading {
                ProgressView().controlSize(.small)
                if let page = library.page, page.next != nil {
                    Text("Updating · \(page.last) / \(page.total)")
                        .font(.callout).foregroundStyle(.secondary).monospacedDigit().lineLimit(1)
                        .accessibilityLabel("Checked \(page.last) of \(page.total) library entries")
                }
            } else if !tonight { Text("\(library.items.count)").foregroundStyle(.secondary).font(.title3) }
            Spacer()
            if !tonight {
                JellyfinSortControls(library: library)
            } else if library.showingTonightPicks && library.canExpandTonight {
                Button { library.reshuffle() } label: {
                    Label(library.keep == nil ? "Shuffle" : "Shuffle others", systemImage: "shuffle")
                }.disabled(library.loading)
            }
        }
        if let page = library.page, page.next == nil, page.last > 0, page.last < page.total {
            Text("Showing the first \(page.last) of \(page.total) movies. Use search to find more.")
                .font(.callout).foregroundStyle(.secondary)
        }
        if tonight {
            Picker("Time", selection: $library.minutes) {
                ForEach([45, 60, 90, 120, 150, 180], id: \.self) { minutes in
                    Text(width < 540 ? "\(minutes)m" : "\(minutes) min").tag(minutes)
                }
            }
            .pickerStyle(.segmented).labelsHidden().frame(maxWidth: 580)
            .onChange(of: library.minutes) { _, _ in library.project() }
        }
        JellyfinFilters(library: library)
        if tonight { tonightResults }
    }
}
