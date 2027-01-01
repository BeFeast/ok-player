import Security
import SwiftUI

/// The switch, the paired phones and the code, over the remote control the Mac app uses.
@MainActor @Observable
final class TVRemoteModel {
    struct Pairing: Equatable {
        let prompt: PairingPrompt
        let expires: Date
    }

    private(set) var enabled = false
    private(set) var status = ""
    private(set) var phones: [PairedPhone] = []
    private(set) var problem: String?
    fileprivate(set) var pairing: Pairing?
    @ObservationIgnored private let control = RemoteControl()
    @ObservationIgnored private var player: TVRemotePlayer?
    @ObservationIgnored private var household: TVHousehold?
    @ObservationIgnored private var vault: TVRemoteVault?
    @ObservationIgnored private var cancel: () -> Void = {}

    private final class Code: RemotePairingPresenting {
        let onClose: () -> Void
        init(onClose: @escaping () -> Void) { self.onClose = onClose }
        func close() { onClose() }
    }

    func connect(_ session: TVSession, household: TVHousehold, connection: TVConnection) {
        guard player == nil,
              let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first else { return }
        let player = TVRemotePlayer(session: session, household: household, share: connection.share)
        let vault = TVRemoteVault(directory: caches.appendingPathComponent("PhoneRemote", isDirectory: true),
                                  store: TVRemoteKeychain())
        self.player = player
        self.household = household
        self.vault = vault
        control.player = player
        control.onChange = { [weak self] in MainActor.assumeIsolated { self?.refresh() } }
        control.presentPairing = { [weak self] prompt, cancel in
            MainActor.assumeIsolated { self?.show(prompt, cancel: cancel) }
        }
        session.onPlaybackChange = { [weak control] in control?.playerChanged(replaced: false) }
        IntroAction.onOffer = { [weak session] in session?.skipIntro = $0 }
        IntroAction.onWithdraw = { [weak session] in session?.withdraw(skipIntro: $0) }
        var options = RemoteControl.Options()
        #if targetEnvironment(simulator)
        // A simulator shares this computer's network. Its checks stay on loopback.
        options = .loopback
        options.port = UInt16(clamping: UserDefaults.standard.integer(forKey: "OKPTestPort"))
        #endif
        options.platform = "tvos"
        options.features = RemoteFeatures(youtube: false, volume: false, fullscreen: false, tracks: true, users: true,
                                          skipIntro: true, episodes: true)
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        control.connect(configDirectory: vault.directory, cacheDirectory: caches, version: version ?? "0.0.0",
                        options: options)
        refresh()
    }

    func setEnabled(_ enabled: Bool) {
        problem = control.setEnabled(enabled)
        refresh()
    }

    func remove(_ phone: PairedPhone) {
        problem = control.removePhone(phone.id)
        refresh()
    }

    func setAsleep(_ asleep: Bool) { control.setAsleep(asleep) }
    func cancelPairing() { cancel() }

    private func show(_ prompt: PairingPrompt, cancel: @escaping () -> Void) -> RemotePairingPresenting {
        self.cancel = cancel
        pairing = Pairing(prompt: prompt, expires: .now + Double(prompt.expiresIn))
        return Code { [weak self] in
            MainActor.assumeIsolated {
                if self?.pairing?.prompt.pairingId == prompt.pairingId { self?.pairing = nil }
            }
        }
    }

    private func refresh() {
        vault?.keep()
        if enabled != control.settings.enabled { enabled = control.settings.enabled }
        let list = control.phones
        if phones != list {
            let gone = phones.filter { old in !list.contains { $0.id == old.id } }
            phones = list
            for phone in gone { Task { [household] in await household?.forget(phone: phone.id) } }
        }
        let text = Self.text(control.status)
        if status != text { status = text }
    }

    static func text(_ status: RemoteControl.Status) -> String {
        switch status {
        case .off:
            return "Choose films and episodes in OK Player Remote on your iPhone and play them here. "
                + "Turn it on only in a network you trust."
        case .privateSession: return "Off."
        case .problem(let problem): return problem
        case .on(let announcement, let addresses):
            let at = addresses.isEmpty ? "This Apple TV has no address on a private network."
                : "Address: \(addresses.joined(separator: ", "))."
            switch announcement {
            case .starting: return "On while OK Player is open. \(at)"
            case .published(let name): return "On while OK Player is open. Your iPhone finds it as “\(name)”. \(at)"
            case .denied:
                return "On, but OK Player is not allowed on the local network. Allow it in Settings → Privacy & Security "
                    + "→ Local Network, or enter the address on the iPhone. \(at)"
            case .unavailable:
                return "On, but the iPhone cannot find it by itself. Enter the address on the iPhone. \(at)"
            }
        }
    }
}

struct TVRemoteScreen: View {
    let model: TVRemoteModel
    let close: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 34) {
            Text("Phone Remote").font(.title2)
            Toggle("Phone remote", isOn: Binding(get: { model.enabled }, set: { model.setEnabled($0) }))
                .systemLabel()
            Text(verbatim: model.status).foregroundStyle(.secondary)
            if let problem = model.problem { Text(verbatim: problem).foregroundStyle(.orange) }
            if !model.phones.isEmpty {
                Text("Paired phones").font(.headline)
                ScrollView {
                    VStack(spacing: 20) {
                        ForEach(model.phones, id: \.id) { phone in
                            HStack {
                                Text(verbatim: phone.name).lineLimit(1)
                                Spacer()
                                Button("Remove", role: .destructive) { model.remove(phone) }
                            }
                        }
                    }
                    .padding(18)
                }
            }
            Button("Done", action: close).systemLabel()
        }
        .frame(maxWidth: 1160, maxHeight: .infinity, alignment: .topLeading)
        .onExitCommand(perform: close)
    }
}

/// The code over everything, to be read from a sofa.
private struct TVPairingCode: ViewModifier {
    let model: TVRemoteModel

    func body(content: Content) -> some View {
        content
            .disabled(model.pairing != nil)
            .overlay {
                if let pairing = model.pairing { screen(pairing).id(pairing.prompt.pairingId) }
            }
    }

    private func screen(_ pairing: TVRemoteModel.Pairing) -> some View {
        let digits = pairing.prompt.code
        return VStack(spacing: 56) {
            // Plain text on purpose: the phone chose this name.
            Text(verbatim: "“\(pairing.prompt.clientName)” wants to control OK Player")
                .font(.title2).lineLimit(2).multilineTextAlignment(.center)
            Text(verbatim: "\(digits.prefix(3)) \(digits.dropFirst(3))")
                .font(.system(size: 230, weight: .bold, design: .rounded)).monospacedDigit()
                .accessibilityLabel(digits.map(String.init).joined(separator: " "))
            Text("Enter this code on the phone.").font(.title3)
            Button("Cancel") { model.cancelPairing() }.systemLabel()
        }
        .padding(80)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .foregroundStyle(.white)
        .background(Color.black.ignoresSafeArea())
        .onExitCommand { model.cancelPairing() }
        .task {
            try? await Task.sleep(for: .seconds(max(0, pairing.expires.timeIntervalSinceNow)))
            if !Task.isCancelled { model.cancelPairing() }
        }
    }
}

extension View {
    /// Both the library and the video that covers it show the code.
    func pairingCode(_ model: TVRemoteModel) -> some View { modifier(TVPairingCode(model: model)) }
}

struct TVRemoteKeychain: TVRemoteStore {
    private let query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "com.befeast.okplayer.tv.remote",
        kSecAttrAccount as String: "phones",
        kSecAttrSynchronizable as String: false,
    ]

    func load() -> Data? {
        var request = query
        request[kSecReturnData as String] = true
        var result: CFTypeRef?
        return SecItemCopyMatching(request as CFDictionary, &result) == errSecSuccess ? result as? Data : nil
    }

    func save(_ data: Data) {
        let fields: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        if SecItemUpdate(query as CFDictionary, fields as CFDictionary) == errSecItemNotFound {
            SecItemAdd(query.merging(fields) { _, new in new } as CFDictionary, nil)
        }
    }
}
