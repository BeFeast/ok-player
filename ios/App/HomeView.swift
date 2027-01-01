import RemoteKit
import SwiftUI

/// Where the app starts: watch on this phone, or control a player in the network. It has its own tab, so
/// it is one tap away from every list.
struct HomeView: View {
    enum Route: Hashable {
        case pair(id: String)
        case pairAddress(PlayerAddress)
        case addAddress
        case server
        case libraries
    }

    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        NavigationStack(path: $model.homePath) {
            List {
                runningSection
                if !model.missing.isEmpty { missingSection }
                if !model.link.isOwn { otherLibraries }
                ownSection
                if (model.link.isOwn && !model.own.session.privateSession && !model.televisions.isEmpty) || model.link.player?.platform == "tvos" {
                    TVDestination()
                }
                if model.link.isOwn { otherLibraries }
                Section {
                    NavigationLink(value: Route.addAddress) { Label("Add by address", systemImage: "plus") }
                        .accessibilityIdentifier("add-by-address")
                    Button(action: model.openFeedback) { Label("Send Feedback", systemImage: "exclamationmark.bubble") }
                        .accessibilityIdentifier("home-feedback")
                }
                .listRowBackground(Color(.surface))
            }
            .scrollContentBackground(.hidden)
            .background(Color(.canvas))
            .refreshable { await model.reloadRoot() }
            .navigationTitle("Home")
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .pair(let id): PairingView(pairing: model.pairing(id: id))
                case .pairAddress(let address): PairingView(pairing: model.pairing(address: address))
                case .addAddress: AddressView { model.homePath.append(Route.pairAddress($0)) }
                case .server: OwnServerSettings()
                case .libraries: OwnLibraries()
                }
            }
            .navigationDestination(for: BrowseItem.self) { item in
                FolderView(folder: item).navigationTitle(item.title).navigationBarTitleDisplayMode(.inline).toolbar { FeedbackButton() }
                    .onAppear { model.homeFolders += 1 }
                    .onDisappear { model.homeFolders -= 1 }
                    // Another player was chosen, or other libraries. This folder belongs to those before.
                    .onChange(of: model.root.items.isEmpty) { _, isGone in if isGone { model.homePath = NavigationPath() } }
            }
        }
        .task {
            // Another library may have come since.
            await model.reloadRoot()
            while !Task.isCancelled {
                // Under a film that floats the app goes on in the background.
                if model.active { await model.lookForRemembered() }
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }

    // MARK: This phone

    private var ownSection: some View {
        let session = model.own.session
        return Section {
            Button { model.useThisPhone() } label: {
                PlayerRow(name: model.own.player.name, platform: "ios", detail: ownDetail, isChosen: model.link.isOwn)
            }
            .accessibilityIdentifier("this-iphone")
            if session.user != nil {
                NavigationLink(value: Route.libraries) { Label("Choose Libraries", systemImage: "books.vertical") }
                    .accessibilityIdentifier("own-libraries")
            }
            if session.user != nil || session.saved {
                NavigationLink(value: Route.server) { Label("Jellyfin Server", systemImage: "server.rack") }
                    .accessibilityIdentifier("own-server")
            }
        } header: { Text("Watch on this iPhone") }
        .listRowBackground(Color(.surface))
    }

    private var ownDetail: String {
        let session = model.own.session
        if session.code != nil { return "Waiting for the Quick Connect code" }
        if let status = session.status { return status }
        if session.user != nil || session.saved {
            if session.error != nil { return "Can’t open your library" }
            if session.user != nil, !session.isOpen { return "Choose the libraries to show" }
            let server = session.host.map { "Jellyfin on \($0)" } ?? "Jellyfin"
            return session.privateSession ? server + " · Private Session" : server
        }
        return "Sign in to your Jellyfin server"
    }

    // MARK: Players in the network

    private var runningSection: some View {
        Section {
            if model.discovery.status == .denied {
                VStack(alignment: .leading, spacing: 8) {
                    Text(RemoteProblem.localNetworkDenied.title).font(.headline)
                    Text(RemoteProblem.localNetworkDenied.detail).font(.subheadline).foregroundStyle(Color(.textMuted))
                    Button("Open Settings", action: AppModel.openSettings)
                }
                .padding(.vertical, 4)
            } else if model.running.isEmpty {
                let problem = model.discovery.status == .failed ? RemoteProblem.searchFailed : .noPlayers
                HStack(alignment: .top, spacing: 12) {
                    ProgressView()
                    VStack(alignment: .leading, spacing: 4) {
                        Text(problem.title).font(.headline)
                        Text(problem.detail).font(.subheadline).foregroundStyle(Color(.textMuted))
                    }
                }
                .padding(.vertical, 4)
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("looking")
            }
            ForEach(model.running) { entry in
                Button { open(entry) } label: { row(entry) }
            }
        } header: { Text("Control a player") }
        .listRowBackground(Color(.surface))
    }

    private var missingSection: some View {
        Section {
            ForEach(model.missing) { player in
                Button { model.use(player) } label: {
                    PlayerRow(name: player.name, platform: player.platform, detail: missingDetail(player), isChosen: isChosen(player.id))
                }
                .swipeActions { forget(player) }
                .contextMenu { forget(player) }
                if player.platform == "tvos" { OpenTVButton(tv: player) }
            }
        } header: { Text("Remembered") } footer: { Text("Swipe left to forget a player.") }
        .listRowBackground(Color(.surface))
    }

    /// A player that is away comes back by itself as soon as it is open.
    private func missingDetail(_ player: RememberedPlayer) -> String {
        isChosen(player.id) && model.link.phase == .needsPairing ? "Not paired" : "Open OK Player on \(player.name)"
    }

    private func isChosen(_ id: String) -> Bool { model.link.player?.id == id }

    private func forget(_ player: RememberedPlayer) -> some View {
        Button("Forget", systemImage: "trash", role: .destructive) { model.forget(player) }
    }

    @ViewBuilder private func row(_ entry: AppModel.PlayerEntry) -> some View {
        let row = PlayerRow(name: entry.name, platform: entry.platform, detail: !entry.isPaired ? "Tap to pair" : isChosen(entry.id) ? model.linkStatus : nil,
                            isChosen: entry.isPaired && isChosen(entry.id))
        if let known = model.remembered.first(where: { $0.id == entry.id }) {
            row.swipeActions { forget(known) }.contextMenu { forget(known) }
        } else {
            row
        }
    }

    private func open(_ entry: AppModel.PlayerEntry) {
        if entry.isPaired, let player = model.remembered.first(where: { $0.id == entry.id }) {
            model.use(player)
        } else {
            model.homePath.append(Route.pair(id: entry.id))
        }
    }

    // MARK: What has no tab

    @ViewBuilder private var otherLibraries: some View {
        // Not while the player is away: nothing in them would open.
        if model.link.phase == .connected, !model.otherFolders.isEmpty {
            Section("More on \(model.chosenName)") {
                ForEach(model.otherFolders) { folder in
                    NavigationLink(value: folder) { Label(folder.title, systemImage: "folder") }
                }
            }
            .listRowBackground(Color(.surface))
        }
    }
}

/// The button that every list has in its corner.
struct FeedbackButton: ToolbarContent {
    @Environment(AppModel.self) private var model

    var body: some ToolbarContent {
        ToolbarItem(placement: .topBarTrailing) {
            Button("Send Feedback", systemImage: "exclamationmark.bubble", action: model.openFeedback)
                .labelStyle(.iconOnly).accessibilityIdentifier("feedback")
        }
    }
}

private struct PlayerRow: View {
    var name: String
    var platform: String
    var detail: String?
    var isChosen: Bool

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: PlatformIcon.name(platform)).font(.title3).foregroundStyle(Color(isChosen ? .link : .textMuted)).frame(width: 32)
            VStack(alignment: .leading, spacing: 2) {
                Text(name).foregroundStyle(Color(isChosen ? .link : .text)).fontWeight(isChosen ? .semibold : .regular)
                if let detail { Text(detail).font(.footnote).foregroundStyle(Color(.textMuted)) }
            }
            Spacer()
            if isChosen { Image(systemName: "checkmark").foregroundStyle(Color(.link)).accessibilityLabel("In use") }
        }
        .frame(minHeight: 40)
        .contentShape(Rectangle())
    }
}

struct AddressView: View {
    var add: (PlayerAddress) -> Void
    @State private var text = ""
    @State private var isWrong = false
    @FocusState private var focused: Bool

    var body: some View {
        Form {
            Section {
                TextField("192.0.2.10 or desk.example", text: $text)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .submitLabel(.continue)
                    .focused($focused)
                    .onSubmit(submit)
                    .accessibilityIdentifier("address")
            } footer: {
                if isWrong {
                    Text("This is not an address. Type it like 192.0.2.10 or desk.example, with :port at the end if needed.").foregroundStyle(Color(.danger))
                } else {
                    Text("OK Player shows its address in Settings, under Remote control.")
                }
            }
            .listRowBackground(Color(.surface))
            Section { Button("Continue", action: submit).disabled(text.isEmpty) }
                .listRowBackground(Color(.surface))
        }
        .scrollContentBackground(.hidden)
        .background(Color(.canvas))
        .navigationTitle("Add by address")
        .navigationBarTitleDisplayMode(.inline)
        .onAppear { focused = true }
        .onChange(of: text) { isWrong = false }
    }

    private func submit() {
        guard let address = TypedAddress.parse(text) else { isWrong = true; return }
        add(address)
    }
}

private struct TVDestination: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var launch = model.tvLaunch
        let selected = model.link.isOwn ? model.playbackTV : model.link.player
        Section {
            if model.link.isOwn {
                Picker("Play on", selection: $launch.destination) {
                    Text("This iPhone").tag("")
                    ForEach(model.televisions) { tv in Text(tv.name).tag(tv.id) }
                }
            }
            if !model.link.isOwn, let tv = selected {
                Toggle("Open automatically", isOn: Binding(get: { launch.memory.isWanted(tv.id) }, set: { launch.memory.want($0, for: tv.id) }))
                    .accessibilityIdentifier("open-automatically")
            }
            if let tv = selected {
                TextField("Shortcut name", text: Binding(get: { launch.name(for: tv.id) },
                                                          set: { launch.setName($0, for: tv.id) }))
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                if let opener = launch.openers.opener(for: tv.id) {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Opened by your service")
                            Text(opener.place).font(.footnote).foregroundStyle(Color(.textMuted))
                        }
                        Spacer()
                        Button("Remove", role: .destructive) {
                            launch.cancel()
                            launch.openers.remove(tv.id)
                        }
                        .buttonStyle(.borderless)
                        .accessibilityIdentifier("remove-opener")
                    }
                }
            }
        } header: {
            Text("Playback destination")
        } footer: {
            if let tv = selected {
                if !model.link.isOwn, launch.memory.isWanted(tv.id), launch.openers.opener(for: tv.id) == nil, !launch.memory.usesShortcutByItself(tv.id) {
                    Text(launch.memory.isBroken(tv.id)
                         ? "The shortcut did not work last time. \(tv.name) opens by itself again tomorrow, or as soon as the button has worked once."
                         : "Press Open on \(tv.name) once. When the shortcut has worked, \(tv.name) opens by itself.")
                }
                Text("For a sleeping TV, create a shortcut with Wake Apple TV and Open App on Apple TV → OK Player, both for \(tv.name). Enter its name above. The TV uses its own library and resume position.")
            }
        }
        .listRowBackground(Color(.surface))
    }
}

/// Wakes the TV and opens OK Player there. The phone connects by itself then.
struct OpenTVButton: View {
    @Environment(AppModel.self) private var model
    let tv: RememberedPlayer

    var body: some View {
        Button("Open on \(tv.name)", systemImage: "appletv") {
            model.tvLaunch.send(nil, from: .resume, to: tv, model: model)
        }
        .disabled(model.tvLaunch.status != nil)
        .accessibilityIdentifier("open-on-tv")
    }
}
