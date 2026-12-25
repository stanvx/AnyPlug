# iPhone and iPad

The app shares game controllers that are connected to an iPhone or iPad with a
computer. The computer imports them with its normal AnyPlug client.

**Status:** the engine is tested on Linux, where a kernel attaches the gamepad
(`virtual_gamepad` in `ci/e2e/suite-core.sh`). The app itself builds for
the simulator in CI, but nobody has run it yet, on a simulator or a device.

## What it can do

iOS gives apps no access to USB devices. The only exception that helps here is
Apple's GameController framework, which reports buttons and sticks. The app
therefore does not forward your controller; it exports a **virtual USB gamepad**
that repeats its input. So:

- Only controllers work, not keyboards, wheels, drives or other devices.
- Up to four at a time, each as a gamepad of its own.
- Rumble, gyroscope, touchpad, lights and audio of the controller do not work.
  Rumble cannot: a standard HID gamepad has no rumble that games on Windows or
  Linux would use.
- **The app has to stay open on the screen.** iOS suspends other apps, takes
  their sockets away ([TN2277](https://developer.apple.com/library/archive/technotes/tn2277/_index.html)),
  and only sends controller input to the app in front. The app keeps the screen
  awake while it shares, and resumes when you return to it. The client on the
  computer reconnects by itself.

## Use

1. Connect the controller to the iPhone, over Bluetooth or with a cable.
2. Open AnyPlug and allow access to the local network.
3. Tap **Pair a computer** and enter the code on the computer, or run
   `usbip-client pair ADDRESS CODE`.
4. Connect to the gamepad: `usbip-client connect ADDRESS 1-1`. The second
   controller is `1-2`, and so on.

With Tailscale on both devices, use the Tailscale address that the app shows.
Discovery does not work across a tailnet.

## How computers see the gamepad

As `AnyPlug Gamepad`, a USB HID device of the class *Game Pad* with 11 buttons, a
hat switch for the directional pad, two sticks and two analog triggers.

| | |
|---|---|
| Linux | The generic HID driver gives it the axes and buttons of a wired Xbox controller, as in the [gamepad specification](https://docs.kernel.org/input/gamepad.html). SDL, which many games use, [maps such devices by itself](https://github.com/libsdl-org/SDL/blob/main/src/joystick/linux/SDL_sysjoystick.c) (`LINUX_JoystickGetGamepadMapping`). |
| Windows | A DirectInput device. **Games that only support XInput do not see it**: XInput [does not recognize such devices](https://learn.microsoft.com/windows/win32/xinput/xinput-and-directinput). Many games are among them. |
| Steam, both | Turn on Steam Input for [generic controllers](https://partner.steamgames.com/doc/features/steam_controller/getting_started_for_players) and assign the buttons once. Games then [get an Xbox controller](https://partner.steamgames.com/doc/features/steam_controller/steam_input_gamepad_emulation_bestpractices), so XInput games work as well. |

On Windows this means: start games through Steam, also those from elsewhere
("Add a Non-Steam Game"). Presenting the gamepad as an Xbox controller would
avoid that, but it would mean using Microsoft's vendor ID and protocol.

### USB ID

The gamepad uses `1209:0001`, which [pid.codes](https://pid.codes/1209/0001/)
reserves for private tests. It **must not be released like this**. Get a product
ID, for example from [pid.codes](https://pid.codes/howto/) (free for open source
projects), and change `VENDOR_ID` and `PRODUCT_ID` in
`server/usbip-server/src/virtual_gamepad/descriptors.rs` and `GAMEPAD_ID` in
`ci/e2e/suite-core.sh`.

## Latency

A change goes from the callback of the controller straight to the network, on
the same thread. The endpoint is polled every millisecond, but does not send
anything unless something changed. If the network is slow, positions of sticks
and triggers in between are skipped; button presses never are, however short,
unless they are more than a second old.

## Build

Needs a Mac with Xcode 15 or newer, [Rust](https://rustup.rs) and
[XcodeGen](https://github.com/yonaskolb/XcodeGen).

```bash
cd ios
xcodegen
open AnyPlug.xcodeproj
```

Select your team under *Signing & Capabilities*. The build runs
`ios/build-rust.sh`, which compiles the engine for the platform that Xcode
builds for. Tests, without a device or signing:

```bash
xcodebuild test -project AnyPlug.xcodeproj -scheme AnyPlug \
    -destination 'platform=iOS Simulator,name=iPhone 15'
```

The engine alone, on any computer: `cargo test --manifest-path ios/rust/Cargo.toml`.

To try the gamepad without a phone, let the desktop server play a script:

```bash
printf 'a\nwait 500\nlx=32767 rt=1023\nwait 500\n\n' > input
usbip-server --virtual-gamepad input
```

## Parts

| Path | |
|---|---|
| `server/usbip-server/src/virtual_gamepad/` | the gamepad: descriptors, requests, and which report comes next |
| `ios/rust/` | the engine as a static library; `include/anyplug.h` has the rules for memory and threads |
| `ios/AnyPlug/` | the app, in SwiftUI |

`usbip-server` is built without its default feature `desktop`, so neither libusb,
the REST API nor its own mDNS are in the app. Bonjour advertises it instead,
since sending multicast packets directly needs an entitlement from Apple.

The keys are in a directory of the app that is encrypted until the device is
first unlocked, and that is left out of backups.

## Before a release

- An Apple Developer team, and an app icon (`AppIcon` is empty).
- A USB product ID, see above.
- Tests on real devices: input from Xbox, PlayStation and Switch controllers,
  the permission for the local network, going to the background and back.
- Your answer to Apple's question about encryption at the first upload
  (`ITSAppUsesNonExemptEncryption`, deliberately not set in `project.yml`): the app uses standard
  algorithms, but its own implementation and not that of iOS.
