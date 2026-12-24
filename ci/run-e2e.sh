#!/usr/bin/env bash
# Build everything and run the end-to-end suites on a Linux x86_64 machine,
# the same way .github/workflows/e2e-linux.yml does it.
#
# Usage: ./ci/run-e2e.sh [core] [interop]     (default: both)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET=x86_64-unknown-linux-musl
SUITES=("$@")
[[ ${#SUITES[@]} -gt 0 ]] || SUITES=(core interop)

"${SCRIPT_DIR}/build-kernel.sh"
"${SCRIPT_DIR}/build-static.sh" "${TARGET}"
"${SCRIPT_DIR}/build-initramfs.sh" \
    "${SCRIPT_DIR}/../target/${TARGET}/release/usbip-server" \
    "${SCRIPT_DIR}/../target/${TARGET}/release/usbip-client"

STATUS=0
for suite in "${SUITES[@]}"; do
    "${SCRIPT_DIR}/boot-qemu.sh" "${suite}" || STATUS=1
done
exit "${STATUS}"
