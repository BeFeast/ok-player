// The Apple TV app sees the same header through its bridging header.
#if canImport(COKPCore)
import COKPCore
#endif
import Foundation

/// The shared remote-control server behind the `okp_remote_*` C ABI, used from the main
/// thread. Server threads only ring the wakeup, which schedules a drain here, and read
/// what was published last.
final class RemoteLink {
    struct Config: Encodable {
        /// This profile's identity and paired phones.
        var directory: String
        var name: String
        var platform = "macos"
        var version: String
        /// Every IPv4 interface. The server checks each peer's address.
        var address = "0.0.0.0"
        /// The core's default. A taken port makes the system pick a free one.
        var port: UInt16 = 44650
        var features = RemoteFeatures()
    }

    /// Called on the main queue, in the order the phones asked.
    var onEvent: ((RemoteEvent) -> Void)?
    private var handle: OpaquePointer?
    private let mailbox = Mailbox()

    init?(config: Config) {
        guard let json = RemoteJSON.encode(config),
              let created = json.withCString({ okp_remote_new($0) }) else { return nil }
        handle = created
        mailbox.link = self
        okp_remote_set_wakeup(created, remoteWakeup, Unmanaged.passUnretained(mailbox).toOpaque())
    }

    deinit { close() }

    /// Start listening, or say in one sentence why not.
    func start() -> Result<Void, RemoteProblem> {
        var problem = [CChar](repeating: 0, count: 512)
        guard okp_remote_start(handle, &problem, numericCast(problem.count)) else {
            return .failure(RemoteProblem(description: String(cString: problem)))
        }
        return .success(())
    }

    /// The listener is gone when this returns, and what was not drained is void.
    func stop() { okp_remote_stop(handle) }

    func close() {
        guard let handle else { return }
        self.handle = nil
        // When this returns the wakeup is not running and never runs again.
        okp_remote_free(handle)
    }

    var status: RemoteStatusDocument { document(okp_remote_status(handle)) ?? RemoteStatusDocument() }

    func publish(_ state: RemoteHostState) {
        guard let json = RemoteJSON.encode(state) else { return }
        _ = json.withCString { okp_remote_publish(handle, $0) }
    }

    func setPresence(name: String, addresses: [String]) {
        struct Presence: Encodable { var name: String; var addresses: [String] }
        guard let json = RemoteJSON.encode(Presence(name: name, addresses: addresses)) else { return }
        _ = json.withCString { okp_remote_set_presence(handle, $0) }
    }

    /// Every request is refused from this moment on.
    func setPrivate(_ privateSession: Bool) { okp_remote_set_private(handle, privateSession) }

    /// `nil` is a player without a sign-in.
    func setYouTubeCookies(_ document: String?) {
        guard let document else {
            okp_remote_set_youtube_cookies(handle, nil)
            return
        }
        document.withCString { okp_remote_set_youtube_cookies(handle, $0) }
    }

    /// Hand the server to the library, which lets it use its own client.
    func withHandle(_ body: (OpaquePointer) -> Void) {
        if let handle { body(handle) }
    }

    func cancelPairing(_ id: String) { id.withCString { okp_remote_cancel_pairing(handle, $0) } }

    var phones: [PairedPhone] { document(okp_remote_phones(handle)) ?? [] }

    /// Returns what went wrong, or `nil`.
    func removePhone(_ id: String) -> String? { text(id.withCString { okp_remote_remove_phone(handle, $0) }) }

    static func settings(at path: String) -> RemoteSettings {
        owned(path.withCString { okp_remote_settings($0) })
            .flatMap { RemoteJSON.decode(RemoteSettings.self, from: $0) } ?? RemoteSettings()
    }

    /// Saves next to the session's own settings and returns what went wrong, or `nil`.
    static func save(enabled: Bool? = nil, name: String? = nil, at path: String) -> String? {
        struct Edit: Encodable { var enabled: Bool?; var name: String? }
        guard let json = RemoteJSON.encode(Edit(enabled: enabled, name: name)) else { return nil }
        return owned(path.withCString { path in json.withCString { okp_remote_edit_settings(path, $0) } })
    }

    fileprivate func drain() {
        guard handle != nil else { return }
        let entries: [RemoteEvent.Entry] = document(okp_remote_drain_events(handle)) ?? []
        for event in entries.compactMap(\.event) { onEvent?(event) }
    }

    private func document<Value: Decodable>(_ text: UnsafeMutablePointer<CChar>?) -> Value? {
        Self.owned(text).flatMap { RemoteJSON.decode(Value.self, from: $0) }
    }

    private func text(_ text: UnsafeMutablePointer<CChar>?) -> String? { Self.owned(text) }

    private static func owned(_ text: UnsafeMutablePointer<CChar>?) -> String? {
        guard let text else { return nil }
        defer { okp_string_free(text) }
        return String(cString: text)
    }

    /// What the server threads hold: a weak way back that outlives no installed wakeup.
    fileprivate final class Mailbox {
        weak var link: RemoteLink?

        func wake() {
            DispatchQueue.main.async { [weak self] in self?.link?.drain() }
        }
    }
}

/// Runs on a server thread and only schedules a drain.
private func remoteWakeup(_ ctx: UnsafeMutableRawPointer?) {
    guard let ctx else { return }
    Unmanaged<RemoteLink.Mailbox>.fromOpaque(ctx).takeUnretainedValue().wake()
}
