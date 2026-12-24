# AnyPlug -- Troubleshooting Guide

Diagnostic procedures and solutions for common USB/IP passthrough issues.

> Start at **[Quick Diagnostic Flow](#quick-diagnostic-flow)** if something isn't working.

---

## Table of Contents

- [Quick Diagnostic Flow](#quick-diagnostic-flow)
- [Connection Issues](#connection-issues)
- [Device Not Found](#device-not-found)
- [Permission Errors](#permission-errors)
- [VHCI Driver Problems](#vhci-driver-problems)
- [Android Issues](#android-issues)
- [Windows Issues](#windows-issues)
- [mDNS Discovery Issues](#mdns-discovery-issues)
- [Pairing and Encryption](#pairing-and-encryption)
- [Logs and Debugging](#logs-and-debugging)

---

## Quick Diagnostic Flow

```
Device not working?

  Can server see the device?
  $ usbip-server list
  No  -> Check USB connection, permissions

  Can client reach server?
  $ usbip-client --list <SERVER_IP>:3240
  No  -> Firewall? Server running? Network?

  Can client import the device?
  $ usbip-client --connect <SERVER_IP>:3240 --busid <BUSID>
  No  -> Check VHCI driver (modprobe usbip-vudc),
          Windows driver signature / admin,
          Android root / wake lock

  Does device appear locally?
  $ lsusb (Linux) | Device Manager (Win) | Settings (Android)
  No  -> VHCI not installed / import succeeded but not attached

  Device appears but doesn't work?
  Check: speed match, URB timeouts, USB descriptor issues
  -- see platform sections below
```

---

## Connection Issues

### "Connection refused"

```
Error: connection refused (OS error 111)
```

```bash
ssh user@server "ps aux | grep usbip-server"
nc -zv 192.168.1.100 3240
sudo iptables -L -n | grep 3240
```

**Fixes:** Start server (`sudo systemctl start usbip-server`). Open firewall (`sudo ufw allow 3240/tcp`). Verify server isn't bound to `127.0.0.1`.

### "Connection timed out"

```bash
traceroute 192.168.1.100
nmap -p 3240 192.168.1.100  # Filtered vs closed
```

**Fixes:** Check intermediate firewalls, routing between subnets, Wi-Fi client isolation. Try wired Ethernet.

### "Connection reset by peer"

| Cause | Fix |
|-------|-----|
| Device already exported | Use different device or disconnect other clients |
| Old AnyPlug version with `--encrypt` | Update it, its encryption is no longer accepted |
| Protocol version mismatch | Ensure same binary version (`0x0111`) |
| Server crashed mid-handshake | Restart server; check logs |

---

## Device Not Found

### Server shows no devices

```
$ usbip-server list
Exportable USB devices: (empty)
```

```bash
lsusb | grep <vendor>
ls -la /dev/bus/usb/001/003   # check permissions
```

**Fixes:** Try different USB port (USB 2.0 for some devices). Apply udev rules ([SETUP.md](SETUP.md)). Run server as root/sudo. Windows: the device needs the WinUSB driver, see [SETUP.md](SETUP.md#which-devices-can-be-shared).

### Client can list server, but import fails

```
Error: import rejected (status: 2 -- device busy)
```

**Fixes:** Another client has the device. Wait or disconnect. On Linux: check if `usbip-host` kernel module is using it. Check server logs: `journalctl -u usbip-server -n 50`.

---

## Permission Errors

### Linux -- "Cannot open device"

```
Error: NotSupported("libusb: couldn't open USB device: Permission denied")
```

**Fix:** `echo 'SUBSYSTEM=="usb", ATTRS{idVendor}=="046d", ATTRS{idProduct}=="c261", MODE="0666"' | sudo tee /etc/udev/rules.d/99-usb-device.rules && sudo udevadm control --reload-rules && sudo udevadm trigger`

### Linux -- VHCI permission denied

```
Error: failed to open /dev/usbip-vudc: Permission denied
```

**Fix:** `sudo usbip-client --connect 192.168.1.100:3240 --busid 1-1`

### macOS -- "a macOS driver or another program uses this device"

**Fix:** Run `usbip-server` as root. See [Why root](SETUP.md#why-root). If it already runs as root, close virtual machines and other programs that use the device, and replug it.

### Windows -- "access denied"

For a shared device: another Windows driver uses it, and running as administrator does not help. See [Which devices can be shared](SETUP.md#which-devices-can-be-shared).

For the usbip-win2 driver: it normally accepts every user. Try as administrator; if that works, a security policy restricts it.

### Windows -- Installing the service fails with error 5

**Fix:** Right-click **Install Service** and choose *Run as administrator*.

---

## VHCI Driver Problems

### Linux -- Module not found

```
modprobe: FATAL: Module vhci-hcd not found
```

**Fixes:**
1. Install kernel headers: `sudo apt install linux-headers-$(uname -r)`, then build module.
2. Kernel lacks VHCI -- consider custom kernel or different distro.

### Linux -- Import succeeds but no device appears

```bash
lsmod | grep usbip
dmesg | grep usbip
usbip-client status
```

**Fix:** Run the client as root, and check `cat /sys/devices/platform/vhci_hcd.0/status` for an attached port.

### Windows -- driver missing or unsupported

`anyplug.exe driver` tells what is wrong:

- **Not installed or not running**: install [usbip-win2](https://github.com/vadimgrn/usbip-win2/releases) and restart Windows. Device Manager should show "USBip 3.X Emulated Host Controller" under *Universal Serial Bus controllers*, without a warning sign.
- **Version not supported**: install version 0.9.8.1. Uninstall the old version first, and restart after both steps.
- **Access denied**: see above.

### Windows -- a device comes back after disconnecting

The driver restores lost connections by itself, 30 seconds later at the earliest. AnyPlug cancels that, but cannot if it was killed. Run `usbip detach --all` from usbip-win2, or restart Windows.

---

## Android Issues

### Device not detected

**Check:** `adb shell lsusb`. App shows "Local USB Devices"? Try different OTG cable. Check USB settings: "USB controlled by" -> "This device".

### Foreground service stops

Android may kill the service under memory pressure. Disable battery optimization: `Settings -> Apps -> AnyPlug -> Battery -> Unrestricted`.

### "USB device not accessible" on Android 12+

Grant USB permission when prompted, or `Settings -> Connected devices -> USB -> AnyPlug -> Grant`.

---

## Windows Issues

### A device cannot be shared

Run `anyplug.exe devices`. It lists every connected USB device and why it cannot be shared, if so. See [Which devices can be shared](SETUP.md#which-devices-can-be-shared).

### Firewall blocks the server

In an elevated PowerShell:

```powershell
New-NetFirewallRule -DisplayName "AnyPlug Server" -Direction Inbound -Protocol TCP -LocalPort 3240 -Profile Private -Action Allow
```

### The service does not stay running

See `%PROGRAMDATA%\AnyPlug\service.log`. A common reason is another program on port 3240, such as `usbipd-win`.

---

## mDNS Discovery Issues

### Server not discoverable

```bash
RUST_LOG=debug usbip-server 2>&1 | grep mdns                          # server registration
RUST_LOG=debug usbip-client --discover 2>&1 | grep mdns               # client browse
avahi-browse -a                                                        # Linux
# Windows: dns-sd -B _usbip._tcp local
```

**Fixes:** Ensure Avahi is running (Linux). mDNS is link-local -- same subnet required. Enterprise Wi-Fi may block mDNS, use direct IP. Windows Firewall may block UDP 5353: `New-NetFirewallRule -DisplayName "mDNS" -Direction Inbound -Protocol UDP -LocalPort 5353 -Action Allow`

### Slow device listing

Client waits 2 seconds by default for mDNS responses. Increase timeout in `discovery.rs` (line 35: `Duration::from_secs(2)`) if servers respond slowly.

---

## Pairing and Encryption

### "the server only serves paired computers"

Run `usbip-server pair` on the server and `usbip-client pair HOST CODE` on the client, see [SETUP.md](SETUP.md#pairing). The kernel's `usbip` tool only reports `Request Failed`; it cannot pair and needs `usbip-server --allow-unpaired`.

### "pair" warns that no running server uses the folder

The server runs as another user, or in a container. Run `pair` as that user (`sudo usbip-server pair`), with the same `ANYPLUG_STATE_DIR`, or with `docker exec`. For the Windows service use `anyplug.exe pair --service` as administrator.

### The code is refused

A code works once, expires after 5 minutes (`--minutes` changes that) and is withdrawn after 5 wrong attempts. Get a new one.

### Paired before, refused now

The server has another identity, for example a container without a volume, or the client was removed with `usbip-server revoke`. Pair again. `usbip-server clients` and `usbip-client servers` show both sides. The client does not switch to an unprotected connection at an address where it has met a paired server; `usbip-client unpair NAME` makes it forget the server.

---

## Logs and Debugging

### Enable verbose logging

```bash
RUST_LOG=debug usbip-server    # Levels: error, warn, info, debug, trace
RUST_LOG=trace usbip-server    # URB dumps
```

### Log file locations

| Platform | Location |
|----------|----------|
| Linux (systemd) | `journalctl -u usbip-server -f` |
| Linux (manual) | stderr/stdout |
| Windows (service) | `%PROGRAMDATA%\AnyPlug\service.log`, for the current run |
| Windows (command line) | stderr; set `$env:RUST_LOG="debug"` for verbose |
| Android | `adb logcat -s AnyPlug` |

### Common log patterns

```
INFO  usbip_server: Device 046d:c261 exported on bus 1-1
INFO  usbip_server::server: Client connected: 192.168.1.50:54321
TRACE usbip_server::usb: URB seqnum=42 devid=1 ep=0x81 dir=IN len=64
INFO  usbip_server::server: Client disconnected: 192.168.1.50:54321
WARN  usbip_server::server: Import rejected -- device 046d:c261 already exported
```

### Analyzing URB traffic

With `RUST_LOG=trace`, each URB is logged -- verify control transfers and interrupt IN traffic:

```
TRACE usbip_server::usb: URB seqnum=1024 ep=0x01 dir=OUT flags=0x0000 len=8 data=[...]
TRACE usbip_server::usb: URB seqnum=1025 ep=0x81 dir=IN flags=0x0200 actual=64 data=[...]
```

---

## Known Issues

| Issue | Status | Workaround |
|-------|--------|------------|
| Force feedback not working on non-rooted Android | By design (no kernel VHCI) | Use rooted device or Linux client |
| usbip-win2 requires a restart after installing or removing it | Known limitation of that driver | Restart Windows |
| mDNS not working across VLANs | mDNS protocol limit | Use direct IP: `usbip-client --connect <IP>:3240` |
| Encryption adds latency on Raspberry Pi | Expected (no HW AES) | `--plaintext` on a network that is protected otherwise, see [PERFORMANCE.md](PERFORMANCE.md#encryption) |
| Some USB 3.0 ports give enumeration issues on certain devices | Known hardware quirk | Use USB 2.0 port |
