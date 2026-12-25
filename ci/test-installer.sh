#!/usr/bin/env bash
# Tests packaging/install.sh on a machine with systemd, as root. It installs,
# updates and removes AnyPlug for real, so run it only on a throwaway machine.
#
# Usage: ./ci/test-installer.sh DIR_WITH_BINARIES
set -euo pipefail

binaries="$(cd "${1:?usage: $0 DIR_WITH_BINARIES}" && pwd)"
cd "$(dirname "${BASH_SOURCE[0]}")/.."
installer=packaging/install.sh
work="$(mktemp -d)"
releases="${work}/releases"
trap 'kill "${web:-}" 2>/dev/null || true; rm -rf "${work:?}"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
refuses() { # EXPECTED_MESSAGE COMMAND...
    local expected="$1" output
    shift
    if output="$("$@" 2>&1)"; then fail "should not succeed: $*"; fi
    grep -qF "${expected}" <<< "${output}" || fail "$* said: ${output}"
}

suffix="$(uname -m)-linux"
ci/package-release.sh tar "${releases}/latest/download" "${suffix}" \
    "${binaries}/usbip-server" "${binaries}/usbip-client"
(cd "${releases}/latest/download" && sha256sum ./*.tar.gz | sed 's|\./||' > SHA256SUMS)
python3 -m http.server --bind 127.0.0.1 --directory "${releases}" 18080 2>/dev/null &
web=$!
sleep 1
export ANYPLUG_RELEASES_URL=http://127.0.0.1:18080

echo "== Refuses what cannot work, before it changes anything"
mkdir "${work}/armv6"
# shellcheck disable=SC2016 # expanded by that script
printf '#!/bin/sh\n[ "$1" = -s ] && echo Linux || echo armv6l\n' > "${work}/armv6/uname"
chmod +x "${work}/armv6/uname"
refuses "no build for ARMv6" env PATH="${work}/armv6:${PATH}" sh "${installer}" server
refuses "SHA256SUMS" sh "${installer}" server --version v0.0.1
refuses "needs VID:PID" sh "${installer}" server --allow mouse
archive="${releases}/latest/download/usbip-client-${suffix}.tar.gz"
cp "${archive}" "${work}/good.tar.gz"
echo x >> "${archive}"
refuses "is damaged" sh "${installer}" both
mv "${work}/good.tar.gz" "${archive}"
[[ ! -e /usr/local/bin/usbip-server ]] || fail "a refused installation left files"

echo "== Installs"
mkdir -p /etc/anyplug
# CI machines have no USB devices.
echo 'ANYPLUG_SERVER_OPTIONS="--fake-devices 1-1:046d:c261"' > /etc/anyplug/server.env
sh "${installer}" both
systemctl is-active usbip-server usbip-client
systemd-analyze verify /etc/systemd/system/usbip-{server,client}.service
usbip-client daemon-ctl status

echo "== The commands and the services use the same keys"
refuses "Pair first" usbip-client list 127.0.0.1
usbip-server pair > "${work}/pair.log" &
sleep 1
usbip-client pair 127.0.0.1 "$(sed -n 's/^Pairing code: //p' "${work}/pair.log")"
usbip-client list 127.0.0.1 | grep 046d:c261
refuses "sudo usbip-server pair" setpriv --reuid 65534 --clear-groups usbip-server pair

echo "== An update and a new installation keep keys and settings"
sh "${installer}" both > /dev/null
usbip-client list 127.0.0.1 | grep 046d:c261
sh "${installer}" uninstall
[[ ! -e /usr/local/bin/usbip-server && ! -e /etc/systemd/system/usbip-server.service ]] ||
    fail "uninstall left files"
sh "${installer}" both --from "${binaries}" > /dev/null
usbip-client list 127.0.0.1 | grep 046d:c261

echo "== Options are never replaced"
refuses "already set up with other options" sh "${installer}" server --tailscale --from "${binaries}"
grep -q fake-devices /etc/anyplug/server.env || fail "the options are gone"
echo 'ANYPLUG_SERVER_OPTIONS="--allow 046d:c261"' > /etc/anyplug/server.env
sh "${installer}" server --allow 046d:c261 --from "${binaries}" > /dev/null

echo "== --purge removes them"
sh "${installer}" uninstall --purge
[[ ! -e /var/lib/anyplug && ! -e /etc/anyplug/server.env ]] || fail "purge left keys or settings"
echo "The installer works."
