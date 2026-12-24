#!/usr/bin/env bash
# Pack the initramfs of the end-to-end VM: BusyBox, the test suites, the
# usbprobe helper, the reference usbip tools and the binaries under test.
#
# Usage:
#   ./ci/build-initramfs.sh SERVER_BINARY CLIENT_BINARY
#
# Environment:
#   BENCH_SERVERS  directory with more server builds, named usbip-server-LABEL;
#                  the bench suite compares them in one boot
#
# Output: ci/kernel/out/initramfs.cpio.gz
#
# Needs: a statically linked busybox (Ubuntu: busybox-static), gcc with a
#        static libc, mke2fs, and the output of ci/build-kernel.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT_DIR="${KERNEL_OUT:-${SCRIPT_DIR}/kernel/out}"
BUSYBOX="${BUSYBOX:-$(command -v busybox || true)}"

log() { echo "[build-initramfs] $*"; }
die() { echo "[build-initramfs] ERROR: $*" >&2; exit 1; }

[[ $# -eq 2 ]] || die "usage: $0 SERVER_BINARY CLIENT_BINARY"
for f in "$1" "$2" "${OUT_DIR}/usbip" "${OUT_DIR}/usbipd"; do
    [[ -x "${f}" ]] || die "missing or not executable: ${f}"
done
SERVER_BIN="$(realpath "$1")"
CLIENT_BIN="$(realpath "$2")"

ROOT="$(mktemp -d)"
trap 'rm -rf "${ROOT}"' EXIT
mkdir -p "${ROOT}"/{bin,sbin,proc,sys,dev,etc,run,tmp,config,share,e2e,usr,var}
ln -s ../run "${ROOT}/var/run"
ln -s ../bin "${ROOT}/usr/bin"

# ---- BusyBox ---------------------------------------------------------------
[[ -n "${BUSYBOX}" ]] || die "busybox not found; install busybox-static or set BUSYBOX"
grep -q 'static' <<< "$(LC_ALL=C file -L "${BUSYBOX}")" || die "${BUSYBOX} is not statically linked"
cp -L "${BUSYBOX}" "${ROOT}/bin/busybox"
chmod 755 "${ROOT}/bin/busybox"

# Everything the guest scripts call. A missing applet is an error here and not
# a confusing test failure in the VM.
APPLETS=(
    awk basename cat cp cut dd dmesg echo grep head ip killall ln ls
    mkdir mkfifo mount printf readlink rm rmdir sed sh sha256sum sleep sort
    sync tail tee timeout tr true umount uname wc
)
AVAILABLE="$("${BUSYBOX}" --list)"
for applet in "${APPLETS[@]}"; do
    grep -qxF "${applet}" <<< "${AVAILABLE}" || die "${BUSYBOX} lacks the applet ${applet}"
    ln -s busybox "${ROOT}/bin/${applet}"
done

"${BUSYBOX}" sleep 0.01 || die "${BUSYBOX} sleep does not take fractions of a second"
"${BUSYBOX}" timeout -s KILL 5 "${BUSYBOX}" true || die "${BUSYBOX} timeout does not work as expected"
for script in "${SCRIPT_DIR}"/e2e/*.sh "${SCRIPT_DIR}/e2e/init"; do
    "${BUSYBOX}" sh -n "${script}" || die "${script} does not parse"
done

# ---- Programs --------------------------------------------------------------
"${CC:-gcc}" -static -O2 -Wall -Wextra -Werror -o "${ROOT}/bin/usbprobe" "${SCRIPT_DIR}/e2e/usbprobe.c"
install -m 755 "${SERVER_BIN}" "${ROOT}/bin/usbip-server"
install -m 755 "${CLIENT_BIN}" "${ROOT}/bin/usbip-client"
[[ -z "${BENCH_SERVERS:-}" ]] || install -m 755 "${BENCH_SERVERS}"/usbip-server-* "${ROOT}/bin/"
install -m 755 "${OUT_DIR}/usbip" "${OUT_DIR}/usbipd" "${ROOT}/bin/"

# Shared libraries of dynamically linked programs, at the paths ldd reports.
for bin in "${ROOT}"/bin/usbip*; do
    libs="$(ldd "${bin}" 2>&1 || true)"
    if grep -q 'not found' <<< "${libs}"; then
        die "unresolved libraries in $(basename "${bin}"): ${libs}"
    fi
    grep -oE '/[^ ]+' <<< "${libs}" | while IFS= read -r lib; do
        [[ -f "${lib}" ]] && install -D -m 755 "${lib}" "${ROOT}${lib}"
    done || true
done

# ---- Tests -----------------------------------------------------------------
cp "${SCRIPT_DIR}"/e2e/*.sh "${ROOT}/e2e/"
cp -R "${SCRIPT_DIR}/e2e/expected" "${ROOT}/e2e/"
install -m 755 "${SCRIPT_DIR}/e2e/init" "${ROOT}/init"
PATH="${PATH}:/usr/sbin:/sbin" mke2fs -q -F -t ext2 -b 1024 "${ROOT}/e2e/ext2.img" 4096

# ---- Pack ------------------------------------------------------------------
CPIO=(cpio)
command -v cpio > /dev/null || CPIO=("${BUSYBOX}" cpio)
(cd "${ROOT}" && find . | "${CPIO[@]}" -o -H newc) | gzip -6 > "${OUT_DIR}/initramfs.cpio.gz"
log "Wrote ${OUT_DIR}/initramfs.cpio.gz ($(du -h "${OUT_DIR}/initramfs.cpio.gz" | cut -f1))"
