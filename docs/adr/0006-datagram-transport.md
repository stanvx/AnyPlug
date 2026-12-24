# ADR-0006: A datagram transport between two AnyPlug peers

**Status:** Proposed, not built.

## Context

USB/IP runs over one TCP connection. TCP delivers in order, so one lost packet
holds back everything sent after it for at least a round trip, and for 200 ms or
more if nothing follows it. On a wired LAN loss is negligible. On Wi-Fi and
internet paths it is the main source of input spikes, and no socket option
removes it. A HID report is worthless once a newer one exists, yet TCP insists on
delivering the old one first.

The kernel drivers (`vhci_hcd`, `usbip-host`) take a TCP or Unix stream socket.
Any other transport has to end in user space at both sides, as the encrypted
tunnel does today.

## Decision

Keep TCP as the only transport for now. If measurements on real lossy paths show
that loss, not distance, dominates, add an optional QUIC transport (RFC 9000)
between two AnyPlug peers, not a protocol of our own on UDP. Interoperability with
stock USB/IP stays on TCP.

How it would work:

- Offer it like `OP_REQ_SECURE`: the client asks, and falls back to TCP if UDP
  is blocked or the server does not know it.
- One QUIC stream per endpoint, one for control and unlink. A loss then delays
  only its own endpoint. The order within an endpoint, which USB requires, holds.
- `CMD_UNLINK` refers to a URB on another stream, so the receiver must accept an
  unlink that arrives before its URB. This is the hard part and needs a model or
  exhaustive tests first.
- No unreliable datagrams at first. Dropping a stale interrupt report would beat
  retransmission, but a URB must complete exactly once, and only some reports are
  a full state (a mouse sends relative movement). It would need knowledge of the
  report descriptor.
- Isochronous URBs may complete with per-packet errors, so datagrams would suit
  them (RFC 9221).
- QUIC brings TLS 1.3 and would replace our tunnel on this path. Certificates
  have to be bound to the pairing that is still missing.

## Consequences

- Both ends copy every URB through user space. The client loses the direct path
  from the kernel driver to the socket, so on a clean LAN this is slower than TCP.
  It must not become the default there.
- A new dependency (such as quinn) for client, server and Android.
- Inside Tailscale it is still useful: WireGuard carries packets without
  repairing loss, so the inner TCP sees all of it.

## Alternatives

- **Several TCP connections:** no gain without the same reordering problem, and
  loss still stalls each for 200 ms.
- **Redundant sending on TCP:** impossible, TCP owns retransmission.
- **Own protocol on UDP:** would have to repeat congestion control, encryption
  and path validation.
- **SCTP:** poorly supported by NATs, Windows and Android.
