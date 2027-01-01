import Foundation

/// The IPv4 address of this phone in the Wi-Fi, and the mask of that network.
enum WiFi {
    static var address: (own: String?, mask: String?) {
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return (nil, nil) }
        defer { freeifaddrs(list) }
        var next = list
        while let entry = next?.pointee {
            next = entry.ifa_next
            guard String(cString: entry.ifa_name) == "en0", entry.ifa_flags & UInt32(IFF_UP) != 0,
                  entry.ifa_addr?.pointee.sa_family == UInt8(AF_INET) else { continue }
            return (text(entry.ifa_addr), text(entry.ifa_netmask))
        }
        return (nil, nil)
    }

    private static func text(_ address: UnsafeMutablePointer<sockaddr>?) -> String? {
        guard let address else { return nil }
        var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
        guard getnameinfo(address, socklen_t(MemoryLayout<sockaddr_in>.size), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 else { return nil }
        return String(cString: host)
    }
}
