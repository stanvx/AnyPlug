# AnyPlug

Plug a USB device into one computer and use it on another, over the network.

The receiving computer loads the device's real driver, as if the device were
plugged in there. So a steering wheel keeps its force feedback and a drive stays
a drive, which controller forwarding in streaming programs cannot offer. AnyPlug
uses USB/IP, the protocol of the Linux kernel, and adds pairing and encryption.

The computer with the device is the **server**, the one that uses it is the
**client**.

**Status: alpha.** It works in our Linux test machine with simulated USB devices.
Nobody has reported results with real devices yet;
[docs/HARDWARE-TESTS.md](docs/HARDWARE-TESTS.md) is a checklist for trying.

## What works where

| | Share its devices (server) | Use devices of others (client) |
|---|---|---|
| **Linux** x86_64 | Tested in a virtual machine | Tested in a virtual machine. Needs root and the kernel module `vhci-hcd` |
| **Linux** arm64, armv7, such as Raspberry Pi 2 and newer | Same program, not tested on a device | Same program, not tested on a device |
| **Windows** 10 (1903) and 11 | Written, not tested on hardware. Only devices with the WinUSB driver, so [not controllers, keyboards and mice as they come](docs/SETUP.md#which-devices-can-be-shared) | Written, not tested on hardware. Needs the separate [usbip-win2](https://github.com/vadimgrn/usbip-win2) driver |
| **macOS** 11 and newer | Written, never run on a Mac | Written, never run on a Mac. Needs a signing permission that Apple has to grant first |
| **Android** 9 and newer, **Android TV** 8 and newer | Written, not tested on hardware | Only rooted devices whose kernel has `vhci-hcd`. Others: not possible |
| **iPhone, iPad** | Game controllers only, as a [virtual gamepad](docs/IOS.md). App written, not built or tested yet. iOS gives apps no access to other USB devices | Not possible |
| Raspberry Pi 1 and Zero (ARMv6), RISC-V | No build | No build |

Webcams, microphones and other audio devices (isochronous transfers) are
[out of scope](docs/adr/0002-v1-device-scope.md) for now.

## Quick start: a controller from one Linux computer on another

The installer needs a release later than v0.5.1. There is none yet, so build the
programs first ([Rust](https://rustup.rs) and a C compiler are needed):

```bash
git clone https://github.com/stanvx/AnyPlug && cd AnyPlug
cargo build --release -p usbip-server -p usbip-client
```

**1. On the computer with the controller**

```bash
sudo packaging/install.sh server --from target/release
sudo usbip-server list      # shows your devices
sudo usbip-server pair      # shows a code such as 7K2M-Q9XD-4HVT
```

**2. On the computer you play on**, with the address and code from step 1

```bash
sudo packaging/install.sh client --from target/release
sudo usbip-client pair 192.168.1.20 7K2M-Q9XD-4HVT
sudo usbip-client list 192.168.1.20
sudo usbip-client connect 192.168.1.20 1-2      # the bus ID from the list
```

The controller is now a device of the second computer, until you press Ctrl+C.
The first one cannot use it meanwhile.

Once there is a release, this replaces the build and `--from`:

```bash
curl -fsSL https://raw.githubusercontent.com/stanvx/AnyPlug/main/packaging/install.sh | sudo sh -s -- server
```

Windows, macOS, Android, connecting at every start, updating and removing:
[docs/SETUP.md](docs/SETUP.md).

## Security

- Only computers that were paired once can see or use devices. A code works once
  and for five minutes.
- Paired connections are authenticated and encrypted (Noise, AES-256-GCM).
- `--allow-unpaired` turns both off, for clients that cannot pair, such as the
  `usbip` tool of Linux. Then everybody who can reach the port can read your
  keyboard.
- A paired computer may use every device that the server shares, unless
  `usbip-server limit` names the ones it may use. `--allow` limits what the
  server shares with anybody.
- The code has not been audited. See [SECURITY.md](SECURITY.md).

## Latency

Measured in an emulated virtual machine, where everything is slower than on real
hardware: AnyPlug's server adds 1.4 ms to an input report, the Linux kernel's own
USB/IP server 0.9 ms. Encryption costs about 0.1 ms more. We have not measured
Wi-Fi, Ethernet or real devices; your network usually dominates.
[docs/PERFORMANCE.md](docs/PERFORMANCE.md) has the method and the numbers.

## Documentation

| | |
|---|---|
| [SETUP](docs/SETUP.md) | Installation and use on every platform |
| [TROUBLESHOOTING](docs/TROUBLESHOOTING.md) | When something does not work |
| [TAILSCALE](docs/TAILSCALE.md) | Over the internet |
| [MOONLIGHT](docs/MOONLIGHT.md) | Next to Moonlight, Sunshine and Steam Remote Play |
| [DOCKER](docs/DOCKER.md), [Home Assistant](homeassistant/addon/README.md) | Server in a container |
| [ANDROID-TV](docs/ANDROID-TV.md) | Android TV |
| [PORTS](docs/api/PORTS.md) | Ports, REST API and web console |
| [HARDWARE-TESTS](docs/HARDWARE-TESTS.md) | Checklist for real devices |
| [BUILDING](docs/BUILDING.md), [CONTRIBUTING](CONTRIBUTING.md) | Development |
| [ARCHITECTURE](ARCHITECTURE.md), [PROTOCOL](PROTOCOL.md), [ROADMAP](ROADMAP.md) | How it works, and what is missing |

## License

MIT, see [LICENSE](LICENSE).
