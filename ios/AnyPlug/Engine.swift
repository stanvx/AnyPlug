import AnyPlugCore
import Foundation

struct EngineError: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

/// What the engine reports about itself, see `anyplug_status`.
struct EngineStatus: Decodable, Equatable, Sendable {
    struct Computer: Decodable, Equatable, Identifiable, Sendable {
        let name: String
        let fingerprint: String
        var id: String { fingerprint }
    }

    struct Controller: Decodable, Equatable, Sendable {
        let controller: Int
        /// The computer that uses it.
        let fingerprint: String?
    }

    var sharing = false
    var pairing = false
    var computers: [Computer] = []
    var controllers: [Controller] = []
}

/// Swift side of `anyplug.h`.
///
/// The C functions may be called from any thread, hence `Sendable`. All except
/// `setState` can take a moment and are for a background queue.
final class Engine: @unchecked Sendable {
    /// Kept alive by the engine, which passes a pointer to it to `changed`.
    private final class Observer {
        let changed: @Sendable () -> Void
        init(_ changed: @escaping @Sendable () -> Void) { self.changed = changed }
    }

    private let handle: OpaquePointer
    private let observer: Observer

    /// `changed` is called on a thread of the engine.
    init(directory: URL, name: String, changed: @escaping @Sendable () -> Void) throws {
        let observer = Observer(changed)
        var error: UnsafeMutablePointer<CChar>?
        let handle = anyplug_open(
            directory.path, name,
            { context in
                guard let context else { return }
                Unmanaged<Observer>.fromOpaque(context).takeUnretainedValue().changed()
            },
            Unmanaged.passUnretained(observer).toOpaque(), &error)
        guard let handle else { throw EngineError(message: Self.take(error)) }
        self.handle = handle
        self.observer = observer
    }

    deinit {
        // No callback after this returns, so the observer may go.
        anyplug_close(handle)
    }

    func start(port: UInt16) throws -> UInt16 {
        var error: UnsafeMutablePointer<CChar>?
        let port = anyplug_start(handle, port, &error)
        guard port != 0 else { throw EngineError(message: Self.take(error)) }
        return port
    }

    func stop() { anyplug_stop(handle) }

    func setConnected(_ controller: Int, _ connected: Bool) {
        anyplug_set_connected(handle, UInt8(controller), connected)
    }

    func setState(_ controller: Int, _ state: AnyPlugState) {
        var state = state
        anyplug_set_state(handle, UInt8(controller), &state)
    }

    func openPairing(minutes: UInt32) throws -> String {
        var error: UnsafeMutablePointer<CChar>?
        guard let code = anyplug_open_pairing(handle, minutes, &error) else {
            throw EngineError(message: Self.take(error))
        }
        return Self.take(code)
    }

    func closePairing() { anyplug_close_pairing(handle) }

    func forget(_ fingerprint: String) throws {
        var error: UnsafeMutablePointer<CChar>?
        guard anyplug_forget(handle, fingerprint, &error) else {
            throw EngineError(message: Self.take(error))
        }
    }

    func status() -> EngineStatus? {
        guard let json = anyplug_status(handle) else { return nil }
        return try? JSONDecoder().decode(EngineStatus.self, from: Data(Self.take(json).utf8))
    }

    private static func take(_ text: UnsafeMutablePointer<CChar>?) -> String {
        guard let text else { return "Unknown error" }
        defer { anyplug_string_free(text) }
        return String(cString: text)
    }
}
