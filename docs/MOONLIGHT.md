# AnyPlug together with Moonlight, Sunshine and Steam Remote Play

Video streaming and AnyPlug complement each other: the stream carries picture
and sound to the couch, AnyPlug carries the real USB device back to the gaming
PC. Moonlight itself passes on
[only gamepad input, as a virtual controller](https://github.com/moonlight-stream/moonlight-docs/wiki/Frequently-Asked-Questions#can-i-use-special-input-hardware-like-flight-sticks-steering-wheels-gyros-etc)
and recommends USB passthrough for wheels, flight sticks and the like.

**Status:** compiled from the documentation and source code linked here. We have
not run AnyPlug alongside any of these programs.

## Ports

| Program | TCP | UDP |
|---|---|---|
| AnyPlug | 3240, and 3241 with `--api-port` | 5353 (mDNS) |
| [Sunshine and Moonlight](https://github.com/moonlight-stream/moonlight-docs/wiki/Setup-Guide#manual-port-forwarding-advanced) | 47984, 47989, 48010, web UI 47990 | 47998 to 48000, 48002, 48010, and 5353 (mDNS) |
| Steam Remote Play | 27036, 27037 | 27031 to 27036, 10400, 10401 |

No port is used twice. Sunshine derives its ports from the
[`port` setting](https://github.com/LizardByte/Sunshine/blob/master/docs/configuration.md#port)
(47989 by default); only a very unusual value would reach 3240. The Steam ports
are those the
[NixOS firewall module](https://github.com/NixOS/nixpkgs/blob/master/nixos/modules/programs/steam.nix)
opens, because Valve's
[list](https://help.steampowered.com/faqs/view/2EA8-4D75-DA21-31EB) could not be
read automatically.

mDNS port 5353 is shared by design. AnyPlug opens it with address and port
reuse and announces `_usbip._tcp`, Sunshine announces `_nvstream._tcp`.

## The controller shows up twice

If Moonlight forwards the same controller that AnyPlug passes through, the game
sees two controllers doing the same thing: the real one, imported by AnyPlug,
and the virtual one Sunshine creates. Menus jump two entries at a time, or the
game listens to the wrong one.

Turn off controller input in Sunshine on the gaming PC. In its web UI set
**controller** to disabled, or in `sunshine.conf`:

```ini
controller = disabled
```

The option is documented as
["Whether to allow controller input from the client"](https://github.com/LizardByte/Sunshine/blob/master/docs/configuration.md#controller)
and is on by default. It applies to all clients of that host, so leave it on if
someone else plays with a controller through Moonlight at the same time.

Usually AnyPlug avoids the problem by itself: while a device is exported from a
Linux machine its local driver is detached, so Moonlight on that machine no
longer sees it. The setting is still needed when

- the controller is also connected by Bluetooth,
- Moonlight has "Force gamepad #1 always connected" (PC) enabled, or "Automatic
  gamepad presence detection" (Android) disabled. Both keep a virtual controller
  on the host that takes the place of player 1.

Moonlight for Android has its own
[USB driver for Xbox controllers](https://github.com/moonlight-stream/moonlight-android/blob/master/app/src/main/res/values/strings.xml)
("Xbox 360/One USB gamepad driver"). Only one app can hold a USB device, so turn
that off if AnyPlug exports the controller from the same Android device.

In Steam Remote Play the client forwards controllers too. We found no documented
setting on the host that is equivalent to Sunshine's.

## Bandwidth

Sunshine can mark audio and video packets for priority on the network
([`dscp_tagging`](https://github.com/LizardByte/Sunshine/blob/master/docs/configuration.md#dscp_tagging)),
and AnyPlug marks its own ([PERFORMANCE.md](PERFORMANCE.md)). They do not exclude
each other. If Wi-Fi gets worse with marking, some routers handle it badly: set
`ANYPLUG_NO_QOS=1`.
