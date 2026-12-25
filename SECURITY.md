# Security Policy

## Project Status

anyplug is alpha software, pre-1.0. The transport, crypto,
and platform integrations are under active development. Treat it as
an early-adopter build: useful, not production-hardened.

## Supported Versions

Only the latest commit on `main` and the latest release are supported.
There are no backports. **Releases up to v0.5.1 have no working access
control:** anybody who can reach the port can use the devices. Use them only
on networks where you trust everybody.

## Reporting a Vulnerability

The preferred channel is GitHub Security Advisories. The private
advisory form lets you share details, PoC code, and a working draft
fix with the maintainer without disclosing the issue publicly.

- **Primary:** [Open a private security advisory](https://github.com/stanvx/anyplug/security/advisories/new)
- **Fallback (low-sensitivity only):** open a public GitHub issue
  tagged `security`. Use this only when public discussion does not
  materially help an attacker — for example, a hardening suggestion
  or a defence-in-depth check with no exploitable path.

For high-sensitivity issues (crypto flaws, RCE, auth bypass,
anything in the in-scope list below that would be meaningfully worse
if disclosed early), always prefer the private channel. Do not post
PoC code in a public issue, even with a `security` tag.

## What Is In Scope

### Pairing and sessions (`shared/usbip-core/src/{secure,keyring,pairing_code,state}.rs`)

Sessions use the Noise protocol through the `snow` crate, with `ring` for
AES-256-GCM; see [PROTOCOL.md](PROTOCOL.md#5-pairing-and-sessions-anyplug-extension)
and [ADR 0007](docs/adr/0007-pairing.md). In scope:

- An unpaired or revoked client that gets a device list or a device from a
  server without `--allow-unpaired`.
- A client that ends up on an unprotected connection at an address where it has
  met a paired server, or that accepts a server it is not paired with there.
- Testing a pairing code more often than the five attempts allow, or using one
  twice or after it expired.
- Key files, codes or the API token readable by other users, or printed in logs.
  (The Home Assistant add-on shows pairing codes in its log on purpose.)
- Records that are accepted out of order, twice or modified.

Known limits: `snow` has not been formally audited. With `--plaintext`, and with
unpaired servers, anybody on the path can read and take over the connection. A
client falls back to an unprotected connection, with a warning, at an address
where it has not met a paired server; `--encrypt` prevents that. A paired client
may use every exported device, unless `limit` or `pair --allow` names the ones it
may use; reaching any other is in scope. Anybody who can reach the port can use
up the attempts of a pairing code.

### REST API (`server/usbip-server/src/api.rs`, `api_access.rs`)

In scope: any endpoint besides `/api/health` that works without the token, or
for a web page of an origin that is not allowed, including through DNS
rebinding. The API has no TLS, and the metrics port has no authentication.

### Protocol parsing (`shared/usbip-core`, `server/usbip-server/src/session.rs`, `android/core`)

Any input from the network that causes memory corruption, a panic that ends the
server, memory use beyond the limits in
[PROTOCOL.md, section 4](PROTOCOL.md#4-server-behaviour), data of one client or
device reaching another, or messages that are taken apart at the wrong place.

### mDNS discovery (`server/usbip-server/src/discovery.rs`, `client/usbip-client/src/discovery.rs`)

- mDNS is LAN-local and unauthenticated. A malicious host can
  advertise a fake `_usbip._tcp.local.`. Pairing, not discovery, decides
  whom a client trusts.
- mDNS responses are not validated against any hostname or subnet
  allowlist. Relying on it for access control is not OK.

### Windows service privilege model

The Windows service runs with administrative privileges (required
to talk to USB drivers); the attack surface is whatever the
service can reach as `SYSTEM`. In scope: local privilege
escalation via named-pipe, RPC, or configuration interfaces; any
path where a non-admin local user can influence which USB device
is exported, the crypto key material, or the bind port; and
insecure service-installer defaults (world-readable config,
predictable pipe names without ACLs, etc.).

### Android USB Host API permission model

The Android app uses the USB Host API, which requires per-device
user consent at attach time. In scope: exported activities or
providers that bypass the consent dialog; persisting or caching
device permission grants in a way that survives an uninstall or
profile change; and calling `UsbManager.openDevice` from a
non-foreground context (e.g. a background service) without
re-checking the permission. While "Allow
computers that are not paired" is on, everybody on the network can use a shared
device; it is off by default.

### Rust code

Any memory-safety issue. The unsafe code is in `libusb_transfer.rs`, the drivers
in `client/usbip-client/src/vhci/`, and a few calls into the operating system.

### Installation (`packaging/`, `installer/`, `homeassistant/`)

In scope: ways for a user without administrator rights to change what the
services run, their settings or their keys, and downloads that are used without
matching `SHA256SUMS`. The checksums come from the same release as the files, so
they do not protect against a forged release. The programs are not signed.

## What Is Out of Scope

- **Physical access to the server machine.** A user with
  root / administrator / physical access to the host running
  `usbip-server` is assumed trusted. Local privilege escalation
  across the user/admin boundary is in scope; everything above
  that is not.
- **Denial of service on the LAN.** Resource exhaustion, connection
  floods, mDNS storms, and similar LAN-local DoS are not in scope.
  The threat model assumes a cooperative LAN.
- **Malicious USB devices.** A peripheral that misbehaves, fails
  enumeration, or carries hostile firmware is the user's problem,
  not the bridge's.
- **Vulnerabilities in upstream dependencies** (`ring`, `mdns_sd`,
  `zerocopy`, `tokio`, etc.) — report those upstream.
- **Theoretical weaknesses with no plausible exploit.**

## Response Timeline

Single-maintainer alpha project. **Acknowledgement:** typically a
few days — the maintainer works on this in their own time.
**Triage:** critical issues (RCE, auth bypass, crypto break) jump
the queue. **Fix:** no guaranteed timeline — critical in days to
a couple of weeks, medium waits for the next release cycle, low
may sit indefinitely. The fastest
path to a fix is a small, well-written patch alongside the report.

## Disclosure Policy

Coordinated disclosure. Default window is **90 days** from the
date the maintainer acknowledges the report, extendable by mutual
agreement or shortenable if already public or actively exploited.
The published advisory includes a GHSA-requested CVE, credit to
the reporter in the fix commit and release notes (anonymity on
request), and a brief technical write-up. If the 90-day window
closes without a fix, the reporter is free to disclose publicly;
in practice, please give a few extra days' notice.

## Acknowledgements

No reports received yet. When the first report lands, this section
will list the reporters who have helped improve the security of
the project (with their permission, and with the handle or name
they preferred).
