# Hardware tests

For somebody with a Linux PC, a Windows PC, a Mac, an Android phone and TV, and a
game controller. Nothing here has been confirmed on real hardware yet. The tests
are ordered by how likely and how bad a failure would be; stop wherever you like.
The first six matter most.

**Notation.** SERVER is the address of the computer that shares, BUS-ID the
number from the list, such as `1-2`. "Linux B" is a second Linux computer;
a Raspberry Pi 2 or newer will do.

**For every failure record:** the test number, both systems and versions
(`uname -a`, `winver`, ...), the device (`lsusb` line), what you saw, and the logs
of both sides ([where they are](TROUBLESHOOTING.md#logs)). Items name anything
else that is needed. File it as an
[issue](https://github.com/stanvx/AnyPlug/issues).

**Preparation:** build or download as in the [README](../README.md) and
[SETUP.md](SETUP.md). On the Linux client: `sudo apt install evtest joystick`.

## Linux to Linux

1. **Install the server.** With the controller plugged in:

   ```bash
   sudo packaging/install.sh server --from target/release
   systemctl status usbip-server
   sudo usbip-server list
   ```

   *Expected:* the service is active, and the list shows the controller by name.
   *Record:* `journalctl -u usbip-server`.

2. **Install the client, pair, connect.**

   ```bash
   sudo packaging/install.sh client --from target/release   # on the client
   sudo usbip-server pair                                   # on the server
   sudo usbip-client pair SERVER                            # on the client, enter the code
   sudo usbip-client list SERVER
   sudo usbip-client connect SERVER BUS-ID
   lsusb && sudo evtest                                     # in another terminal
   ```

   *Expected:* `lsusb` on the client shows the controller, and evtest prints every
   button and axis at once. On the server it is gone from `/dev/input`.
   *Record:* `sudo dmesg | tail -50` of both.

3. **Disconnect.** Press Ctrl+C in `connect`.
   *Expected:* the controller vanishes from the client and works on the server
   again within 2 seconds, without unplugging. *Record:* `lsusb -t` on the server.

4. **Force feedback and rumble.** Connect again, then
   `fftest /dev/input/by-id/...-event-joystick` on the client.
   *Expected:* the effects run and stop when they should.

5. **Interruptions.** While connected, one after the other: turn Wi-Fi of the
   client off for 20 seconds; restart the service on the server; unplug the device
   for 5 seconds and plug it into the same socket.
   *Expected:* it comes back by itself each time, and no button stays pressed.
   *Record:* seconds until it works again.

6. **Restart.** Put the device into `/etc/usbip-client/config.toml` on the client
   ([SETUP.md](SETUP.md#client)) and restart both computers.
   *Expected:* without logging in, the device is there after a minute, and both are
   still paired. *Record:* `sudo usbip-client daemon-ctl status`.

7. **Other devices**, each with `list` and `connect`: a USB stick (copy 100 MB and
   compare with `sha256sum`), a keyboard, a USB serial adapter.
   *Expected:* they work. *Record:* the speed of the copy.

8. **Raspberry Pi as server:** repeat 1 to 3. *Record:* the model, `uname -m`, and
   `systemctl show usbip-server -p CPUUsageNSec` before and after a minute of play.

## Windows

9. **Windows as client.** Run the installer, install usbip-win2 0.9.8.1, restart.

   ```bat
   anyplug driver
   anyplug pair-with SERVER CODE
   anyplug list SERVER
   anyplug connect SERVER --busid BUS-ID
   ```

   *Expected:* the driver is ready, the controller shows up in `joy.cpl` and moves
   there. Ctrl+C removes it. *Record:* a screenshot of Device Manager.

10. **The window.** Do the same in the AnyPlug window, then close it.
    *Expected:* the device disconnects.

11. **Windows as server.** Use a device you can spare, and give it the WinUSB
    driver ([how](SETUP.md#which-devices-can-be-shared)). Then *Start menu >
    AnyPlug > Install Service* as administrator, and pair with the code it shows.
    *Expected:* a Linux client can connect it, also after restarting Windows
    without logging in. *Record:* the output of `anyplug devices` and
    `%SystemRoot%\System32\config\systemprofile\AppData\Roaming\AnyPlug\service.log` (as administrator).

12. **Update and remove.** Run the installer again, then uninstall and install.
    *Expected:* `anyplug paired --service` (as administrator) still lists the
    clients.

## Android

13. **Phone as server.** Plug the controller into the phone with an OTG adapter,
    open AnyPlug, share it and tap to show a pairing code. On Linux:

    ```bash
    sudo usbip-client pair PHONE CODE
    sudo usbip-client list PHONE
    sudo usbip-client connect PHONE BUS-ID
    ```

    *Expected:* it works, also 10 minutes after the phone's screen went off.
    *Record:* phone model, Android version.

14. **TV as server.** The same with the TV app, using only the remote control.
    *Expected:* every button can be reached. *Record:* a photo of where it gets stuck.

15. **Phone or TV as client** without root.
    *Expected:* the app says that this device cannot use remote devices.

## Mac

16. **Mac as server.** `sudo packaging/install.sh server --from target/release`,
    `sudo usbip-server pair`, then connect from Linux.
    *Expected:* the controller works on Linux; after Ctrl+C it works on the Mac
    again. *Record:* macOS version, chip, `/var/log/anyplug-server.log`.

17. **Mac as client.** `cargo run --release -p usbip-client -- connect SERVER BUS-ID`
    *Expected:* a message that this build cannot attach devices, and no crash.

## Latency

Use tests with the same controller and the same two Linux computers. Let `ping`
run for a minute each time: `ping -c 300 -i 0.2 SERVER`.

18. **Ethernet, 5 GHz Wi-Fi, 2.4 GHz Wi-Fi.** For each: `ping` (min, average, max,
    mdev), then play for five minutes.
    *Expected:* on Ethernet you notice no difference to a local controller.
    *Record:* the ping line, and whether input stuttered.

19. **A number.** Film the controller and the client's screen with evtest or
    `jstest-gtk` in slow motion (240 frames per second), and count the frames from
    pressing a button to the change on the screen, ten times. Repeat with the
    controller plugged into the client.
    *Record:* both averages. Their difference is what AnyPlug and the network add.

20. **Encryption.** Repeat 19 with `--allow-plaintext` in
    `/etc/anyplug/server.env` and `sudo usbip-client connect SERVER BUS-ID --plaintext`.
    *Record:* the average.

21. **Tailscale**, with the client in another network, such as a phone hotspot:

    ```bash
    sudo packaging/install.sh server --from target/release --tailscale   # server
    sudo usbip-client discover --tailscale                               # client
    tailscale ping SERVER-NAME
    sudo usbip-client connect SERVER-NAME BUS-ID
    ```

    *Expected:* the server is listed with a direct path, and the controller works.
    From the server's local network, `usbip-client list` with its normal address
    fails. *Record:* direct or relayed, the delay of `tailscale ping`, and whether a
    game is playable.

## Next to Moonlight

22. **A game.** Sunshine on the gaming PC, Moonlight on the computer or TV with the
    controller; connect the controller to the PC with AnyPlug. Set
    `controller = disabled` in Sunshine ([why](MOONLIGHT.md)).
    *Expected:* the game sees one controller, each press acts once, and picture and
    sound stay smooth for 15 minutes.
    *Record:* the statistics overlay of Moonlight with and without AnyPlug.

23. **The same without changing Sunshine.**
    *Expected:* still one controller if Moonlight runs on the Linux computer that
    shares it. *Record:* how many controllers the game lists.
