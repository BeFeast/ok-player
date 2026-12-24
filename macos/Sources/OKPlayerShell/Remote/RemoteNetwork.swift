import Darwin
import Foundation
#if os(tvOS)
import Network
import UIKit
#else
import SystemConfiguration
#endif

/// The IPv4 addresses a phone could reach this Mac at. The core keeps only private and
/// overlay ranges.
enum RemoteNetwork {
    static func addresses() -> [String] {
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return [] }
        defer { freeifaddrs(list) }
        var found: [String] = []
        for entry in sequence(first: list, next: { $0?.pointee.ifa_next }) {
            guard let interface = entry?.pointee else { break }
            let flags = Int32(bitPattern: interface.ifa_flags)
            guard flags & IFF_UP != 0, flags & IFF_LOOPBACK == 0,
                  let address = interface.ifa_addr, address.pointee.sa_family == UInt8(AF_INET) else { continue }
            var name = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            guard getnameinfo(address, socklen_t(address.pointee.sa_len), &name, socklen_t(name.count),
                              nil, 0, NI_NUMERICHOST) == 0 else { continue }
            let text = String(cString: name)
            if offered(interface: String(cString: interface.ifa_name), tunnel: flags & IFF_POINTOPOINT != 0,
                       address: text), !found.contains(text) {
                found.append(text)
            }
        }
        return found
    }

    /// Networks for virtual machines have no phone behind them. A tunnel counts only when
    /// it is an overlay network (100.64/10); behind any other VPN is somebody's office.
    static func offered(interface: String, tunnel: Bool, address: String) -> Bool {
        if interface.hasPrefix("vmenet") || interface.hasPrefix("vmnet") { return false }
        // bridge0 joins this Mac's Thunderbolt ports; from 100 on they join guests.
        if interface.hasPrefix("bridge"), let number = Int(interface.dropFirst(6)), number >= 100 { return false }
        guard tunnel else { return true }
        let parts = address.split(separator: ".").compactMap { Int($0) }
        return parts.count == 4 && parts[0] == 100 && (64..<128).contains(parts[1])
    }

    /// The name in System Settings → General → Sharing.
    static var computerName: String {
        #if os(tvOS)
        // tvOS hands apps the model instead of the user's name; the name on the network
        // comes from that one.
        var host = [CChar](repeating: 0, count: 256)
        gethostname(&host, host.count - 1)
        return deviceName(UIDevice.current.name, host: String(cString: host))
        #else
        let name = SCDynamicStoreCopyComputerName(nil, nil) as String?
        return name.flatMap { $0.isEmpty ? nil : $0 } ?? "OK Player"
        #endif
    }

    /// `Living-Room.local` for a device that calls itself just "Apple TV".
    static func deviceName(_ name: String, host: String) -> String {
        if !name.isEmpty, name != "Apple TV" { return name }
        let label = host.split(separator: ".").first.map(String.init) ?? ""
        if label.isEmpty || label.lowercased() == "localhost" { return "Apple TV" }
        return label.replacingOccurrences(of: "-", with: " ")
    }
}

#if os(tvOS)
/// Tells when the network changes. `onChange` runs on the main queue.
final class RemoteNetworkWatch {
    private let monitor = NWPathMonitor()

    init?(onChange: @escaping () -> Void) {
        monitor.pathUpdateHandler = { _ in onChange() }
        monitor.start(queue: .main)
    }

    deinit { monitor.cancel() }
}
#else
/// Tells when an IPv4 address of this Mac comes or goes: another Wi-Fi, waking up, a
/// tunnel. `onChange` runs on the main queue.
final class RemoteNetworkWatch {
    private var store: SCDynamicStore?
    private let onChange: () -> Void

    init?(onChange: @escaping () -> Void) {
        self.onChange = onChange
        var context = SCDynamicStoreContext(version: 0, info: Unmanaged.passUnretained(self).toOpaque(),
                                            retain: nil, release: nil, copyDescription: nil)
        guard let store = SCDynamicStoreCreate(nil, "OKPlayer.Remote" as CFString, { _, _, info in
            guard let info else { return }
            Unmanaged<RemoteNetworkWatch>.fromOpaque(info).takeUnretainedValue().onChange()
        }, &context) else { return nil }
        let everyInterface = SCDynamicStoreKeyCreateNetworkInterfaceEntity(
            nil, kSCDynamicStoreDomainState, kSCCompAnyRegex, kSCEntNetIPv4)
        guard SCDynamicStoreSetNotificationKeys(store, nil, [everyInterface] as CFArray),
              SCDynamicStoreSetDispatchQueue(store, .main) else { return nil }
        self.store = store
    }

    // Released on the main queue, where it is also called: nothing comes later.
    deinit { if let store { SCDynamicStoreSetDispatchQueue(store, nil) } }
}
#endif
