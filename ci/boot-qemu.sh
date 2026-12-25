#!/usr/bin/env bash
# Boot the end-to-end VM, run one suite in it, and judge the outcome.
#
# Usage:
#   ./ci/boot-qemu.sh core
#   ./ci/boot-qemu.sh interop
#
# Environment:
#   QEMU_TIMEOUT  seconds before the VM is killed (default 600)
#   REQUIRE_KVM   1: fail when /dev/kvm is not usable instead of emulating
#   QEMU, QEMU_EXTRA  other QEMU binary, additional options
#   RESULTS_DIR   where results and logs go (default ci/results/SUITE)
#
# Exit status is 0 only if every test listed in ci/e2e/expected/SUITE.txt
# passed and the kernel log is clean; see ci/e2e/verify_results.py.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT_DIR="${KERNEL_OUT:-${SCRIPT_DIR}/kernel/out}"
QEMU="${QEMU:-qemu-system-x86_64}"
QEMU_TIMEOUT="${QEMU_TIMEOUT:-600}"

log() { echo "[boot-qemu] $*"; }
die() { echo "[boot-qemu] ERROR: $*" >&2; exit 1; }

SUITE="${1:-}"
EXPECTED="${SCRIPT_DIR}/e2e/expected/${SUITE}.txt"
[[ -n "${SUITE}" && -f "${EXPECTED}" ]] || die "usage: $0 core|interop"
RESULTS_DIR="${RESULTS_DIR:-${SCRIPT_DIR}/results/${SUITE}}"
for f in bzImage initramfs.cpio.gz; do
    [[ -s "${OUT_DIR}/${f}" ]] || die "missing ${OUT_DIR}/${f}; run ci/build-kernel.sh and ci/build-initramfs.sh"
done
command -v "${QEMU}" > /dev/null || die "${QEMU} not found"

if [[ -r /dev/kvm && -w /dev/kvm ]]; then
    ACCEL=(-accel kvm -cpu host -smp 2)
elif [[ "${REQUIRE_KVM:-0}" == 1 ]]; then
    die "/dev/kvm is not usable and REQUIRE_KVM=1"
else
    log "WARNING: no KVM, emulating in software; latency numbers are meaningless"
    ACCEL=(-accel tcg -cpu max -smp 2)
fi

# A fresh directory, so that results of an earlier run can never be read.
rm -rf "${RESULTS_DIR}"
mkdir -p "${RESULTS_DIR}"
SERIAL="${RESULTS_DIR}/serial.log"
: > "${SERIAL}"

log "Suite ${SUITE}, timeout ${QEMU_TIMEOUT}s, results in ${RESULTS_DIR}"
STATUS=0
# shellcheck disable=SC2086 # QEMU_EXTRA is a list of options
timeout --kill-after=10 "${QEMU_TIMEOUT}" "${QEMU}" \
    "${ACCEL[@]}" ${QEMU_EXTRA:-} \
    -m 1024 -no-reboot -display none -monitor none -nic none \
    -serial "file:${SERIAL}" \
    -kernel "${OUT_DIR}/bzImage" \
    -initrd "${OUT_DIR}/initramfs.cpio.gz" \
    -append "console=ttyS0,115200 panic=-1 e2e.suite=${SUITE}" \
    -virtfs "local,path=${RESULTS_DIR},mount_tag=share,security_model=none" \
    < /dev/null || STATUS=$?

exec python3 "${SCRIPT_DIR}/e2e/verify_results.py" \
    --suite "${SUITE}" --expected "${EXPECTED}" --results-dir "${RESULTS_DIR}" --vm-status "${STATUS}"
