import dnssd
import Foundation

/// Whether phones on this network can find the player by themselves.
enum RemoteAnnouncement: Equatable {
    case starting
    /// Under this name, which differs from the chosen one after a collision.
    case published(String)
    /// macOS keeps the app off the local network.
    case denied
    case unavailable
}

/// Announces the server through the system's Bonjour responder. The server has its own
/// listener, so this registers that port and opens none. Withdrawn on `stop` and deinit.
final class RemoteAdvertiser {
    /// A DNS-SD instance name is one DNS label.
    static let maxNameBytes = 63
    static let retryInterval = 30.0

    private(set) var status = RemoteAnnouncement.starting {
        didSet { if status != oldValue { onChange() } }
    }
    private let name: String
    private let service: RemoteStatusDocument.Service
    private let port: UInt16
    private let interface: UInt32
    private let onChange: () -> Void
    private var registration: DNSServiceRef?
    private var retry: Timer?

    /// `interface` 0 is every interface; tests stay on this Mac with
    /// `kDNSServiceInterfaceIndexLocalOnly`.
    init(name: String, service: RemoteStatusDocument.Service, port: UInt16, interface: UInt32 = 0,
         onChange: @escaping () -> Void) {
        self.name = Self.label(name)
        self.service = service
        self.port = port
        self.interface = interface
        self.onChange = onChange
        register()
    }

    deinit { stop() }

    func stop() {
        retry?.invalidate()
        retry = nil
        if let registration { DNSServiceRefDeallocate(registration) }
        registration = nil
    }

    /// Cut to one DNS label without splitting a letter.
    static func label(_ name: String) -> String {
        var label = name
        while label.utf8.count > maxNameBytes { label.removeLast() }
        return label
    }

    /// TXT entries as DNS-SD stores them: a length byte before each.
    static func record(_ entries: [String]) -> [UInt8] {
        entries.map { Array($0.utf8.prefix(255)) }.flatMap { [UInt8($0.count)] + $0 }
    }

    private func register() {
        var created: DNSServiceRef?
        let txt = Self.record(service.txt)
        let error = DNSServiceRegister(&created, 0, interface, name, service.type, nil, nil, port.bigEndian,
                                       UInt16(txt.count), txt, registered, Unmanaged.passUnretained(self).toOpaque())
        guard error == kDNSServiceErr_NoError, let created else { failed(error); return }
        registration = created
        // Replies come on the main queue, where this is also stopped: none comes later.
        let queued = DNSServiceSetDispatchQueue(created, .main)
        if queued != kDNSServiceErr_NoError { failed(queued) }
    }

    fileprivate func answered(flags: DNSServiceFlags, error: DNSServiceErrorType, name: String?) {
        guard error == kDNSServiceErr_NoError else { failed(error); return }
        if flags & DNSServiceFlags(kDNSServiceFlagsAdd) != 0 { status = .published(name ?? self.name) }
        else { status = .starting }
    }

    /// The responder restarts on its own, and the user can allow the network later.
    private func failed(_ error: DNSServiceErrorType) {
        stop()
        status = error == kDNSServiceErr_PolicyDenied ? .denied : .unavailable
        let timer = Timer(timeInterval: Self.retryInterval, repeats: false) { [weak self] _ in self?.register() }
        RunLoop.main.add(timer, forMode: .common)
        retry = timer
    }
}

private func registered(_ service: DNSServiceRef?, _ flags: DNSServiceFlags, _ error: DNSServiceErrorType,
                        _ name: UnsafePointer<CChar>?, _ type: UnsafePointer<CChar>?,
                        _ domain: UnsafePointer<CChar>?, _ context: UnsafeMutableRawPointer?) {
    guard let context else { return }
    Unmanaged<RemoteAdvertiser>.fromOpaque(context).takeUnretainedValue()
        .answered(flags: flags, error: error, name: name.map { String(cString: $0) })
}
