# Latency comparison for docs/PERFORMANCE.md: ci/boot-qemu.sh bench
#
# Each round measures the device without USB/IP, the reference implementation
# and every usbip-server* in the image (see BENCH_SERVERS in
# ci/build-initramfs.sh), all with the reference client, in one boot.
# shellcheck shell=sh

SAMPLES=300

bench_server() { # LABEL BINARY [OPTIONS]
    _label="$1"
    shift
    "$@" --bind "${ADDR}" --port "${PORT}" --no-confirm >> "${T}/server.log" 2>&1 &
    SERVER=$!
    wait_until 10 listening || fail "$1 is not listening"
    stock_attach "${HID_ID}"
    record_latency "${_label}" "$(need_node hidraw "${HID_ID}")" "${SAMPLES}"
    stock_detach "${HID_ID}"
    kill -TERM "${SERVER}"
    wait_until 10 gone "${SERVER}" || fail "$1 ignored SIGTERM"
    sleep 1
}

round() {
    gadget_hid
    record_latency direct "$(original_hidraw)" "${SAMPLES}"
    for _bin in /bin/usbip-server*; do
        bench_server "$(basename "${_bin}")" "${_bin}"
    done
    stock_server_start "${HID_ID}"
    stock_attach "${HID_ID}"
    record_latency reference "$(need_node hidraw "${HID_ID}")" "${SAMPLES}"
    stock_detach "${HID_ID}"
}

test_round_1() { round; }
test_round_2() { round; }
test_round_3() { round; }
test_round_4() { round; }
