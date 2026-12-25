# Setup

The computer with the device is the **server**, the one that uses it is the
**client**. Install both sides, pair them once, connect.

- [Linux](#linux)
- [Windows server](#windows-server-setup) and [client](#windows-client-setup)
- [macOS server](#macos-server-setup) and [client](#macos-client-setup)
- [Android](#android)
- [Pairing](#pairing)
- [Finding servers](#finding-servers)
- [Web console and REST API](#web-console-and-rest-api)
- [Containers](DOCKER.md)

Releases up to v0.5.1 lack most of what is described here. Until there is a
newer one, [build AnyPlug yourself](BUILDING.md).

---

## Linux

Works with systemd distributions on x86_64, arm64 and armv7, including Raspberry
Pi OS and RetroPie. Lakka and LibreELEC are supported too, but untested: there
everything goes to `/storage`, and commands are `/storage/anyplug/usbip-server`
and so on, without `sudo`.

```bash
# From a release (later than v0.5.1)
curl -fsSL https://raw.githubusercontent.com/stanvx/AnyPlug/main/packaging/install.sh | sudo sh -s -- server

# From your own build, in the source folder
sudo packaging/install.sh server --from target/release
```

Instead of `server` it can be `client` or `both`. The script checks downloads
against `SHA256SUMS`, installs to `/usr/local/bin`, and sets up a systemd service
that starts at boot. Options:

| Option | |
|---|---|
| `--allow 046d:c261` | Share only this device; repeatable |
| `--tailscale` | Share only within your tailnet, see [TAILSCALE.md](TAILSCALE.md) |
| `--no-service` | Only install the programs |
| `--version v0.6.0` | A certain release |

**Update:** run it again. **Remove:** `sudo packaging/install.sh uninstall`, or
`curl ... | sudo sh -s -- uninstall`. Both keep the keys, the paired computers
and the settings; `uninstall --purge` removes them.

A firewall on the server has to let TCP port 3240 in, for example
`sudo ufw allow 3240/tcp`, and UDP port 5353 for [discovery](#finding-servers).

### Server

```bash
sudo usbip-server list       # the devices, with bus ID and VID:PID
sudo usbip-server pair       # let another computer in, see Pairing
journalctl -u usbip-server   # the log
```

Without `--allow` it shares every USB device, also the keyboard. A device
disappears from the server while a client uses it. The options of the service are
in `/etc/anyplug/server.env`; `usbip-server --help` lists them. After a change:
`sudo systemctl restart usbip-server`.

Without the service, `sudo usbip-server --allow 046d:c261` shares until Ctrl+C.
It needs root because the device files in `/dev/bus/usb` belong to root. The
service has no other rights than to these files.

### Client

```bash
sudo usbip-client pair 192.168.1.20                  # asks for the code
sudo usbip-client list 192.168.1.20
sudo usbip-client connect 192.168.1.20 1-2
```

`connect` keeps the device until Ctrl+C and reconnects after an interruption.
Always use `sudo`: only root may attach devices, and pairings belong to the user
who made them.

It needs the kernel module `vhci-hcd`; `sudo modprobe vhci-hcd` tells whether you
have it. On Ubuntu it is in the package `linux-modules-extra-$(uname -r)`.

To connect a device at every start, add it to `/etc/usbip-client/config.toml`:

```toml
[[connections]]
server = "192.168.1.20"
busid = "1-2"
```

Then `sudo systemctl restart usbip-client`. The bus ID belongs to the USB socket
of the server, not to the device. The running service can be controlled with
`sudo usbip-client daemon-ctl status`, `daemon-ctl connect SERVER BUS-ID` and
`daemon-ctl disconnect BUS-ID`; these changes last until it restarts.

---

> AnyPlug for Windows compiles and its parts are tested, but nobody has confirmed it on a real PC yet.

## Windows Server Setup

Sharing devices needs no driver from AnyPlug, but each shared device must use the **WinUSB** driver.

### Install

Run `anyplug-x86_64-windows-setup.exe` from the [releases page](https://github.com/stanvx/AnyPlug/releases) (later than v0.5.1), or unpack `anyplug-x86_64-windows.zip`. Windows warns that the publisher is unknown, because the files are not signed. To build them yourself see [BUILDING.md](BUILDING.md#windows).

The commands below are for the folder of `anyplug.exe`, by default `C:\Program Files\AnyPlug`.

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

```bash
# From a release (later than v0.5.1)
curl -fsSL https://raw.githubusercontent.com/stanvx/AnyPlug/main/packaging/install.sh | sudo sh -s -- server

# Or from your own build; needs Rust and "xcode-select --install"
cargo build --release -p usbip-server
sudo packaging/install.sh server --from target/release
```

It installs `usbip-server` to `/Library/PrivilegedHelperTools`, with a link in `/usr/local/bin`, and starts it now and at every boot. Add `--allow 046d:c261` to share only some devices, or `--no-service` and start it yourself with `sudo usbip-server`. Run it again to update; `uninstall` removes it and keeps the keys. The log is `/var/log/anyplug-server.log`.

`sudo usbip-server pair` lets another computer in, see [Pairing](#pairing).

### Why root

Devices that macOS has a driver for, such as keyboards, mice, game controllers, disks and serial adapters, have to be taken away from that driver. macOS allows this to root, or to a program signed with the entitlement `com.apple.vm.device-access`, which Apple [intends for virtual machine apps in the Mac App Store](https://developer.apple.com/forums/thread/857175). A background service running as root is what Apple recommends for everybody else. Without root, only devices that no driver uses can be shared, and importing others fails with a hint saying so.

While a device is imported:

- It is gone from this Mac: all its interfaces are taken over together. Do not share your only keyboard or mouse.
- Afterwards macOS resets it and starts its drivers again, which takes a moment. Its bus ID stays the same, its device number changes.
- Eject disks before sharing them. macOS is not asked to unmount them.

The built-in keyboard and trackpad of current MacBooks are not USB devices and are never listed.

### Firewall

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

## Android

Android 9 or newer, Android TV 8 or newer. Get `anyplug-app-release.apk` or
`anyplug-tv-release.apk` from the
[releases page](https://github.com/stanvx/AnyPlug/releases) (called
`app-release.apk` and `tv-release.apk` up to v0.5.1) and open it, or
`adb install` it. There is no store listing. For TVs see
[ANDROID-TV.md](ANDROID-TV.md).

- **Sharing** a device plugged into the phone (USB OTG) needs no root.
- **Using** a remote device needs root and a kernel with `vhci-hcd`, which few
  devices have. Android offers no other way.

Pair before the first connection: the app shows a pairing code for sharing, and
asks for the code of the server for using a remote device. Leave "Allow computers
that are not paired" off, or everybody on the network can use the device.

---

## Pairing

Whoever can use a keyboard over the network can read what is typed on it, and
whoever can use a drive can write to it. So a server lets only computers in that
were paired with it once.

On the server `sudo usbip-server pair` shows a code. Enter it on the client
within 5 minutes:

```bash
sudo usbip-client pair 192.168.1.20 7K2M-Q9XD-4HVT
```

A code works once, and only for five attempts.

| | Server | Client |
|---|---|---|
| Linux | `sudo usbip-server pair` | `sudo usbip-client pair SERVER` |
| Windows window | "Pair another computer" | list the server, enter the code, "Pair" |
| Windows command line | `anyplug pair` | `anyplug pair-with SERVER CODE` |
| Windows service | `anyplug pair --service`, as administrator | |
| macOS | `sudo usbip-server pair` | `usbip-client pair SERVER` |
| Container | `docker exec anyplug-server usbip-server pair` | |
| Show paired computers | `sudo usbip-server clients` | `sudo usbip-client servers` |
| Limit one to certain devices | `sudo usbip-server limit NAME --allow 046d:c261` | |
| Remove one | `sudo usbip-server revoke NAME` | `sudo usbip-client unpair NAME` |

A paired computer may use every device that the server shares, unless it is
limited. `pair --allow 046d:c261` limits it from the start, and
`limit NAME --all` lifts the limit. On Windows, use `anyplug` instead of
`usbip-server`. Limits have no effect on a server with `--allow-unpaired`, where
the computer could connect without pairing.

Revoking and limiting end running sessions within a second or so. Clients on the server
itself have to pair as well, since every program and user there can reach it.

Paired connections are encrypted. `usbip-client connect --encrypt` fails instead
of using a server that is not paired.

### Clients that cannot pair

The `usbip` tool of Linux, the AnyPlug Android app and older versions cannot
pair. For them the server needs `--allow-unpaired`. Then **everybody** who can
reach the port can use the devices, without encryption. Combine it with `--allow`
and a firewall, or with `--tailscale`.

### Without encryption on protected networks

`usbip-server --allow-plaintext` lets a paired client use
`usbip-client connect --plaintext`. Both sides are authenticated at the start,
but then the USB data is sent as it is, which saves
[a little latency](PERFORMANCE.md#encryption). Anybody on the path can read it or
take over the connection, so use it only within Tailscale or another protected
network.

### Where the keys are

| | |
|---|---|
| Linux, root and the services | `/var/lib/anyplug` |
| macOS, root and the service | `/Library/Application Support/AnyPlug` |
| Other users on Linux and macOS | `~/.config/anyplug` |
| Windows | `%APPDATA%\anyplug`; the service uses that of the system account |

This is why `pair` has to run as the user who runs the server. The environment
variable `ANYPLUG_STATE_DIR` selects another folder. Whoever has a copy of it can
pose as this computer.

---

## Finding servers

`usbip-client discover` (Windows: `anyplug discover`) lists servers in the local
network. It uses mDNS, which does not cross routers and which some Wi-Fi networks
block; the address of the server always works.
`usbip-client discover --tailscale` lists those in your tailnet.

---

## Web console and REST API

`usbip-server --api-port` starts the REST API on `127.0.0.1:3241`. It needs the
token that `sudo usbip-server token` prints. The web console in `web/` is not
part of releases, see [BUILDING.md](BUILDING.md#web-console). The server has to
know the address it is loaded from:

```bash
sudo usbip-server --api-port --api-allow-origin http://localhost:3000
```

See [api/PORTS.md](api/PORTS.md) before opening the API to a network.
