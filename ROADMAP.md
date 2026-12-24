# Roadmap

A checked item works in the automated tests named with it. "Written" means that
the code exists, but nobody has seen it work on the real thing.

## Before 1.0

- [ ] The [hardware checklist](docs/HARDWARE-TESTS.md) on real devices, first of
  all Linux to Linux and Linux to Windows
- [ ] A release with the current installers and Docker image
- [ ] Pairing in the Android apps
- [ ] Latency over Ethernet, Wi-Fi and Tailscale, measured

## Works in automated tests

- [x] Linux server and client: input devices, storage, serial, control, bulk and
  interrupt transfers, cancelling, errors (`ci/e2e/suite-core.sh`)
- [x] Interoperates with Linux's own `usbip` and `usbipd`
  (`ci/e2e/suite-interop.sh`)
- [x] Hotplug, and reconnecting after a lost connection (`suite-core.sh`)
- [x] Pairing, encrypted sessions, revocation (`suite-core.sh`,
  `server/usbip-server/tests/pairing.rs`)
- [x] IPv6 (`suite-core.sh`)
- [x] A device in use is refused to other clients (`tests/loopback.rs`)
- [x] REST API with token and events (`tests/api.rs`)
- [x] Installation, update and removal on Linux with systemd
  (`ci/test-installer.sh`)

## Written, unconfirmed

- [ ] Windows: window, command line, service, installer, client with usbip-win2
- [ ] macOS server
- [ ] macOS client, which also needs an entitlement from Apple
  ([ADR 004](docs/adr/004-macos-driverkit-vhci.md))
- [ ] Android phone and TV: sharing, and using devices when rooted
- [ ] arm64 and armv7 on a real board
- [ ] Discovery and connections through Tailscale
- [ ] Playing next to Moonlight and Sunshine
- [ ] Lakka and LibreELEC installation
- [ ] Home Assistant add-on
- [ ] Docker on a NAS

## Later

- Audio devices and webcams (isochronous transfers), [ADR 0002](docs/adr/0002-v1-device-scope.md)
- A transport that does not stall on lost packets, [ADR 0006](docs/adr/0006-datagram-transport.md)
- Permissions per client
- Signed Windows and macOS programs, store listings, distribution packages
- A ready-made system image for the Raspberry Pi

Not planned, because the systems do not allow it: sharing USB devices other
than game controllers from an iPhone or iPad, and using remote devices on Android without root.
