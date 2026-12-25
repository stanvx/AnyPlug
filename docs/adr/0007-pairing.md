# ADR 0007: Pairing and authenticated sessions

**Status:** Accepted
**Date:** 2026-12-24

## Context

Whoever imports a device can read its input, such as a keyboard's, and write to
it, such as to a drive. Until now anybody who could reach port 3240 could do so.
The optional encryption had an unauthenticated key exchange. The stock `usbip`
client of the kernel cannot authenticate at all.

## Decision

- **Noise, through the `snow` crate**, instead of our own handshake. Pattern XX:
  the client needs no knowledge of the server's key before it connects, so a
  paired server is recognized at any address, and the client does not reveal its
  identity to a server it does not know.
- **AES-256-GCM** rather than ChaCha20-Poly1305: processors have instructions for
  it, and Android has it from API 26, the other one only from API 28.
- **A 60-bit pairing code as a Noise PSK**, not a short code with a PAKE. The Rust
  PAKE crates (`spake2`, `opaque-ke`, `cpace`) are unaudited or between
  incompatible versions, and none has a mainstream counterpart on Android. An
  attacker who takes part in a handshake can test codes offline, but has to go
  through 2^60 codes with 100,000 PBKDF2 iterations each, for a code that works
  once and for minutes.
- **Only paired clients by default.** `--allow-unpaired` serves everybody.
- **Loopback is not trusted.** Any program and any user of the machine can connect
  to it, and so can SSH forwards. The price is one pairing on the same machine.
- **The key files are the control path.** `pair` and `revoke` change files that
  only the server's user can access, and the server reads them for every
  connection and once a second to end revoked sessions. There is no socket or
  pipe whose permissions differ between platforms, and it works without a running
  server, over SSH and with `docker exec`.
- **Authenticated but unencrypted import** exists behind a flag on both sides. The
  plain socket then goes to the kernel, which costs nothing. It is meant for
  Tailscale and similar networks; on others the connection can be read and taken
  over ([PROTOCOL.md, 5.3](../../PROTOCOL.md#53-session)).

## Consequences

- Stock clients and older AnyPlug versions cannot pair, and need
  `--allow-unpaired`.
- Encrypted sessions go through a relay process on the client, at the cost given
  in [PERFORMANCE.md](../PERFORMANCE.md#encryption).
- `snow` has no formal audit, and the state files protect the keys only as well
  as the operating system does.
- A paired client may use every device the server exports, unless `limit` or
  `pair --allow` names the VID:PID pairs it may use. The limit is stored with the
  client's key and survives pairing again. To the client, other devices do not
  exist.
