# AnyPlug server for Home Assistant

Shares the USB devices of the Home Assistant machine with other computers, which
use them as if they were plugged in there.

**Status:** never run in a real Home Assistant installation. It downloads the
server from the AnyPlug releases when it is installed, and works only once a
release later than v0.5.1 exists.

While another computer uses a device, Home Assistant cannot. Use `allowlist` to
keep a Zigbee or Z-Wave stick out.

## Installation

Needs Home Assistant OS or a supervised installation on `amd64` or `aarch64`.

1. *Settings > Add-ons > Add-on store > menu > Repositories*: add
   `https://github.com/stanvx/AnyPlug`.
2. Install **AnyPlug Server**, set the options below, and start it.
3. Open its log. It shows a pairing code, valid for 10 minutes after each start.
   On the other computer:

   ```bash
   sudo usbip-client pair HOME-ASSISTANT-ADDRESS CODE
   sudo usbip-client list HOME-ASSISTANT-ADDRESS
   sudo usbip-client connect HOME-ASSISTANT-ADDRESS BUS-ID
   ```

4. Turn `show_pairing_code` off.

## Options

| Option | Default | Meaning |
|---|---|---|
| `port` | 3240 | TCP port |
| `allowlist` | empty | Share only these devices, as `VID:PID`, such as `046d:c261`. Empty shares all |
| `show_pairing_code` | on | Show a pairing code in the log at every start |
| `encryption` | off | Refuse clients that are not paired, even with `allow_unpaired`. Paired connections are always encrypted |
| `allow_unpaired` | off | Serve everybody who can reach the port, without pairing or encryption. The `usbip` tool of Linux needs it |
| `metrics_port` | 0 (off) | Port for Prometheus metrics, readable by everybody on the network |

`usbip-client` tells what is wrong if a connection fails. See also
[Troubleshooting](../../docs/TROUBLESHOOTING.md).
