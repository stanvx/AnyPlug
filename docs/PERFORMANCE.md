# Performance

Every number here was measured by us under the conditions stated next to it, or
is marked **estimate**. We have not measured real USB hardware, Wi-Fi, a wired
network between two machines, Windows, macOS or Android.

## What AnyPlug adds to the latency of a HID device

Measured with `ci/boot-qemu.sh bench`: a USB gadget sends an 8-byte input report
and a probe waits until the imported copy delivers it. "Round trip" is an output
report, answered by an input report. All paths use the same kernel client
(`usbip attach` and `vhci_hcd`), so the rows differ only in the server.

Conditions: Linux 6.6 in QEMU **without KVM** (software emulation), 2 virtual
CPUs on a shared 2.1 GHz Xeon host, everything on the loopback interface, no
encryption. 24 December 2026. Medians of the per-round medians of 8 rounds
with 300 reports each, all rows interleaved in the same two boots; the order of
the servers was swapped between the boots.

| Path | Input report | above direct | Round trip | above direct |
|---|---|---|---|---|
| Device without USB/IP | 1.30 ms | | 3.33 ms | |
| Reference server (kernel `usbip-host`) | 2.21 ms | 0.90 ms | 4.71 ms | 1.38 ms |
| AnyPlug before this work | 3.21 ms | 1.90 ms | 6.12 ms | 2.79 ms |
| AnyPlug now | 2.74 ms | 1.44 ms | 5.41 ms | 2.07 ms |

AnyPlug used to be 1.0 ms (input) and 1.4 ms (round trip) slower than the
reference, and is now 0.5 ms and 0.7 ms slower. The 95th percentile of the
input report went from 4.4 ms to 3.5 ms (reference: 3.1 ms).

Emulation makes every system call and context switch many times slower than on
real hardware, so use the *order and ratio* of the rows, not the milliseconds.
The absolute values drift by about 10% between boots on the same host; two
copies of the same binary differed by up to 0.13 ms in one boot. The device is
polled once per millisecond, which alone costs half a millisecond on average.

## Where the time went

System calls per URB in the server, counted with `strace` in the same VM over
299 URBs (the counting itself slows the server down, so these are not times):

| Call | Before | Now |
|---|---|---|
| `futex` (waking other threads) | 2.5 | 0.05 |
| `epoll_pwait` | 1.7 | 1.0 |
| `write` to an eventfd (waking the runtime) | 1.0 | 0 |
| `mmap` and `munmap` | 1.3 | 0 |
| `poll`, `REAPURBNDELAY`, `SUBMITURB` (libusb) | 4.0 | 3.6 |
| `sendto`, `recvfrom` (the socket) | 1.7 | 1.7 |
| `clock_gettime` (a system call only in this VM) | 12.9 | 3.2 |

A finished transfer used to pass through three threads: the libusb event
thread, a runtime thread that ran the writer task, and often a second runtime
thread that took the task over. Now it passes through one.

What remains above the reference: the reference handles a URB inside the kernel,
while AnyPlug has to enter user space for the submission and for the completion.

## What was tried

| Change | Result | Kept |
|---|---|---|
| Send the reply from the libusb thread when nobody else is writing | input -0.21 ms, round trip -0.27 ms against the old server in the same boots | yes |
| One thread with its own event loop per connection, instead of a shared pool | a further -0.31 ms and -0.36 ms | yes |
| No `futex` wake when nobody waits for the USB device to drain | one system call per URB less; part of the first row | yes |
| Blocking `recv` instead of `epoll` and `recv` | 0.02 ms, within the noise | no |
| Raised priority (`nice -11`, or `SCHED_RR` 1) for both server threads | none, idle or with three busy loops on the two CPUs | no |
| Vectored write | not needed: a reply already is one buffer and one system call | no |
| In-place encryption (issue #34) | decryption already is in place; for sending, sealing a 56-byte reply takes 0.1 us in total, of which the copy is about 1 ns | no change |
| Per-thread high-water mark (issue #33) | the shared latency sample it would avoid does not exist; nothing on the URB path records latency | no |
| `TCP_QUICKACK` | not adopted without measuring: with `TCP_NODELAY` the sender never waits for an acknowledgement, and it would need a system call per packet and add packets to the Wi-Fi channel | no |

These use the same method as above; each comparison is within one boot.

## Settings with a reason but without a measurement

Loopback cannot show the effect of these. They are standard Linux behaviour:

- **Packet priority.** Both ends mark packets with DSCP EF and `SO_PRIORITY` 6.
  Linux maps EF to user priority 6, the Wi-Fi voice queue
  (`cfg80211_classify8021d` in `net/wireless/util.c`), so input overtakes
  downloads waiting in the same radio. A server that exports a mass storage
  device does not mark its packets. The access point decides about its own
  direction, and routers or VPNs may drop the mark; in particular we have not
  checked whether Tailscale copies it to the outer packet. Set
  `ANYPLUG_NO_QOS=1` to turn it off. Windows ignores the setting. On macOS it
  is set, but we do not know its effect.
- **Steady retransmission** (`TCP_THIN_LINEAR_TIMEOUTS`): a stream with few
  packets in flight retries at a constant interval instead of doubling it.
- **Busy polling**, off by default: `ANYPLUG_BUSY_POLL_US=50` sets
  `SO_BUSY_POLL`. It burns CPU time, needs driver support, and is untested.

Tested, without a latency claim: a peer that vanishes silently is noticed after
about 8 seconds (7.8 s measured, by dropping all packets of an idle session)
instead of 20, through keepalive and `TCP_USER_TIMEOUT`.

## Encryption

Paired sessions are encrypted. Then the client relays between the tunnel and the
kernel driver in user space, on a processor that is asleep between two reports.

One interrupt IN report through a real server and client, with a made-up device
and a made-up kernel driver, over loopback, on one shared 4-core VM (release
build, two runs, `cargo test --release -p usbip-server --test pairing --
--ignored --nocapture`):

| Session | p50 | p95 | p99 |
|---|---|---|---|
| unpaired, or paired with `--plaintext` | 145 us | 228 us | 290 us |
| paired and encrypted | 260 us | 375 us | 450 us |

So encryption costs about 115 us per report. The cryptography is 0.22 us of
that (sealing and opening a 56-byte record), or 4.2 us for 16 KiB; the rest is
waking up the relay. In the emulated VM suite, where everything is slower, the
median input delay rose from 2.8 ms to 3.7 ms.

Where the network already protects the traffic, `usbip-server --allow-plaintext`
and `usbip-client connect --plaintext` avoid it: after the authenticated
handshake the socket goes straight to the kernel. Anybody on the path can then
read the traffic or take over the connection. CPUs without AES instructions,
such as the Raspberry Pi 4, are slower; we have no number.

## On your network

Network delay adds to all of the above, once per input report and twice per
round trip. Rules of thumb, none of them measured by us:

- Use Ethernet if you can, at least for one of the two machines. **Estimate:** a
  wired hop adds well under a millisecond; Wi-Fi adds a few, with spikes when
  the channel is busy.
- On Wi-Fi, use 5 or 6 GHz and turn off power saving on both ends
  (`iw dev wlan0 set power_save off`).
- A lost packet stalls TCP until it is sent again. If it was the only one in
  flight, Linux waits for at least its minimum retransmission timeout, 200 ms by
  default (`tcp_schedule_loss_probe`). On a dedicated low-latency route this can
  be lowered: `ip route change ... rto_min 20ms`.
- Over the internet see [TAILSCALE.md](TAILSCALE.md). A relayed path is the most
  common reason for bad latency.

`ping` between the two machines gives the network part.

## Measuring

```bash
ci/run-e2e.sh interop     # includes the comparison that CI checks
ci/boot-qemu.sh bench     # the table above; add builds with BENCH_SERVERS
```

The interop suite fails if the median latency is more than twice that of the
reference server in the same boot. Over 28 rounds of the current server the
ratio was 1.0 to 1.34; the limit only catches gross mistakes such as delayed or
batched replies.

`usbip-bench` and `cargo bench` measure encoding and buffer code in isolation.
They say nothing about latency over a network.
