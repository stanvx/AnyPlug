# Using AnyPlug over the internet with Tailscale

[Tailscale](https://tailscale.com) connects your machines in a private,
encrypted network. AnyPlug needs no open router port and no account of its own:
install Tailscale on both machines and use the Tailscale name of the server.

**Status:** tested with made-up `tailscale status` output only. Nobody has run
this against a live tailnet yet.

## Server

```bash
sudo packaging/install.sh server --from target/release --tailscale   # as a service
sudo usbip-server pair                                               # once for each client
```

Or without a service: `sudo usbip-server --tailscale`. To add it to an installed
service, edit `/etc/anyplug/server.env`.

`--tailscale` listens on this machine's Tailscale address only, for the USB/IP
port and the metrics port. The REST API stays on 127.0.0.1 unless `--api-bind`
says otherwise. Machines on the local network cannot
connect. If Tailscale is not connected the server exits instead of listening
somewhere else; the installed service tries again every 5 seconds. It does not work with
userspace networking, where the machine has no Tailscale network interface.

Only [paired](SETUP.md#pairing) computers can use the devices. With
`--allow-unpaired` it is everyone in your tailnet whom the access rules allow to
reach TCP port 3240; narrow the rules if you share the tailnet.

Tailscale already encrypts the traffic. To avoid encrypting it twice, which
costs about 0.1 ms per report, start the server with `--allow-plaintext` and
connect with `usbip-client connect --plaintext`. The pairing is still checked.

## Client

```bash
sudo usbip-client discover --tailscale
sudo usbip-client pair couch-pc
sudo usbip-client list couch-pc
sudo usbip-client connect couch-pc 1-1
```

`discover --tailscale` asks the Tailscale client on this machine for its peers
(`tailscale status --json`), sends the online ones a USB/IP device list request
on port 3240 (`--port` for another one) and shows those that answer. Each has 2
seconds, 16 are asked at a time. Peer data goes nowhere else.

The REST API offers the same as `POST /api/scan/tailscale`.

The client service accepts names as well, in `/etc/usbip-client/config.toml`:

```toml
[[connections]]
server = "couch-pc.tail1234.ts.net"   # port 3240 unless given
busid = "1-1"
```

## Direct or relayed

The path decides whether a game is playable:

| Shown as | Meaning |
|---|---|
| direct via 203.0.113.7:41641 | straight to the other machine, lowest latency |
| relayed by the peer relay ... | through another machine of your tailnet |
| relayed through DERP region fra | through a Tailscale server in that region; every input makes the detour |
| path unknown | no traffic yet, or the state could not be read |

[Tailscale's documentation](https://tailscale.com/docs/reference/connection-types)
describes the types. Connections often start relayed and become direct after a
few seconds, so run the command twice before worrying. `tailscale ping couch-pc`
shows the path and its delay. If it stays relayed, a NAT or firewall is in the
way; allow outgoing UDP and, on the router, UDP port 41641 or UPnP. See
[device connectivity](https://tailscale.com/docs/reference/device-connectivity).

AnyPlug uses TCP. On a path that loses packets every loss delays the input
behind it; [ADR 0006](adr/0006-datagram-transport.md) discusses the alternative.
