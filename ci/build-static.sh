#!/usr/bin/env bash
# Build static Linux binaries of usbip-server and usbip-client.
#
# Usage: ./ci/build-static.sh TARGET
#   x86_64-unknown-linux-musl | aarch64-unknown-linux-musl |
#   armv7-unknown-linux-musleabihf
#
# Static musl binaries run on any distribution and any libc version, which
# matters on Raspberry Pi OS, LibreELEC and other small ARM systems. zig brings
# the C cross compiler, the musl headers and the kernel headers that the bundled
# libusb needs. The end-to-end tests run exactly these binaries.
set -euo pipefail

TARGET="${1:?usage: $0 TARGET}"
cd "$(dirname "${BASH_SOURCE[0]}")/.."

rustup target add "${TARGET}"
# Do not let a host libusb or libudev leak into a cross build.
export PKG_CONFIG_ALLOW_CROSS=0
cargo zigbuild --release --locked --target "${TARGET}" -p usbip-server --bin usbip-server
cargo zigbuild --release --locked --target "${TARGET}" -p usbip-client --bin usbip-client

for name in usbip-server usbip-client; do
    bin="target/${TARGET}/release/${name}"
    info="$(LC_ALL=C file "${bin}")"
    echo "${info}"
    grep -qE 'statically linked|static-pie linked' <<< "${info}" || {
        echo "ERROR: ${bin} is not statically linked" >&2
        exit 1
    }
done
