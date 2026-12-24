import Foundation

/// Addresses at which computers can reach this device.
enum Addresses {
    struct Address: Equatable, Hashable {
        let text: String
        let isTailscale: Bool
    }

    static func current() -> [Address] {
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0, let first = list else { return [] }
        defer { freeifaddrs(list) }
        var found: [Address] = []
        for entry in sequence(first: first, next: { $0.pointee.ifa_next }) {
            guard let address = entry.pointee.ifa_addr,
                Int32(address.pointee.sa_family) == AF_INET,
                entry.pointee.ifa_flags & UInt32(IFF_UP) != 0
            else { continue }
            var text = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            guard getnameinfo(
                address, socklen_t(address.pointee.sa_len), &text, socklen_t(text.count),
                nil, 0, NI_NUMERICHOST) == 0
            else { continue }
            let interface = String(cString: entry.pointee.ifa_name)
            if let address = classify(String(cString: text), interface: interface) {
                found.append(address)
            }
        }
        return found
    }

    /// Wi-Fi and wired networks are `en` interfaces. Tailscale is a VPN
    /// (`utun`) with addresses in 100.64.0.0/10; mobile carriers use the same
    /// range, on other interfaces.
    static func classify(_ text: String, interface: String) -> Address? {
        if interface.hasPrefix("en") {
            return Address(text: text, isTailscale: false)
        }
        let parts = text.split(separator: ".").compactMap { Int($0) }
        if interface.hasPrefix("utun"), parts.count == 4, parts[0] == 100,
            (64..<128).contains(parts[1])
        {
            return Address(text: text, isTailscale: true)
        }
        return nil
    }
}
