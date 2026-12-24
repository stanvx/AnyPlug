import SwiftUI
import UIKit

/// Turns sharing on and off, and keeps what the screens show.
///
/// iOS suspends an app that is not in front: it gets no input from controllers,
/// and its connections die. So sharing stops when the app goes to the
/// background, and starts again when it returns.
@MainActor
final class Sharing: ObservableObject {
    enum State: Equatable {
        case off
        case starting
        case on
        case failed(String)
    }

    nonisolated static let port: UInt16 = 3240

    @Published private(set) var state = State.off
    @Published private(set) var status = EngineStatus()
    @Published private(set) var addresses: [Addresses.Address] = []
    @Published private(set) var discovery: Bonjour.Failure?
    @Published var problem: String?
    /// What the user chose. Remembered.
    @Published private(set) var isWanted: Bool

    let engine: Engine
    private let bonjour = Bonjour()
    /// Calls to the engine that can take a moment, in order.
    private let work = DispatchQueue(label: "com.anyplug.engine", qos: .userInitiated)
    private var isInFront = false
    /// Tells a late answer from the current one.
    private var attempt = 0

    init() throws {
        let directory = try Self.keyDirectory()
        // Set below; the engine only calls while it is sharing.
        let relay = Relay()
        engine = try Engine(directory: directory, name: UIDevice.current.name) {
            DispatchQueue.main.async { MainActor.assumeIsolated { relay.changed?() } }
        }
        isWanted = UserDefaults.standard.object(forKey: "sharing") as? Bool ?? true
        relay.changed = { [weak self] in self?.updateStatus() }
        updateStatus()
    }

    @MainActor
    private final class Relay {
        var changed: (() -> Void)?
        nonisolated init() {}
    }

    /// The keys stay on this device, encrypted until it is first unlocked.
    private static func keyDirectory() throws -> URL {
        let files = FileManager.default
        var directory = try files.url(
            for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true
        ).appendingPathComponent("keys", isDirectory: true)
        try files.createDirectory(
            at: directory, withIntermediateDirectories: true,
            attributes: [
                .posixPermissions: 0o700,
                .protectionKey: FileProtectionType.completeUntilFirstUserAuthentication,
            ])
        // A restored backup on another device would be a second one with the
        // same identity.
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try directory.setResourceValues(values)
        return directory
    }

    // MARK: On and off

    func setWanted(_ wanted: Bool) {
        isWanted = wanted
        UserDefaults.standard.set(wanted, forKey: "sharing")
        apply()
    }

    func setInFront(_ inFront: Bool) {
        guard inFront != isInFront else { return }
        isInFront = inFront
        apply()
    }

    func retry() { apply() }

    private func apply() {
        attempt += 1
        let shares = isWanted && isInFront
        // The screen would otherwise lock, and end sharing.
        UIApplication.shared.isIdleTimerDisabled = shares
        shares ? start() : stop()
    }

    private func start() {
        if state != .on { state = .starting }
        addresses = Addresses.current()
        run { try $0.start(port: Self.port) } then: { [attempt] sharing, result in
            guard sharing.attempt == attempt else { return }
            switch result {
            case .success(let port):
                sharing.state = .on
                sharing.discovery = nil
                sharing.bonjour.advertise(name: UIDevice.current.name, port: port) {
                    [weak sharing] in sharing?.discovery = $0
                }
            case .failure(let error):
                sharing.state = .failed(error.localizedDescription)
                UIApplication.shared.isIdleTimerDisabled = false
            }
            sharing.updateStatus()
        }
    }

    private func stop() {
        state = .off
        bonjour.withdraw()
        // Time to say goodbye to the computers before iOS suspends the app.
        let application = UIApplication.shared
        var task = UIBackgroundTaskIdentifier.invalid
        let end = {
            guard task != .invalid else { return }
            application.endBackgroundTask(task)
            task = .invalid
        }
        task = application.beginBackgroundTask(withName: "stop sharing") { end() }
        run { $0.stop() } then: { sharing, _ in
            sharing.updateStatus()
            end()
        }
    }

    // MARK: Pairing

    func openPairing(minutes: UInt32, then: @escaping (Result<String, Error>) -> Void) {
        run { try $0.openPairing(minutes: minutes) } then: { sharing, code in
            sharing.updateStatus()
            then(code)
        }
    }

    func closePairing() {
        run { $0.closePairing() } then: { sharing, _ in sharing.updateStatus() }
    }

    func forget(_ computer: EngineStatus.Computer) {
        run { try $0.forget(computer.fingerprint) } then: { sharing, result in
            if case .failure(let error) = result { sharing.problem = error.localizedDescription }
            sharing.updateStatus()
        }
    }

    /// Name of the computer that uses a controller.
    func user(of controller: Int) -> String? {
        let use = status.controllers.first { $0.controller == controller }
        guard let fingerprint = use?.fingerprint else { return nil }
        return status.computers.first { $0.fingerprint == fingerprint }?.name
    }

    func isConnected(_ computer: EngineStatus.Computer) -> Bool {
        status.controllers.contains { $0.fingerprint == computer.fingerprint }
    }

    private func updateStatus() {
        run { $0.status() } then: { sharing, status in
            guard case .success(let status?) = status, status != sharing.status else { return }
            sharing.status = status
        }
    }

    /// Call the engine in the background, and come back.
    private func run<Value: Sendable>(
        _ call: @escaping @Sendable (Engine) throws -> Value,
        then: @escaping @MainActor (Sharing, Result<Value, Error>) -> Void
    ) {
        let engine = engine
        Task {
            let result: Result<Value, Error> = await withCheckedContinuation { continuation in
                work.async { continuation.resume(returning: Result { try call(engine) }) }
            }
            then(self, result)
        }
    }
}
