# Troubleshooting

Go through these in order. On Linux and macOS use `sudo` for every command:
pairings belong to the user who made them, and the services run as root.

1. **Does the server see the device?** `sudo usbip-server list` (Windows:
   `anyplug devices`). If not: [the server lists no devices](#the-server-lists-no-devices).
2. **Does the client reach the server?** `sudo usbip-client list SERVER`
   (Windows: `anyplug list SERVER`). If not:
   [no connection](#no-connection) or [pairing](#pairing).
3. **Does the device arrive?** `sudo usbip-client connect SERVER BUS-ID`
   (Windows: `anyplug connect SERVER --busid BUS-ID`). If not:
   [connecting fails](#connecting-fails).
4. **It arrives, but does not work well?** [Lag, and devices that disappear](#lag-and-devices-that-disappear).

Logs: [where they are](#logs).

## The server lists no devices

- Plug the device in directly, without a hub, and look at `lsusb`. If it is
  missing there too, the problem is the device, cable or port.
- `cannot access the USB ports of this computer`: you are in a container or
  virtual machine without USB. Containers need `/dev/bus/usb`, see
  [DOCKER.md](DOCKER.md).
- The service may be limited to certain devices, see `/etc/anyplug/server.env`.
- **Windows** can share only devices with the WinUSB driver. `anyplug devices`
  gives the reason for each one, see
  [which devices can be shared](SETUP.md#which-devices-can-be-shared).

## No connection

| Message | Meaning |
|---|---|
| `Connection refused` | The computer answers, but no server runs on it: `sudo systemctl status usbip-server` |
| `no answer from ...`, `No route to host` | It is off, in another network, or a firewall drops the traffic |
| `cannot look up ...` | The name is unknown. Use the IP address |

Open the firewall of the server for TCP port 3240:

```bash
sudo ufw allow 3240/tcp                                                     # Ubuntu
sudo firewall-cmd --permanent --add-port=3240/tcp && sudo firewall-cmd --reload   # Fedora
```

```powershell
# Windows, as administrator
New-NetFirewallRule -DisplayName "AnyPlug" -Direction Inbound -Protocol TCP -LocalPort 3240 -Profile Private -Action Allow
```

On guest Wi-Fi and in many public networks devices cannot reach each other at
all. [Tailscale](TAILSCALE.md) helps there.

**`discover` finds nothing**, but the address works: mDNS (UDP port 5353) is
blocked, or a router is in between. Use the address.

**`port 3240 is in use`** when starting a server: AnyPlug already runs as a
service, or another USB/IP server does, such as `usbipd` or usbipd-win. For
AnyPlug use the service, or stop it with `sudo systemctl stop usbip-server`.

## Pairing

**`the server only serves paired computers`**: run `sudo usbip-server pair` on
the server and `sudo usbip-client pair SERVER CODE` on the client. If you did,
one of the two commands ran without `sudo`, or the server is a container and
needs `docker exec anyplug-server usbip-server pair`.

**`the pairing code is wrong`**, or **`the server is not waiting for a pairing`**:
a code works once, for 5 minutes and five attempts. Get a new one, and leave
`usbip-server pair` running until the client has used it.

**`no running server uses ...`**: the command and the server use different keys.
Run it as the user who runs the server and with the same `ANYPLUG_STATE_DIR`. For
the Windows service: `anyplug pair --service` as administrator.

**`the server ... has an unknown key`**: it was installed anew, or is another
computer at the same address. If that explains it, pair again. If not, somebody
may be intercepting the connection.

**It was paired and is refused now**: the client was removed on the server
(`sudo usbip-server clients` lists them), or the server is a container without a
volume. Pair again.

The `usbip` tool of Linux only says `Request Failed`. It cannot pair and needs a
server with `--allow-unpaired`.

## Connecting fails

**`the vhci-hcd kernel module is not loaded`**: on Ubuntu
`sudo apt install linux-modules-extra-$(uname -r)`, then
`sudo modprobe vhci-hcd`. If the module does not exist, the kernel was built
without it; use another kernel or distribution.

**`... is in use on the server`**: another client has the device, or another
program on the server. `sudo usbip-client connect` keeps trying.

**`the server does not share ...`**: the bus ID changed because the device is in
another socket, or it is unplugged. List again.

**`the server could not open ...`**: the server does not run as root, or another
program holds the device. Look at its log.

**Windows client**: `anyplug driver` checks the usbip-win2 driver.

- Not installed or not running: install
  [usbip-win2](https://github.com/vadimgrn/usbip-win2/releases) 0.9.8.1 and
  restart Windows.
- Version not supported: uninstall it, restart, install 0.9.8.1, restart.
- A device comes back after disconnecting: the driver reconnects by itself if
  AnyPlug was killed. Run `usbip detach --all` from usbip-win2.

**Linux client, a device stays after the client was killed**: starting the
client again detaches it. So does `sudo usbip detach -p 0`, with the port from
`usbip port`.

**Windows server, `access denied`**: another driver uses the device; being
administrator does not help. See
[which devices can be shared](SETUP.md#which-devices-can-be-shared).

**macOS server, `a macOS driver or another program uses this device`**: run the
server as root. If it does, close virtual machines and replug the device.

**macOS client, `this build of AnyPlug cannot attach devices`**: see
[macOS client](SETUP.md#macos-client-setup).

## Lag, and devices that disappear

- `ping SERVER` shows the network's part. Use Ethernet or 5 GHz Wi-Fi. See
  [PERFORMANCE.md](PERFORMANCE.md#on-your-network).
- With Tailscale look at `sudo usbip-client discover --tailscale`: a relayed path
  is slow, see [TAILSCALE.md](TAILSCALE.md#direct-or-relayed).
- Each button acts twice in a game: Moonlight sends the controller as well, see
  [MOONLIGHT.md](MOONLIGHT.md#the-controller-shows-up-twice).
- Webcams and audio devices are not supported.
- After an interruption `connect` and the client service reconnect by themselves.

## Android

- The phone does not see the device: it needs USB host support and an OTG
  adapter. Allow the access when Android asks.
- Sharing stops after a while: set *Settings > Apps > AnyPlug > Battery* to
  unrestricted.
- Using remote devices needs root and a kernel with `vhci-hcd`.

## Logs

| | |
|---|---|
| Linux service | `journalctl -u usbip-server` or `-u usbip-client` |
| macOS service | `/var/log/anyplug-server.log` |
| Windows service | `%SystemRoot%\System32\config\systemprofile\AppData\Roaming\AnyPlug\service.log` (as administrator), for the current run |
| Android | `adb logcat --pid=$(adb shell pidof com.anyplug)` while the app runs |
| Started by hand | on the screen |

`RUST_LOG=debug` in front of a command shows more:
`sudo RUST_LOG=debug usbip-client connect SERVER BUS-ID`. For the Linux service
add `RUST_LOG=debug` to `/etc/anyplug/server.env` and restart it.

Please attach the log of both sides to
[bug reports](https://github.com/stanvx/AnyPlug/issues).
