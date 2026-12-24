#!/usr/bin/env bash
# Install cargo-zigbuild and zig, pinned, on a CI runner and put them on PATH.
# Used by ci/build-static.sh.
set -euo pipefail

VENV="${RUNNER_TEMP:-/tmp}/zigbuild"
python3 -m venv "${VENV}"
"${VENV}/bin/pip" install --quiet --disable-pip-version-check \
    ziglang==0.15.1 cargo-zigbuild==0.20.1
if [[ -n "${GITHUB_PATH:-}" ]]; then
    echo "${VENV}/bin" >> "${GITHUB_PATH}"
else
    echo "Add ${VENV}/bin to PATH"
fi
