import RemoteKit
import SwiftUI

/// What stands before the library of this phone: the sign-in to Jellyfin, then the choice of libraries.
struct OwnLibraryView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let session = model.own.session
        if let code = session.code {
            MessageView(icon: "person.badge.key", title: "Quick Connect", detail: "In Jellyfin, open your profile and enter this code under Quick Connect.") {
                Text(code).font(.system(.largeTitle, design: .monospaced, weight: .semibold)).foregroundStyle(Color(.text))
                    .lineLimit(1).minimumScaleFactor(0.5)
                    .textSelection(.enabled)
                    .accessibilityLabel(code.map(String.init).joined(separator: " ")).accessibilityIdentifier("quick-connect")
                Button("Cancel") { Task { await session.signOut() } }.frame(minHeight: 44)
            }
        } else if let status = session.status {
            VStack(spacing: 16) {
                ProgressView().controlSize(.large)
                Text(status).foregroundStyle(Color(.textMuted))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if session.user != nil, session.error == nil {
            LibraryChoice(session: session, action: "Show these libraries").navigationTitle("Choose libraries")
        } else if session.user != nil || session.saved {
            MessageView(icon: "wifi.exclamationmark", title: "Can’t open your library", detail: session.error ?? "Jellyfin did not answer.") {
                Button("Try again") { Task { session.user == nil ? await session.retry() : await session.refresh() } }.buttonStyle(FilledButton())
                Button("Sign out") { Task { await session.signOut() } }.frame(minHeight: 44)
            }
        } else {
            SignInForm(session: session, users: model.own.users)
        }
    }
}

private struct SignInForm: View {
    @Environment(AppModel.self) private var model
    @Bindable var session: TVSession
    let users: TVUsers
    @FocusState private var focused: Bool

    private var address: String { session.address.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        Form {
            if users.isAdding {
                Section { Button("Cancel") { Task { await session.cancelAdding() } }.accessibilityIdentifier("cancel-adding") }
                    .listRowBackground(Color(.surface))
            } else if !users.list.isEmpty {
                // One has signed out, or the server has ended the sign-in.
                Section("Users on this iPhone") {
                    ForEach(users.list) { user in
                        Button { model.use(user) } label: {
                            HStack(spacing: 14) { UserMark(name: user.name); Text(user.name).foregroundStyle(Color(.text)) }.frame(minHeight: 40)
                        }
                    }
                }
                .listRowBackground(Color(.surface))
            }
            Section {
                TextField("https://jellyfin.example", text: $session.address)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .submitLabel(.continue)
                    .focused($focused)
                    .onSubmit(connect)
                    .accessibilityIdentifier("jellyfin-address")
                if address.lowercased().hasPrefix("http://") {
                    Toggle("Allow an unencrypted connection in this network until the app is closed", isOn: $session.allowHTTP)
                }
            } header: {
                Text("Your Jellyfin server")
            } footer: {
                if let error = session.error { Text(error).foregroundStyle(Color(.danger)) } else {
                    Text(users.isAdding ? "Approve the code in the Jellyfin profile of the one who is to be added." : "Films and episodes play on this iPhone. The sign-in stays on it.")
                }
            }
            .listRowBackground(Color(.surface))
            Section { Button("Sign in with Quick Connect", action: connect).disabled(address.isEmpty).accessibilityIdentifier("connect") }
                .listRowBackground(Color(.surface))
        }
        .scrollContentBackground(.hidden)
    }

    private func connect() {
        guard !address.isEmpty else { return }
        session.address = address
        focused = false
        Task { await session.pair() }
    }
}

/// Which libraries this phone shows. A new one on the server is off until it is chosen here.
private struct LibraryChoice: View {
    let session: TVSession
    var action: String
    var saved: () -> Void = {}
    @State private var chosen: Set<String> = []

    private var shown: Set<String> { Set(session.choices.filter(\.shown).map(\.id)) }

    var body: some View {
        List {
            Section {
                ForEach(session.choices) { library in
                    Toggle(library.title, isOn: Binding(get: { chosen.contains(library.id) }, set: { on in
                        if on { chosen.insert(library.id) } else { chosen.remove(library.id) }
                    }))
                }
                if session.choices.isEmpty { Text("This account has no libraries to show.").foregroundStyle(Color(.textMuted)) }
            } footer: {
                Text("Only these are listed, searched and shown on this iPhone. A library that is added to the server later stays hidden until you turn it on here.")
            }
            .listRowBackground(Color(.surface))
            Section {
                Button(action) {
                    Task {
                        await session.show(session.choices.map(\.id).filter(chosen.contains))
                        if session.error == nil, session.warning == nil { saved() }
                    }
                }
                    .disabled(chosen.isEmpty || (session.isOpen && chosen == shown))
                    .accessibilityIdentifier("show-libraries")
            } footer: {
                if let text = session.error ?? session.warning {
                    Text(text).foregroundStyle(Color(session.error == nil ? .warning : .danger)).accessibilityIdentifier("libraries-problem")
                }
            }
            .listRowBackground(Color(.surface))
        }
        .scrollContentBackground(.hidden)
        .background(Color(.canvas))
        .onChange(of: session.choices, initial: true) { chosen = shown }
    }
}

/// The libraries that this phone shows, from Settings.
struct OwnLibraries: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let session = model.own.session
        Group {
            if session.error != nil, session.choices.isEmpty {
                MessageView(icon: "wifi.exclamationmark", title: "Can’t open your library", detail: session.error ?? "") {
                    Button("Try again") { Task { await session.refresh() } }.buttonStyle(FilledButton())
                }
            } else {
                LibraryChoice(session: session, action: "Save") { model.goHome() }.disabled(session.status != nil)
                    // The server may have other libraries by now. A new list closes a film that floats.
                    .refreshable { if session.presentation == nil { await session.refresh() } }
            }
        }
        .background(Color(.canvas).ignoresSafeArea())
        .navigationTitle("Choose Libraries")
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// The server of this phone's library: which one, who is signed in, and the way out.
struct OwnServerSettings: View {
    private enum Leaving { case changes, signsOut }

    @Environment(AppModel.self) private var model
    @State private var leaving: Leaving?

    var body: some View {
        let session = model.own.session
        List {
            Section {
                LabeledContent("Server", value: session.host ?? session.address)
                if let user = session.user { LabeledContent("Signed in as", value: user) }
                if session.user == nil, session.saved {
                    Button("Try again") { Task { await session.retry() } }
                }
            } footer: {
                if let text = session.warning ?? session.error { Text(text).foregroundStyle(Color(.warning)) }
            }
            .listRowBackground(Color(.surface))
            Section {
                Button("Use Another Server") { leaving = .changes }.accessibilityIdentifier("change-server")
                Button("Sign Out", role: .destructive) { leaving = .signsOut }.accessibilityIdentifier("sign-out")
            }
            .listRowBackground(Color(.surface))
        }
        .disabled(session.status != nil)
        .scrollContentBackground(.hidden)
        .background(Color(.canvas))
        .navigationTitle("Jellyfin Server")
        .navigationBarTitleDisplayMode(.inline)
        .confirmationDialog(leaving == .changes ? "Use another server?" : "Sign out of Jellyfin on this iPhone?",
                            isPresented: Binding(get: { leaving != nil }, set: { if !$0 { leaving = nil } }),
                            titleVisibility: .visible, presenting: leaving) { way in
            Button(way == .changes ? "Sign Out and Continue" : "Sign Out", role: .destructive) { leave(way) }
        } message: { _ in
            Text("This iPhone forgets the sign-in and where you stopped in films on it.")
        }
    }

    private func leave(_ way: Leaving) {
        Task {
            await model.own.session.signOut()
            // The form for the next server stands on Home.
            if way == .changes { model.useThisPhone() } else { model.openSettings() }
        }
    }
}

extension TVSession {
    /// The name of the server, without the rest of its address.
    var host: String? { URL(string: address.trimmingCharacters(in: .whitespacesAndNewlines))?.host() }
}

struct OwnVideoFailure: ViewModifier {
    @Environment(AppModel.self) private var model
    let video: OwnVideo

    func body(content: Content) -> some View {
        content.alert("It did not start", isPresented: Binding(get: { model.link.isOwn && model.sheet == nil && model.link.notice != nil },
                                                               set: { _ in model.link.notice = nil })) {
            Button("OK", role: .cancel) {}
        } message: { Text(model.link.notice ?? "") }
        .alert("The film did not play", isPresented: Binding(get: { video.failure != nil }, set: { _ in })) {
            Button("Try again") { video.tryAgain() }
            Button("Close", role: .cancel) { video.giveUp() }
        } message: { Text(video.failure ?? "") }
    }
}
