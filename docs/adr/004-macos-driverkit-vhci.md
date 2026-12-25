---
adr: 004
title: macOS client via IOUSBHostControllerInterface
status: accepted, not verified on a Mac
date: 2026-06-14
revised: 2026-12-24
---

# macOS client via IOUSBHostControllerInterface

This replaces the first version of this ADR, which proposed a DriverKit
extension. The file name is kept so that links work.

## Context

To use a remote USB device, a computer needs a virtual USB host controller.
Linux has `vhci_hcd` and Windows has usbip-win2. Both speak USB/IP in the
kernel.

The first version of this ADR said that macOS offers nothing comparable, that
user space cannot create USB devices, and that a DriverKit extension with a
Swift daemon was therefore needed. That was wrong:

- Since macOS 10.15, the public IOUSBHost framework has
  [`IOUSBHostControllerInterface`](https://developer.apple.com/documentation/iousbhost/iousbhostcontrollerinterface).
  A process describes a controller, receives the commands and transfers of the
  kernel, and answers them. The kernel enumerates the devices, and the drivers
  of macOS bind to them as usual.
- Two independent USB/IP clients work this way:
  [usbip-macos](https://github.com/carlossless/usbip-macos) and
  [MacUSBIP](https://github.com/tarekwasfy01/MacUSBIP).
- The proposed extension would have used DriverKit's `IOUSBHostDevice`, which
  is for talking to existing devices, not for creating them.

## Decision

Implement the client in Rust, in process, with `IOUSBHostControllerInterface`.

- The framework is called through the `objc2` bindings. They are generated from
  Apple's headers, so the calls and constants are type-checked on any platform,
  without an Apple SDK. That matters because the project has no Mac.
- Everything that can go wrong in the translation lives in a state machine
  without I/O or macOS calls, `vhci_macos_engine.rs`, tested on Linux.
- Every device gets its own controller with one port. A failure affects one
  device, and detaching destroys its controller.

## How it works

All messages are 16 bytes. Handlers run on one serial queue.

| Object | States | Who moves it |
|---|---|---|
| Controller | off, paused, active | Commands of the kernel |
| Port | off, powered, suspended, active | Commands; we report connect and link state |
| Device | destroyed, paused, active | Commands; we choose the address |
| Endpoint | destroyed, halted, paused, active | Commands, doorbells, failed completions |

Apple supplies a state machine class for each. We pass every command to it and
answer through it. Each endpoint has a queue of transfer messages in shared
memory. A doorbell tells that there are new ones.

| Queue | USB/IP |
|---|---|
| Setup, normal, status messages | One `CMD_SUBMIT` on endpoint 0 |
| Normal message, bulk or interrupt | One `CMD_SUBMIT`, up to 8 or 4 under way |
| `RET_SUBMIT` | Completion of the first message, in queue order |
| Pause of an IN endpoint | `CMD_UNLINK`, and submitted again if the queue did not move |
| Queue moved, endpoint reset or destroyed | `CMD_UNLINK` for what is under way |
| Connection lost | Completions with status offline, then port disconnect |

## Requirements

`com.apple.developer.usb.host-controller-interface` must be in the signature,
backed by a provisioning profile. Apple calls it a managed entitlement, and
[grants it by hand](https://developer.apple.com/forums/thread/802495) to members
of the developer program. `docs/SETUP.md` has the steps. Without it the client
explains that this build cannot attach devices.

## Limitations

- No isochronous transfers, hence no audio and no webcams. usbip-macos reports
  that the interface does not handle them properly.
- No bulk streams. Disks that prefer UAS may not work, because macOS may choose
  UAS although neither USB/IP nor the interface supports it.
- A port reset is not passed on to the remote device, as on Linux.
- Completions are delivered at 1000 Hz, the rate of the known working clients,
  which adds up to 1 ms. Apple documents that zero delivers them at once. Try
  that first when tuning on a Mac.

## What is not proven

Nothing here has run on a Mac. These points need checking there first:

1. The program links, starts, and finds its entitlement.
2. The kernel accepts our answers for ports: we change the link state on
   suspend, resume and disable, where the known clients differ.
3. A completion with an error status halts the endpoint, and the kernel then
   resets it. The engine relies on that.
4. The state machine follows links between parts of a queue by itself. If a
   queue starts with a link that wants no response, we log it and stop.
5. Refusing an isochronous endpoint fails only the alternate setting that has
   it, not the whole device.
6. The controller exception handler gets the interface as its context. If it
   does not, a dead controller is noticed only when the connection ends.

## Alternatives

- **DriverKit extension:** has no public way to provide a USB host controller,
  and would need entitlements, a system extension and user approval as well.
- **Kernel extension:** needs reduced security settings on Apple silicon, and
  Apple advises against new ones.
- **Swift or Objective-C shim:** could not be compiled or checked at all without
  a Mac, and would need a foreign function interface in both directions.
- **Using one of the existing clients:** usbip-macos had no license when we
  looked. MacUSBIP is BSD-2-Clause, in Go and Objective-C.

## Sources

Apple's documentation and the comments of its headers, as reproduced by the
[`objc2-io-usb-host`](https://crates.io/crates/objc2-io-usb-host) crate
(Zlib, Apache-2.0 or MIT). The two clients named above were read to learn how
the kernel behaves where Apple says nothing: that pausing an endpoint precedes
cancelling, that endpoint commands may point to a configuration descriptor, that
no frame may be reported twice, and that a refused command is answered with a
plain interrupt. No code was copied from either.
