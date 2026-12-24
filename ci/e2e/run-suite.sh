#!/bin/sh
# Run every test named in expected/SUITE.txt, in that order, each in its own
# process with a deadline, and append one JSON line per test to
# /share/results.jsonl. Runs inside the VM under BusyBox sh.

SUITE="$1"
# The three paths can be overridden so that the runner itself can be tested.
E2E_DIR="${E2E_DIR:-/e2e}"
SHARE="${SHARE:-/share}"
E2E_TMP="${E2E_TMP:-/tmp}"
TEST_TIMEOUT="${TEST_TIMEOUT:-90}"
export E2E_DIR SHARE E2E_TMP

RESULTS="${SHARE}/results.jsonl"
LIST="${E2E_DIR}/expected/${SUITE}.txt"
SCRIPT="${E2E_DIR}/suite-${SUITE}.sh"

result() { # name status duration_ms detail
    # Keep the JSON valid whatever a failing tool printed.
    detail=$(printf '%s' "$4" | tr -d '\\"' | tr -c ' -~' ' ' | cut -c1-300)
    line="{\"test\":\"$1\",\"status\":\"$2\",\"duration_ms\":$3,\"detail\":\"${detail}\"}"
    echo "${line}" >> "${RESULTS}"
    echo "RESULT ${line}"
}

now_ms() { awk '{ printf "%d", $1 * 1000 }' /proc/uptime; }

: > "${RESULTS}"
if [ ! -f "${LIST}" ] || [ ! -f "${SCRIPT}" ]; then
    result setup fail 0 "no such suite: ${SUITE}"
    exit 1
fi
mkdir -p "${SHARE}/logs"

grep -v -e '^#' -e '^$' "${LIST}" > "${E2E_TMP}/tests"

# A test that exists but is not listed would never run: say so.
# shellcheck disable=SC2013 # test names have no spaces
for name in $(sed -n 's/^test_\([a-z0-9_]*\)().*/\1/p' "${SCRIPT}"); do
    grep -qx "${name}" "${E2E_TMP}/tests" || result "${name}" fail 0 "defined but missing from expected/${SUITE}.txt"
done

while read -r name; do
    echo ""
    echo "=== TEST ${name} ==="
    [ -w /dev/kmsg ] && echo "e2e: begin ${name}" > /dev/kmsg
    T="${E2E_TMP}/t/${name}"
    mkdir -p "${T}"
    rm -f "${T}/reason"
    export T

    start=$(now_ms)
    timeout -s KILL "${TEST_TIMEOUT}" \
        sh -c '. "$0/lib.sh"; . "$1"; "test_$2"' "${E2E_DIR}" "${SCRIPT}" "${name}" < /dev/null
    code=$?
    took=$(($(now_ms) - start))

    if [ "${code}" -eq 0 ]; then
        result "${name}" pass "${took}" ""
    else
        reason="exit code ${code}"
        [ "${took}" -ge $((TEST_TIMEOUT * 1000 - 500)) ] && reason="timed out after ${TEST_TIMEOUT}s"
        [ -s "${T}/reason" ] && reason=$(cat "${T}/reason")
        for log in "${T}"/*.log; do
            [ -f "${log}" ] || continue
            echo "--- $(basename "${log}") (last 40 lines)"
            tail -n 40 "${log}"
        done
        result "${name}" fail "${took}" "${reason}"
    fi

    timeout -s KILL 30 sh -c '. "$0/lib.sh"; cleanup' "${E2E_DIR}" < /dev/null ||
        echo "WARNING: cleanup after ${name} did not finish"
    mkdir -p "${SHARE}/logs/${name}"
    cp "${T}"/*.log "${T}/reason" "${SHARE}/logs/${name}/" 2>/dev/null
    rm -rf "${T}"
done < "${E2E_TMP}/tests"

# Written last: the host treats its absence as a crash or a hang.
echo 'done' > "${SHARE}/suite-done"
