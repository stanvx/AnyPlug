#!/bin/sh
# Starts usbip-server with the options from the add-on's configuration page.
set -eu

options="${ANYPLUG_OPTIONS_FILE:-/data/options.json}"
option() { jq -r "$1" "${options}"; }

# The identity key and the paired clients survive updates only in /data.
export ANYPLUG_STATE_DIR="${ANYPLUG_STATE_DIR:-/data/anyplug}"

set -- --port "$(option '.port // 3240')"
[ "$(option .allow_unpaired)" != true ] || set -- "$@" --allow-unpaired
[ "$(option .encryption)" != true ] || set -- "$@" --encrypt
metrics_port="$(option '.metrics_port // 0')"
[ "${metrics_port}" = 0 ] || set -- "$@" --metrics-port "${metrics_port}"
for id in $(option '.allowlist // [] | .[]'); do
    set -- "$@" --allow "${id}"
done

if [ "$(option .show_pairing_code)" = true ]; then
    (sleep 2; exec usbip-server pair --minutes 10) &
fi

exec usbip-server "$@"
