# Server in a container

For Linux machines on x86_64 and arm64, such as a NAS. On an ordinary Linux
computer the [installer](SETUP.md#linux) is simpler and gives the server fewer
rights. Docker on Windows and macOS cannot reach USB devices.

No image has been published yet, so build it from the source folder:

```bash
docker compose up -d --build
```

`docker-compose.yml` contains the rest: host networking, so that the server hears
about plugged in devices and can announce itself; a privileged container, to take
devices away from their drivers; and a volume for the keys, without which every
new container would have to be paired again.

From the first release after v0.5.1 on, there is an image:

```bash
docker run -d --name anyplug-server --restart unless-stopped \
  --network host --privileged \
  -v /dev/bus/usb:/dev/bus/usb -v anyplug-state:/var/lib/anyplug \
  ghcr.io/stanvx/anyplug-server:latest
```

## Use

```bash
docker exec anyplug-server usbip-server list
docker exec anyplug-server usbip-server pair      # shows the code for the client
docker exec anyplug-server usbip-server clients
docker logs anyplug-server
```

Options of the server go to the end of `docker run`, or to `command:` in
`docker-compose.yml`, where they replace the default ones:

```yaml
command: ["--allow", "046d:c261"]
```

`docker exec anyplug-server usbip-server --help` lists them. For the REST API add
`--api-port`; it listens on 127.0.0.1 of the host. See
[PORTS.md](api/PORTS.md#api-port-3241).

If no device is listed, look whether `/dev/bus/usb` exists on the host. Virtual
machines need the devices passed through first.
