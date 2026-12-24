import AnyPlugCore
import Combine
import GameController

/// The game controllers connected to this device. Up to four are shared, each
/// in a slot that it keeps until it is disconnected.
@MainActor
final class Controllers: ObservableObject {
    struct Item: Identifiable, Equatable {
        let id: Int
        let name: String
        let battery: Float?
    }

    @Published private(set) var items: [Item] = []
    /// Connected, but too basic or one too many.
    @Published private(set) var unusable: [String] = []

    private let engine: Engine
    private var slots = [GCController?](repeating: nil, count: Int(ANYPLUG_CONTROLLERS))
    private var observers: [AnyCancellable] = []
    /// Input goes from here straight to the network, without the main thread.
    private let input = DispatchQueue(label: "com.anyplug.input", qos: .userInteractive)

    init(engine: Engine) {
        self.engine = engine
        for name in [Notification.Name.GCControllerDidConnect, .GCControllerDidDisconnect] {
            NotificationCenter.default.publisher(for: name)
                .receive(on: DispatchQueue.main)
                .sink { [weak self] _ in MainActor.assumeIsolated { self?.refresh() } }
                .store(in: &observers)
        }
        refresh()
    }

    /// Also updates the battery levels, which nobody announces.
    func refresh() {
        let present = GCController.controllers()
        for (slot, controller) in slots.enumerated() {
            if let controller, !present.contains(where: { $0 === controller }) {
                controller.extendedGamepad?.valueChangedHandler = nil
                slots[slot] = nil
                engine.setConnected(slot, false)
            }
        }
        var left: [String] = []
        for controller in present where !slots.contains(where: { $0 === controller }) {
            if let gamepad = controller.extendedGamepad,
                let slot = slots.firstIndex(where: { $0 == nil })
            {
                slots[slot] = controller
                attach(gamepad, of: controller, to: slot)
            } else {
                left.append(Self.name(of: controller))
            }
        }
        unusable = left
        items = slots.enumerated().compactMap { slot, controller in
            controller.map {
                Item(id: slot, name: Self.name(of: $0), battery: $0.battery?.batteryLevel)
            }
        }
    }

    private func attach(_ gamepad: GCExtendedGamepad, of controller: GCController, to slot: Int) {
        // Otherwise iOS keeps these for itself, for screenshots and the like.
        let system: [GCControllerButtonInput?] = [
            gamepad.buttonHome, gamepad.buttonOptions, gamepad.buttonMenu,
        ]
        for button in system {
            button?.preferredSystemGestureState = .disabled
        }
        controller.playerIndex = GCControllerPlayerIndex(rawValue: slot) ?? .indexUnset
        controller.handlerQueue = input
        let engine = engine
        gamepad.valueChangedHandler = { gamepad, _ in
            engine.setState(slot, AnyPlugState(gamepad))
        }
        engine.setConnected(slot, true)
        engine.setState(slot, AnyPlugState(gamepad))
    }

    private static func name(of controller: GCController) -> String {
        controller.vendorName ?? controller.productCategory
    }
}

extension AnyPlugState {
    init(_ gamepad: GCExtendedGamepad) {
        self.init()
        let buttons: [(GCControllerButtonInput?, Int)] = [
            (gamepad.buttonA, ANYPLUG_A), (gamepad.buttonB, ANYPLUG_B),
            (gamepad.buttonX, ANYPLUG_X), (gamepad.buttonY, ANYPLUG_Y),
            (gamepad.leftShoulder, ANYPLUG_LEFT_SHOULDER),
            (gamepad.rightShoulder, ANYPLUG_RIGHT_SHOULDER),
            (gamepad.buttonOptions, ANYPLUG_SELECT), (gamepad.buttonMenu, ANYPLUG_START),
            (gamepad.buttonHome, ANYPLUG_HOME),
            (gamepad.leftThumbstickButton, ANYPLUG_LEFT_STICK),
            (gamepad.rightThumbstickButton, ANYPLUG_RIGHT_STICK),
            (gamepad.dpad.up, ANYPLUG_UP), (gamepad.dpad.down, ANYPLUG_DOWN),
            (gamepad.dpad.left, ANYPLUG_LEFT), (gamepad.dpad.right, ANYPLUG_RIGHT),
        ]
        for (button, bit) in buttons where button?.isPressed == true {
            self.buttons |= UInt16(bit)
        }
        left_x = gamepad.leftThumbstick.xAxis.value
        left_y = gamepad.leftThumbstick.yAxis.value
        right_x = gamepad.rightThumbstick.xAxis.value
        right_y = gamepad.rightThumbstick.yAxis.value
        left_trigger = gamepad.leftTrigger.value
        right_trigger = gamepad.rightTrigger.value
    }
}
