import SwiftUI

@main
struct AnyPlugApp: App {
    @StateObject private var root = Root()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            Group {
                switch root.parts {
                case .success(let parts):
                    ContentView(sharing: parts.sharing, controllers: parts.controllers)
                case .failure(let error):
                    StartFailure(message: error.localizedDescription)
                }
            }
            .onAppear { root.setInFront(phase != .background) }
            .onChange(of: phase) { root.setInFront($0 != .background) }
        }
    }
}

/// Lives as long as the app.
@MainActor
private final class Root: ObservableObject {
    struct Parts {
        let sharing: Sharing
        let controllers: Controllers
    }

    let parts: Result<Parts, Error>

    init() {
        do {
            let sharing = try Sharing()
            let controllers = Controllers(engine: sharing.engine)
            parts = .success(Parts(sharing: sharing, controllers: controllers))
        } catch {
            parts = .failure(error)
        }
    }

    func setInFront(_ inFront: Bool) {
        guard case .success(let parts) = parts else { return }
        parts.sharing.setInFront(inFront)
        if inFront { parts.controllers.refresh() }
    }
}

private struct StartFailure: View {
    let message: String

    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "exclamationmark.triangle").font(.largeTitle).accessibilityHidden(true)
            Text("AnyPlug could not open its keys").font(.headline)
            Text(message).foregroundStyle(.secondary)
            Text("Close the app and open it again. If this keeps happening, install it again; you then have to pair your computers once more.")
        }
        .multilineTextAlignment(.center)
        .padding()
    }
}
