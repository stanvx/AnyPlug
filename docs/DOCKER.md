# Docker Deployment

AnyPlug Server is available as a multi-architecture Docker container. Targets:

| Architecture | Use Case |
|--------------|----------|
| `amd64` | x86_64 servers, cloud VMs, Intel NUCs |
| `arm64` | Raspberry Pi 4/5, Apple Silicon, ARM servers |
| `armv7` | Raspberry Pi 2/3, older ARM NAS devices |

## Quick Start

```bash
# Pull and run
docker run -d \
  --name anyplug-server \
  --network host \
  --privileged \
  -v /dev/bus/usb:/dev/bus/usb \
  -v anyplug-state:/var/lib/anyplug \
  ghcr.io/stanvx/anyplug-server:latest

# With server options, which replace the default ones
docker run -d \
  --name anyplug-server \
  --network host \
  --privileged \
  -v /dev/bus/usb:/dev/bus/usb \
  -v anyplug-state:/var/lib/anyplug \
  ghcr.io/stanvx/anyplug-server:latest \
  --bind 0.0.0.0 --allow 046d:c261 --allow 046d:c29b
```

## Docker Compose

```bash
docker-compose up -d
```

Set `command:` in `docker-compose.yml` to change the server's options.

## Pairing

Only paired clients can use the devices. Show a code, and enter it on the client within 5 minutes:

```bash
docker exec anyplug-server usbip-server pair
usbip-client pair <host> XXXX-XXXX-XXXX
```

`docker exec anyplug-server usbip-server clients` lists them and `... revoke NAME` removes one. The volume at `/var/lib/anyplug` holds the server's identity and the paired clients. Without it every new container has to be paired again.

The `usbip` tool of the kernel and the Android app cannot pair yet. `--allow-unpaired` serves them, and everybody else who can reach the port.

## REST API and web console

Add `--api-port 3241` to the options. The API then listens on 127.0.0.1 of the host (with host networking), and `docker exec anyplug-server usbip-server token` prints its token. To set the token yourself, pass `ANYPLUG_API_TOKEN` (at least 16 characters). See [PORTS.md](api/PORTS.md#api-port-3241).

## Configuration

The server is configured with command line options only, see `docker run --rm ghcr.io/stanvx/anyplug-server:latest --help`.

## Building Locally

```bash
# Build for your native architecture
docker build -t anyplug-server .

# Build for a specific platform
docker build --platform linux/arm64 -t anyplug-server:arm64 .

# Multi-arch build (requires buildx)
docker buildx build \
  --platform linux/amd64,linux/arm64,linux/arm/v7 \
  -t anyplug-server:latest \
  --push .
```

## NAS Deployments

### Synology (DSM)

```bash
# On DSM: Docker → Registry → search "anyplug-server"
# Or via CLI:
docker run -d \
  --name anyplug-server \
  --network host \
  --privileged \
  -v /dev/bus/usb:/dev/bus/usb \
  -v anyplug-state:/var/lib/anyplug \
  ghcr.io/stanvx/anyplug-server:latest
```

### QNAP

```bash
# Container Station → Create → search "anyplug-server"
# Set network mode to Host, enable Privileged mode
```

### Raspberry Pi OS

```bash
# Pull the ARM64 image
docker pull ghcr.io/stanvx/anyplug-server:latest

# Run with host networking for mDNS support
docker run -d \
  --name anyplug-server \
  --network host \
  --privileged \
  -v /dev/bus/usb:/dev/bus/usb \
  -v anyplug-state:/var/lib/anyplug \
  --restart unless-stopped \
  ghcr.io/stanvx/anyplug-server:latest
```

## Notes

- **Privileged mode is required** for USB device access. For production, consider a device-specific cgroup allowlist instead.
- **Host networking** simplifies mDNS advertisement. If using bridge mode, mDNS may not cross the bridge — clients will need the server's host IP.
- The container expects `/dev/bus/usb` to be available. On systems without USB (cloud VMs), the server will start but find no devices to export.
