# AnyPlug -- Setup Guide

Complete setup instructions for the USB/IP passthrough system on Linux, Windows, and Android.

> **Protocol:** USB/IP v1.1.1 (`0x0111`) on TCP [port 3240](api/PORTS.md) (wire port)
> **mDNS service type:** `_usbip._tcp.local.`

---

## Table of Contents

- [Linux Server Setup](#linux-server-setup)
- [Linux Client Setup (VHCI)](#linux-client-setup-vhci)
- [Windows Server Setup](#windows-server-setup)
- [Windows Client Setup](#windows-client-setup)
- [macOS Server Setup](#macos-server-setup)
- [macOS Client Setup](#macos-client-setup)
- [Android Setup](#android-setup)
- [Pairing](#pairing)
- [Web console and REST API](#web-console-and-rest-api)
- [mDNS Discovery](#mdns-discovery)
- [Verification](#verification)

---

## Linux Server Setup

### Prerequisites

```bash
sudo apt install libusb-1.0-0-dev pkg-config
# Rust: https://rustup.rs/ (if building from source)
```

### Install

```bash
# Pre-built binary
wget https://github.com/stanvx/anyplug/releases/latest/download/usbip-server-x86_64-linux.tar.gz
tar xzf usbip-server-x86_64-linux.tar.gz
sudo cp usbip-server /usr/local/bin/

# Or build from source
cd ~/anyplug && cargo build --release -p usbip-server
sudo cp target/release/usbip-server /usr/local/bin/
```

### Run

```bash
# Export all USB devices
sudo usbip-server

# Export specific devices only (recommended)
sudo usbip-server --allow 046d:c261 --allow 046d:c262

# Custom port
sudo usbip-server --port 3250

# Allow a client to use the devices, see Pairing
sudo usbip-server pair

# List exportable devices without starting server
usbip-server list
```

### udev Rules

In `/etc/udev/rules.d/99-usbip.rules`:
```
SUBSYSTEM=="usb", ATTRS{idVendor}=="046d", ATTRS{idProduct}=="c261", MODE="0666"
```
Then `sudo udevadm control --reload-rules && sudo udevadm trigger`.

### systemd Service

In `/etc/systemd/system/usbip-server.service`:
```ini
[Unit]
Description=AnyPlug Server
After=network.target
[Service]
Type=simple
ExecStart=/usr/local/bin/usbip-server --allow 046d:c261 --allow 046d:c262
Restart=on-failure
RestartSec=5
[Install]
WantedBy=multi-user.target
```
Then `sudo systemctl daemon-reload && sudo systemctl enable --now usbip-server`.

---

## Linux Client Setup (VHCI)

### Full passthrough (kernel VHCI)

```bash
sudo modprobe vhci-hcd
echo "vhci-hcd" | sudo tee -a /etc/modules
sudo usbip-client pair 192.168.1.100   # once, see Pairing
sudo usbip-client connect 192.168.1.100:3240 1-1
lsusb && dmesg | tail -20  # verify
```

### Auto-discovery via mDNS

```bash
usbip-client --discover
```

---

## Windows Server Setup

Sharing devices needs no driver from AnyPlug, but each shared device must use the **WinUSB** driver.

### Install

Download `anyplug-x86_64-windows.zip` from the [releases page](https://github.com/stanvx/anyplug/releases) and unpack it, or build the installer yourself, see [BUILDING.md](BUILDING.md).

### Which devices can be shared

AnyPlug opens devices with libusb, and libusb can only open devices whose Windows driver allows it. Most devices come with another driver:

| Driver | Typical devices | Can be shared |
|--------|-----------------|---------------|
| `WinUSB`, `libusbK`, `libusb0` | Boards, programmers, some instruments | Yes |
| `HidUsb` | Keyboards, mice, wheels, many controllers | No, Windows keeps input devices to itself |
| `usbccgp` | Composite devices, such as headsets with buttons | No, Windows splits them up |
| Others (`USBSTOR`, `xusb22`, ...) | Drives, Xbox controllers | No, used by that driver |

`anyplug devices` and the "Share devices of this PC" tab show this for every connected device.

To share a device from the lower rows, replace its driver with WinUSB, for example with [Zadig](https://zadig.akeo.ie) (enable *Options > List All Devices*; for a composite device disable *Ignore Hubs or Composite Parents* and choose the parent). The device then **stops working on this PC** until you uninstall that driver in Device Manager and tick the option to delete it. Never do this to your only keyboard or mouse. If that is not acceptable, share the device from Linux instead, where none of this is needed.

### Run

```powershell
anyplug.exe                              # window: tick the devices, "Start sharing"
anyplug.exe serve --allow 046d:c261      # command line, until Ctrl+C
```

Windows asks whether to allow AnyPlug through the firewall; allow it for private networks.

### Service

If installed with the installer, right-click **Install Service** in the start menu and choose *Run as administrator*. By hand, in an elevated Command Prompt:

```bat
sc create AnyPlug binPath= "\"C:\Program Files\AnyPlug\anyplug.exe\" serve --service --allow 046d:c261" start= auto
sc start AnyPlug
```

Only paired computers can use the devices. Run `anyplug.exe pair --service` as administrator to pair one with the service. Without `--allow` the service shares every device that uses WinUSB. `sc stop AnyPlug` ends all sessions and gives the devices back.

---

## Windows Client Setup

### Install the driver

Using remote devices needs [usbip-win2](https://github.com/vadimgrn/usbip-win2), a separate free project (BSD 2-Clause). AnyPlug does not include it.

1. Create a restore point, as that project recommends.
2. Install version **0.9.8.1** from its [releases page](https://github.com/vadimgrn/usbip-win2/releases). It needs Windows 10 version 1903 or later on x64, or Windows 11 on ARM64.
3. Restart Windows.
4. Run `anyplug.exe driver` to check it.

Its layout changes between releases, so AnyPlug refuses older versions. The releases are signed by Microsoft, so test mode is not needed.

### Connect

In the window: enter the server address, click **List devices**, then **Connect**. Or on the command line:

```powershell
anyplug.exe pair-with 192.168.1.100 XXXX-XXXX-XXXX
anyplug.exe list 192.168.1.100
anyplug.exe connect 192.168.1.100 --busid 1-1
```

The port defaults to 3240. No administrator rights are needed. Closing the window, or Ctrl+C, disconnects the device.

With an unpaired server the driver connects by itself, and no traffic passes through AnyPlug. With a paired one the driver connects to AnyPlug on this PC, which adds a little latency, and the driver's own tools show the device at `127.0.0.1` with a random bus ID.

If AnyPlug is killed instead of closed, an unencrypted device stays connected. Connect it again in AnyPlug to take it over, or run `usbip detach --all` from usbip-win2.

---

## macOS Server Setup

> The macOS server compiles, but has not been tested on a Mac yet. Please report what works.

### Install

There is no download for macOS yet. Install Rust and the Xcode command line tools (`xcode-select --install`), then:

```bash
cargo build --release -p usbip-server
sudo install -d /usr/local/bin
sudo install -m 755 target/release/usbip-server /usr/local/bin/
sudo usbip-server --allow 046d:c261
```

### Why root

Devices that macOS has a driver for, such as keyboards, mice, game controllers, disks and serial adapters, have to be taken away from that driver. macOS allows this to root, or to a program signed with the entitlement `com.apple.vm.device-access`, which Apple [intends for virtual machine apps in the Mac App Store](https://developer.apple.com/forums/thread/857175). A background service running as root is what Apple recommends for everybody else. Without root, only devices that no driver uses can be shared, and importing others fails with a hint saying so.

While a device is imported:

- It is gone from this Mac: all its interfaces are taken over together. Do not share your only keyboard or mouse.
- Afterwards macOS resets it and starts its drivers again, which takes a moment. Its bus ID stays the same, its device number changes.
- Eject disks before sharing them. macOS is not asked to unmount them.

The built-in keyboard and trackpad of current MacBooks are not USB devices and are never listed.

### Start at boot

```bash
sudo cp macos/io.github.stanvx.anyplug.server.plist /Library/LaunchDaemons/
sudo chown root:wheel /Library/LaunchDaemons/io.github.stanvx.anyplug.server.plist
sudo launchctl bootstrap system /Library/LaunchDaemons/io.github.stanvx.anyplug.server.plist
tail -f /var/log/anyplug-server.log
```

As it is, the server shares every device. To choose devices, add these lines after `<string>/usr/local/bin/usbip-server</string>` before the `bootstrap` command, once per device:

```xml
<string>--allow</string>
<string>046d:c261</string>
```

To stop and remove it:

```bash
sudo launchctl bootout system/io.github.stanvx.anyplug.server
sudo rm /Library/LaunchDaemons/io.github.stanvx.anyplug.server.plist
```

If the macOS firewall is on, allow incoming connections for `usbip-server` in *System Settings > Network > Firewall*.

### Known limits

If the importing computer cancels one of several transfers waiting on the same endpoint, macOS cancels all of them. Drivers normally cancel all of them anyway.

---

## macOS Client Setup

> Experimental. The client has never run on a Mac: it was only type-checked and tested in parts on Linux.

Using remote devices on a Mac needs a build signed with an entitlement that Apple grants to individual developers. **A build you make yourself, or without it, cannot attach devices.** It says so when you try:

```
Not supported: this build of AnyPlug cannot attach devices. macOS allows that only to programs
signed with the entitlement com.apple.developer.usb.host-controller-interface, ...
```

Listing and discovering devices, and [sharing the devices of the Mac](#macos-server-setup), work without it.

Not supported in any build: audio devices, webcams and others with isochronous transfers. Disks that offer only UAS will not work either. Resetting a device from macOS does not reset the remote device.

### Signing a build (maintainers)

1. Join the Apple Developer Program.
2. Request the entitlement. It is not in the developer portal. [Apple's instructions](https://developer.apple.com/forums/thread/802495) are to file a report in [Feedback Assistant](https://feedbackassistant.apple.com): platform *macOS*, title `Request for Entitlement - com.apple.developer.usb.host-controller-interface`, problem area *USB*, type *Other Bug*. Describe the planned use, with your team ID, an overview of the product, and links to its web page.
3. Register the App ID `io.github.stanvx.anyplug.client`, and create a Developer ID provisioning profile for it that includes the entitlement.
4. On a Mac, run `macos/package-client.sh TEAM_ID "Developer ID Application: ..." path/to/profile`, then notarize `target/AnyPlugClient.app`.
5. Run `target/AnyPlugClient.app/Contents/MacOS/usbip-client connect <server> <busid>`.

To try the client before Apple answers, use a **spare** Mac with [system integrity protection turned off](https://developer.apple.com/documentation/security/disabling-and-enabling-system-integrity-protection), and run it as root. Other projects report that this works. Turn the protection on again afterwards.

---

## Android Setup

### Prerequisites

- Android 11+ (API 30+)
- USB OTG cable (server mode)
- USB Host support
- **Root and a kernel with `vhci-hcd`** to use remote devices. Sharing needs neither.

### Install

```bash
wget https://github.com/stanvx/anyplug/releases/latest/download/anyplug-app-release.apk
adb install anyplug-app-release.apk

# TV APK
wget https://github.com/stanvx/anyplug/releases/latest/download/anyplug-tv-release.apk
adb install anyplug-tv-release.apk
```

### Run as Server

1. Connect USB device via OTG.
2. Open the app, tap **Server** tab, tap **"Share"** next to the device.
3. A foreground service starts with a persistent notification.

### Run as Client

1. Open the app, tap **Client** tab.
2. Select a discovered server or enter a manual address.
3. Tap **"Connect"** next to the device.

This needs root and a kernel with `vhci-hcd`, and is experimental. Other devices can share only.

---

## Pairing

Whoever can import a keyboard can read what is typed on it, and whoever can import a drive can write to it. A server therefore serves only computers that were paired with it once.

On the server, as the user who runs it:

```bash
sudo usbip-server pair
# Pairing code: 7K2M-Q9XD-4HVT
```

On the client, within 5 minutes:

```bash
sudo usbip-client pair 192.168.1.100 7K2M-Q9XD-4HVT
```

Pair as the user who will connect; `connect` needs root on Linux. On Windows use "Pair" in the window, or `anyplug.exe pair` and `anyplug.exe pair-with HOST CODE`. In a container use `docker exec anyplug-server usbip-server pair`.

| | Server | Client |
|---|---|---|
| Show paired computers | `usbip-server clients` | `usbip-client servers` |
| Remove one | `usbip-server revoke NAME` | `usbip-client unpair NAME` |

Revoking ends the client's running sessions within a second or so. The same rules apply to clients on the server itself: `localhost` is not trusted, since every program and user of the machine can use it.

Paired connections are encrypted (AES-256-GCM). `--encrypt` on the client makes it fail instead of using an unpaired server.

### Clients that cannot pair

The kernel's `usbip` tool, the AnyPlug Android app and older versions cannot pair. For them:

```bash
sudo usbip-server --allow-unpaired
```

Then **everybody** who can reach the port can use the devices, without encryption. Combine it with `--allow`, `--bind` or `--tailscale` and a firewall. `--no-confirm` is the old name of this option.

### Without encryption on protected networks

`usbip-server --allow-plaintext` lets a paired client use `usbip-client connect --plaintext`. Both sides are still authenticated at the start, but then the USB data is sent as it is, which saves the latency of the relay ([PERFORMANCE.md](PERFORMANCE.md#encryption)). Anybody on the path can read it, change it or take over the connection, so use it only within Tailscale or another protected network.

### Files

The identity key and the paired computers are in `/var/lib/anyplug` (root on Linux), `/Library/Application Support/AnyPlug` (root on macOS), `~/.config/anyplug` (other users) or `%APPDATA%\anyplug` (Windows). `ANYPLUG_STATE_DIR` selects another folder. Only the owner can read them; whoever has a copy can pose as this computer.

---

## Web console and REST API

`usbip-server --api-port` starts the REST API on `127.0.0.1:3241`. Everything but `GET /api/health` needs the token that `usbip-server token` prints (run it as the user who runs the server; `--renew` replaces it). The web console asks for it and keeps it until the tab is closed. The server has to know the address the console is loaded from:

```bash
usbip-server --api-port --api-allow-origin http://localhost:3000
```

See [api/PORTS.md](api/PORTS.md) before opening the API to a network.

---

## mDNS Discovery

Server advertises on `_usbip._tcp.local.`.

Linux: `sudo apt install avahi-daemon && sudo systemctl enable --now avahi-daemon` then `usbip-server` (auto-advertises). Windows: built-in mDNS -- no setup.

### Verify

```bash
usbip-client --discover
dig _usbip._tcp.local. SRV
avahi-browse _usbip._tcp
```

Expected output:
```
Discovered USB/IP servers:
  192.168.1.100:3240  -- devices: 046d:c261, 046d:c262 (example device)
  192.168.1.101:3240  -- devices: 046d:c26b
```

---

## Verification

### Server is running

```bash
ps aux | grep usbip-server
sudo netstat -tlnp | grep 3240  # or: ss -tlnp | grep 3240
journalctl -u usbip-server -f   # systemd logs
```

### Client can connect

```bash
usbip-client --list 192.168.1.100:3240
# Expected:
# Exportable USB devices on 192.168.1.100:3240:
#   046d:c261  1-1  USB HID game controller
```

### Device is usable

```bash
lsusb | grep <vendor>
evtest  # should show the device
```

### Log file locations

| Platform | Path |
|----------|------|
| Linux (systemd) | `journalctl -u usbip-server` |
| Linux (manual) | stderr/stdout; set `RUST_LOG=debug` for verbose |
| Windows (service) | `%PROGRAMDATA%\AnyPlug\service.log`, for the current run |
| Windows (command line) | stderr; set `$env:RUST_LOG="debug"` for verbose |
| Android | `adb logcat -s AnyPlug` |

---

## Next Steps

- [Troubleshooting Guide](TROUBLESHOOTING.md)
- [Performance Tuning](PERFORMANCE.md)
- [Building from Source](BUILDING.md)
