import SwiftUI
import UIKit

struct PairingView: View {
    @ObservedObject var sharing: Sharing
    @Environment(\.dismiss) private var dismiss
    @State private var code: String?
    @State private var failure: String?
    @State private var expires = Date.distantFuture
    @State private var known: Set<String> = []

    private static let minutes: UInt32 = 5

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    if let paired {
                        success(paired)
                    } else if let failure {
                        Label("No code could be made", systemImage: "exclamationmark.triangle")
                            .font(.headline)
                        Text(failure).foregroundStyle(.secondary)
                        Button("Try again", action: requestCode)
                    } else if let code {
                        TimelineView(.periodic(from: .now, by: 1)) { context in
                            if context.date < expires, sharing.status.pairing || isFresh {
                                instructions(code, now: context.date)
                            } else {
                                expired
                            }
                        }
                    } else {
                        ProgressView("Making a code")
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
            .navigationTitle("Pair a computer")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(paired == nil ? "Cancel" : "Done") { dismiss() }
                }
            }
        }
        .onAppear {
            known = Set(sharing.status.computers.map(\.fingerprint))
            requestCode()
        }
        .onDisappear { sharing.closePairing() }
        .onChange(of: paired?.fingerprint) { fingerprint in
            guard fingerprint != nil, let name = paired?.name else { return }
            UIAccessibility.post(notification: .announcement, argument: "Paired with \(name)")
        }
    }

    private var paired: EngineStatus.Computer? {
        sharing.status.computers.first { !known.contains($0.fingerprint) }
    }

    /// The status can be a moment behind the code.
    private var isFresh: Bool {
        expires.timeIntervalSinceNow > Double(Self.minutes) * 60 - 2
    }

    private func requestCode() {
        failure = nil
        code = nil
        sharing.openPairing(minutes: Self.minutes) { result in
            switch result {
            case .success(let new):
                code = new
                expires = Date().addingTimeInterval(Double(Self.minutes) * 60)
            case .failure(let error):
                failure = error.localizedDescription
            }
        }
    }

    @ViewBuilder
    private func instructions(_ code: String, now: Date) -> some View {
        VStack(alignment: .leading, spacing: 20) {
            Text("Enter this code in AnyPlug on the computer:")
            Text(code)
                .font(.system(.largeTitle, design: .monospaced).weight(.semibold))
                .minimumScaleFactor(0.5)
                .lineLimit(1)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 16)
                .background(.quaternary, in: RoundedRectangle(cornerRadius: 12))
                .textSelection(.enabled)
                .accessibilityLabel("Pairing code")
                .accessibilityValue(code.map { String($0) }.joined(separator: " "))
            let left = Int(max(0, expires.timeIntervalSince(now).rounded(.up)))
            Text("It works once, for \(left / 60):\(String(format: "%02d", left % 60)) more.")
                .monospacedDigit().foregroundStyle(.secondary)
            if let address = sharing.addresses.first {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Or run this command there:")
                    Text("usbip-client pair \(address.text) \(code)")
                        .font(.system(.body, design: .monospaced)).textSelection(.enabled)
                }
            }
        }
    }

    private var expired: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("This code no longer works").font(.headline)
            Text("It ran out, or a wrong code was entered too often.").foregroundStyle(.secondary)
            Button("Show a new code", action: requestCode).buttonStyle(.borderedProminent)
        }
    }

    private func success(_ computer: EngineStatus.Computer) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Label("Paired with \(computer.name)", systemImage: "checkmark.circle.fill").font(.headline)
            Text("You can now connect to the controller from that computer. Check that the name is the one you expect.")
                .foregroundStyle(.secondary)
        }
    }
}
