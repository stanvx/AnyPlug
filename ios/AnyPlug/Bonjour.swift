import Foundation
import dnssd

/// Advertises the server the way the desktop server does, see PROTOCOL.md.
///
/// The system's Bonjour service does it. Sending multicast packets ourselves
/// would need an entitlement from Apple.
@MainActor
final class Bonjour {
    enum Failure: Equatable {
        /// The user has not allowed access to the local network.
        case denied
        case other(Int32)
    }

    private var service: DNSServiceRef?
    private var failed: ((Failure) -> Void)?

    /// Calls `failed` on the main thread.
    func advertise(name: String, port: UInt16, failed: @escaping (Failure) -> Void) {
        withdraw()
        self.failed = failed
        let txt = Self.txtRecord(["version=1.1.1", "pairing=required"])
        let error = DNSServiceRegister(
            &service, 0, 0, name, "_usbip._tcp", nil, nil, port.bigEndian,
            UInt16(txt.count), txt,
            { _, _, error, _, _, _, context in
                guard Int(error) != kDNSServiceErr_NoError, let context else { return }
                let bonjour = Unmanaged<Bonjour>.fromOpaque(context).takeUnretainedValue()
                // Bound to the main queue below.
                MainActor.assumeIsolated { bonjour.report(error) }
            },
            Unmanaged.passUnretained(self).toOpaque())
        if Int(error) == kDNSServiceErr_NoError, let service {
            DNSServiceSetDispatchQueue(service, .main)
        } else {
            report(error)
        }
    }

    func withdraw() {
        failed = nil
        // Ends the callbacks as well, since this is the queue they run on.
        if let service { DNSServiceRefDeallocate(service) }
        service = nil
    }

    private func report(_ error: DNSServiceErrorType) {
        failed?(Int(error) == kDNSServiceErr_PolicyDenied ? .denied : .other(error))
    }

    nonisolated static func txtRecord(_ entries: [String]) -> [UInt8] {
        entries.flatMap { [UInt8($0.utf8.count)] + Array($0.utf8) }
    }
}
