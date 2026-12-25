# Architecture

AnyPlug moves USB requests (URBs) between a computer with a device, the server,
and one that uses it, the client. The wire format is that of Linux's USB/IP, with
an extension for pairing and encryption: [PROTOCOL.md](PROTOCOL.md). Terms are
defined in [CONTEXT.md](CONTEXT.md), decisions in [docs/adr/](docs/adr/). The
comment at the top of each source file has the details left out here.

```
 device -- USB stack -- server ====== TCP 3240 ====== client -- virtual USB port -- driver, game
            (libusb,                (plain or Noise)           (vhci_hcd, usbip-win2,
             Android USB Host)                                  macOS host controller)
```

## Parts

| Path | Purpose |
|---|---|
| `shared/usbip-core` | Wire format (`protocol`, `urb`, `wire`), sessions and pairing (`secure`, `pairing_code`), keys on disk (`keyring`, `state`), socket settings (`net`), errors |
| `server/usbip-server` | Server for Linux, macOS and Windows; REST API, mDNS, metrics |
| `client/usbip-client` | Client: connects, attaches to the virtual port, reconnects; Linux service |
| `windows` | `anyplug.exe`: window, command line and service around the two libraries |
| `android` | Phone (`app`) and TV (`tv`) apps on a common `core`. Kotlin only, with its own implementation of the protocol, without pairing |
| `web` | Web console for the REST API |
| `packaging`, `installer`, `homeassistant`, `macos` | Installation |
| `ci` | Build scripts, and tests in a virtual machine |

## One URB

1. A driver on the client asks the virtual USB port for a transfer. The port
   sends `USBIP_CMD_SUBMIT`.
2. The server submits it to the device at once and reads the next one. It never
   waits for a transfer, so an idle endpoint does not hold up the others.
3. The device answers. The server sends `USBIP_RET_SUBMIT` from the thread that
   learned of it, because waking another one would take longer than all the rest
   (`outbox.rs`).
4. The virtual port gives the result to the driver.

## Server

- Each connection has a thread with its own event loop (`server.rs`), and libusb
  has one more thread for completions.
- `UsbBackend` (`usb_backend.rs`) separates the protocol from the USB stack:
  libusb in production, `FakeBackend` in tests and for `--fake-devices`.
- `libusb_transfer.rs` contains all unsafe USB code and explains who owns a
  transfer when.
- While a device is exported its local driver is detached. At the end it gets it
  back. macOS can only take whole devices, as root (`macos_capture.rs`).
- Windows opens only devices with the WinUSB driver. AnyPlug never replaces
  drivers itself.
- Hotplug events end the sessions of unplugged devices and update mDNS.

## Client

`VhciBackend` (`vhci/mod.rs`) hides the virtual USB port. Tests pass their own to
`Client`.

| System | Virtual port | Who exchanges URBs |
|---|---|---|
| Linux | kernel module `vhci_hcd`, through sysfs | The kernel, on our socket |
| Windows | driver usbip-win2, installed separately | The driver, on a connection of its own |
| macOS | `IOUSBHostControllerInterface`, [ADR 004](docs/adr/004-macos-driverkit-vhci.md) | Our process |

Kernel drivers cannot decrypt. For a paired session the client process therefore
stays in between and relays: on Linux through a socket pair, on Windows through a
loopback port that only the driver is told how to use. That costs
[about 0.1 ms](docs/PERFORMANCE.md#encryption).

After an interruption the client imports the device again, with growing pauses
(`reconnect.rs`). For drivers this looks like unplugging and plugging in.

## Security

Every installation has a permanent key pair. Pairing stores the other side's
public key, protected by a one-time code; sessions prove both keys
([ADR 0007](docs/adr/0007-pairing.md)). The key files are also the interface
between the command line and a running server: `pair` and `revoke` write them, the
server reads them for every connection. That is why both have to use the same
folder, and why the services run as root like the commands with `sudo`.

The REST API listens on 127.0.0.1 and needs a token
([PORTS.md](docs/api/PORTS.md#api-port-3241)).

## Tests

Unit and integration tests run on every platform. `ci/e2e` runs the released
Linux programs in a virtual machine with simulated USB devices, against each other
and against Linux's own USB/IP tools. Real hardware is covered only by the
[checklist](docs/HARDWARE-TESTS.md).
