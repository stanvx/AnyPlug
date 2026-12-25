#!/usr/bin/env bash
# Build everything the end-to-end VM takes from the Linux kernel tree:
#
#   ci/kernel/out/bzImage        the VM kernel
#   ci/kernel/out/usbip          reference USB/IP client  (tools/usb/usbip)
#   ci/kernel/out/usbipd         reference USB/IP server  (tools/usb/usbip)
#   ci/kernel/out/config.final   the .config that was really built
#   ci/kernel/out/stamp          hash of all the inputs
#
# Inputs, all of which are part of the stamp and of the CI cache key:
#   ci/kernel/version, ci/kernel/config, this script
#
# Usage:
#   ./ci/build-kernel.sh
#   KERNEL_VERSION=6.12.10 ./ci/build-kernel.sh          # other version
#   KERNEL_TARBALL=/path/linux.tar.gz ./ci/build-kernel.sh  # no download
#
# Needs: gcc make flex bison bc xz libelf-dev libssl-dev
#        autoconf automake libtool pkg-config libudev-dev
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
KERNEL_DIR="${SCRIPT_DIR}/kernel"
CONFIG_SRC="${KERNEL_DIR}/config"
OUT_DIR="${KERNEL_OUT:-${KERNEL_DIR}/out}"
KERNEL_VERSION="${KERNEL_VERSION:-$(tr -d '[:space:]' < "${KERNEL_DIR}/version")}"
WORK_DIR="${KERNEL_WORK:-${TMPDIR:-/tmp}/anyplug-kernel-${KERNEL_VERSION}}"
JOBS="$(nproc)"

log() { echo "[build-kernel] $*"; }
die() { echo "[build-kernel] ERROR: $*" >&2; exit 1; }

# Every CONFIG_ line of the fragment must be in the final .config, verbatim.
# olddefconfig silently drops options that were renamed or whose dependencies
# are not met, and a dropped vhci driver is how this suite once tested nothing.
verify_config() {
    local fragment="$1" final="$2" line missing=0
    while IFS= read -r line; do
        [[ "${line}" == CONFIG_* ]] || continue
        if ! grep -qxF -- "${line}" "${final}"; then
            echo "[build-kernel] ERROR: required ${line}, got: $(
                grep -E "^(# )?${line%%=*}[ =]" "${final}" || echo "option absent")" >&2
            missing=$((missing + 1))
        fi
    done < "${fragment}"
    [[ ${missing} -eq 0 ]] || die "${missing} required kernel option(s) missing after olddefconfig"
    log "All $(grep -c '^CONFIG_' "${fragment}") required kernel options are set"
}

if [[ "${1:-}" == "--verify-config" ]]; then
    verify_config "$2" "$3"
    exit 0
fi

# ---- Up to date? -----------------------------------------------------------
STAMP="$( { echo "${KERNEL_VERSION}"; cat "${CONFIG_SRC}" "${BASH_SOURCE[0]}"; } | sha256sum | cut -d' ' -f1)"
if [[ -f "${OUT_DIR}/stamp" && "$(cat "${OUT_DIR}/stamp")" == "${STAMP}" ]]; then
    for f in bzImage usbip usbipd config.final; do
        [[ -s "${OUT_DIR}/${f}" ]] || die "${OUT_DIR}/${f} is missing although the stamp matches; delete ${OUT_DIR}"
    done
    log "Outputs match the inputs, nothing to do"
    exit 0
fi
rm -rf "${OUT_DIR}"
mkdir -p "${OUT_DIR}" "${WORK_DIR}"

# ---- Source ----------------------------------------------------------------
SRC="${WORK_DIR}/src"
if [[ ! -f "${SRC}/.extracted" ]]; then
    TARBALL="${KERNEL_TARBALL:-}"
    if [[ -z "${TARBALL}" ]]; then
        TARBALL="${WORK_DIR}/linux.tar.xz"
        URL="https://cdn.kernel.org/pub/linux/kernel/v${KERNEL_VERSION%%.*}.x/linux-${KERNEL_VERSION}.tar.xz"
        log "Downloading ${URL}"
        curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 "${URL}" -o "${TARBALL}.part"
        mv "${TARBALL}.part" "${TARBALL}"
    fi
    log "Extracting ${TARBALL}"
    rm -rf "${SRC}"
    mkdir -p "${SRC}"
    tar -xf "${TARBALL}" -C "${SRC}" --strip-components=1
    touch "${SRC}/.extracted"
fi

# ---- Configure -------------------------------------------------------------
KBUILD="${WORK_DIR}/build"
mkdir -p "${KBUILD}"
cp "${CONFIG_SRC}" "${KBUILD}/.config"
make -s -C "${SRC}" O="${KBUILD}" ARCH=x86_64 olddefconfig
verify_config "${CONFIG_SRC}" "${KBUILD}/.config"

# ---- Kernel ----------------------------------------------------------------
log "Building Linux ${KERNEL_VERSION} with ${JOBS} jobs"
make -s -C "${SRC}" O="${KBUILD}" ARCH=x86_64 -j"${JOBS}" bzImage

# ---- Reference USB/IP tools ------------------------------------------------
# libusbip is linked statically; libudev stays dynamic because distributions
# do not ship libudev.a. build-initramfs.sh copies the shared libraries.
log "Building the reference usbip and usbipd"
TOOLS="${WORK_DIR}/usbip"
rm -rf "${TOOLS}"
cp -R "${SRC}/tools/usb/usbip" "${TOOLS}"
(
    cd "${TOOLS}"
    ./autogen.sh
    ./configure --disable-shared --enable-static --without-tcp-wrappers
    # The tree uses -Werror; a newer runner compiler must not break us.
    make -j"${JOBS}" EXTRA_CFLAGS="-Wall -Wextra -std=gnu99"
) > "${WORK_DIR}/usbip-build.log" 2>&1 || {
    tail -60 "${WORK_DIR}/usbip-build.log" >&2
    die "building tools/usb/usbip failed"
}

cp "${KBUILD}/arch/x86/boot/bzImage" "${OUT_DIR}/bzImage"
cp "${KBUILD}/.config" "${OUT_DIR}/config.final"
cp "${TOOLS}/src/usbip" "${TOOLS}/src/usbipd" "${OUT_DIR}/"
echo "${STAMP}" > "${OUT_DIR}/stamp"
log "Done"
ls -l "${OUT_DIR}"
