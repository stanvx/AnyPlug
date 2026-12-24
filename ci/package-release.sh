#!/usr/bin/env bash
# Pack binaries for a release and check that a release is complete.
#
# Usage:
#   ./ci/package-release.sh tar OUT_DIR SUFFIX BINARY...
#       writes OUT_DIR/NAME-SUFFIX.tar.gz for each binary, with the binary and
#       its systemd unit or launchd job at the top level. packaging/install.sh
#       downloads these names, for example usbip-server-aarch64-linux.tar.gz.
#   ./ci/package-release.sh check DIR
#       fails unless DIR holds exactly the files of a full release, none of
#       them empty, and then writes DIR/SHA256SUMS.
set -euo pipefail

ASSETS=(
    usbip-server-x86_64-linux.tar.gz
    usbip-client-x86_64-linux.tar.gz
    usbip-server-aarch64-linux.tar.gz
    usbip-client-aarch64-linux.tar.gz
    usbip-server-armv7-linux-gnueabihf.tar.gz
    usbip-client-armv7-linux-gnueabihf.tar.gz
    usbip-server-universal-macos.tar.gz
    usbip-server-x86_64-windows.zip
    anyplug-x86_64-windows.zip
    anyplug-x86_64-windows-setup.exe
    anyplug-app-release.apk
    anyplug-tv-release.apk
)

die() { echo "ERROR: $*" >&2; exit 1; }

case "${1:-}" in
tar)
    [[ $# -ge 4 ]] || die "usage: $0 tar OUT_DIR SUFFIX BINARY..."
    out="$2"
    suffix="$3"
    shift 3
    repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    mkdir -p "${out}"
    for binary in "$@"; do
        [[ -s "${binary}" ]] || die "missing binary: ${binary}"
        name="$(basename "${binary}")"
        stage="$(mktemp -d)"
        install -m 755 "${binary}" "${stage}/${name}"
        install -m 644 "${repo}/LICENSE" "${stage}/LICENSE"
        case "${suffix}" in
        *-macos) service="${repo}/macos/io.github.stanvx.anyplug.server.plist" ;;
        *) service="${repo}/packaging/systemd/${name}.service" ;;
        esac
        install -m 644 "${service}" "${stage}/"
        tar -czf "${out}/${name}-${suffix}.tar.gz" -C "${stage}" .
        rm -rf "${stage}"
        echo "Packed ${out}/${name}-${suffix}.tar.gz"
    done
    ;;
check)
    [[ $# -eq 2 && -d "$2" ]] || die "usage: $0 check DIR"
    cd "$2"
    status=0
    for asset in "${ASSETS[@]}"; do
        [[ -s "${asset}" ]] || { echo "ERROR: missing or empty: ${asset}" >&2; status=1; }
    done
    for file in *; do
        [[ "${file}" == SHA256SUMS || " ${ASSETS[*]} " == *" ${file} "* ]] ||
            { echo "ERROR: unexpected file: ${file}" >&2; status=1; }
    done
    [[ ${status} -eq 0 ]] || die "the release is not complete"
    sha256sum "${ASSETS[@]}" > SHA256SUMS
    cat SHA256SUMS
    ;;
*)
    die "usage: $0 tar|check ..."
    ;;
esac
