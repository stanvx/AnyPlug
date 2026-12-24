import SwiftUI

struct ContentView: View {
    @ObservedObject var sharing: Sharing
    @ObservedObject var controllers: Controllers
    @State private var isPairing = false
    @State private var forgetting: EngineStatus.Computer?

    var body: some View {
        NavigationStack {
            List {
                sharingSection
                controllerSection
                computerSection
            }
            .navigationTitle("AnyPlug")
            .refreshable { controllers.refresh() }
        }
        .sheet(isPresented: $isPairing) { PairingView(sharing: sharing) }
        .alert("Something went wrong", isPresented: hasProblem) {
            Button("Close", role: .cancel) {}
        } message: {
            Text(sharing.problem ?? "")
        }
    }

    private var hasProblem: Binding<Bool> {
        Binding { sharing.problem != nil } set: { if !$0 { sharing.problem = nil } }
    }

    // MARK: Sharing

    private var sharingSection: some View {
        Section {
            Toggle(isOn: Binding { sharing.isWanted } set: { sharing.setWanted($0) }) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Share controllers").font(.headline)
                    Text(summary).font(.subheadline).foregroundStyle(.secondary)
                }
            }
            if case .failed(let reason) = sharing.state {
                VStack(alignment: .leading, spacing: 8) {
                    Label("Sharing could not start", systemImage: "exclamationmark.triangle")
                    Text(reason).font(.subheadline).foregroundStyle(.secondary)
                    Button("Try again") { sharing.retry() }
                }
            }
            if sharing.discovery == .denied {
                VStack(alignment: .leading, spacing: 8) {
                    Label("Computers cannot find this device", systemImage: "wifi.exclamationmark")
                    Text("AnyPlug is not allowed to use the local network.")
                        .font(.subheadline).foregroundStyle(.secondary)
                    if let settings = URL(string: UIApplication.openSettingsURLString) {
                        Link("Open Settings", destination: settings)
                    }
                }
            } else if case .other(let code)? = sharing.discovery {
                Text("Computers cannot find this device by itself (error \(code)). Connect with its address instead.")
            }
            if sharing.state == .on {
                ForEach(sharing.addresses, id: \.self) { address in
                    LabeledContent(address.isTailscale ? "Tailscale address" : "Address") {
                        Text(address.text).monospacedDigit().textSelection(.enabled)
                    }
                }
            }
        } footer: {
            Text("Keep AnyPlug open while you play. iOS stops the controller and the connection as soon as you switch to another app or lock the screen. The screen stays on while sharing, which uses more battery.")
        }
    }

    private var summary: LocalizedStringKey {
        switch sharing.state {
        case .off: return sharing.isWanted ? "Paused" : "Off"
        case .starting: return "Starting"
        case .failed: return "Not sharing"
        case .on:
            let used = sharing.status.controllers.filter { $0.fingerprint != nil }.count
            if used > 0 { return "In use by a computer" }
            return sharing.status.computers.isEmpty
                ? "On. Pair a computer to begin" : "On. Waiting for a computer"
        }
    }

    // MARK: Controllers

    private var controllerSection: some View {
        Section("Controllers") {
            if controllers.items.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Label("No controller connected", systemImage: "gamecontroller")
                    Text("Connect one in Settings under Bluetooth, or with a cable.")
                        .font(.subheadline).foregroundStyle(.secondary)
                }
            }
            ForEach(controllers.items) { item in
                HStack {
                    Image(systemName: "gamecontroller.fill")
                        .foregroundStyle(.tint).accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(item.name)
                        Text(use(of: item)).font(.subheadline).foregroundStyle(.secondary)
                    }
                    Spacer()
                    // Some controllers report 0 when they do not know.
                    if let battery = item.battery, battery > 0 {
                        Text(battery, format: .percent.precision(.fractionLength(0)))
                            .font(.subheadline).foregroundStyle(.secondary)
                            .accessibilityLabel("Battery \(Int(battery * 100)) percent")
                    }
                }
                .accessibilityElement(children: .combine)
            }
            ForEach(controllers.unusable, id: \.self) { name in
                VStack(alignment: .leading, spacing: 2) {
                    Text(name)
                    Text("Not shared. AnyPlug shares up to four controllers that have two sticks.")
                        .font(.subheadline).foregroundStyle(.secondary)
                }
            }
        }
    }

    private func use(of item: Controllers.Item) -> LocalizedStringKey {
        if let computer = sharing.user(of: item.id) { return "Used by \(computer)" }
        return sharing.state == .on ? "Ready" : "Not shared"
    }

    // MARK: Computers

    private var computerSection: some View {
        Section {
            ForEach(sharing.status.computers) { computer in
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(computer.name)
                        Text(sharing.isConnected(computer) ? "Connected" : "Not connected")
                            .font(.subheadline).foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                    Spacer()
                    Button("Remove", role: .destructive) { forgetting = computer }
                        .buttonStyle(.borderless)
                        .accessibilityLabel("Remove \(computer.name)")
                }
            }
            Button {
                isPairing = true
            } label: {
                Label("Pair a computer", systemImage: "plus")
            }
            .disabled(sharing.state != .on)
        } header: {
            Text("Paired computers")
        } footer: {
            Text("Only paired computers can use your controllers, and the connection is encrypted.")
        }
        .confirmationDialog(
            "Remove \(forgetting?.name ?? "")?",
            isPresented: Binding { forgetting != nil } set: { if !$0 { forgetting = nil } },
            titleVisibility: .visible, presenting: forgetting
        ) { computer in
            Button("Remove computer", role: .destructive) { sharing.forget(computer) }
        } message: { _ in
            Text("It is disconnected and needs a new code to pair again.")
        }
    }
}
