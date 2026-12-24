# AnyPlug server and AnyPlug client, end to end.
# Each test_NAME runs in its own process; see run-suite.sh and lib.sh.
# shellcheck shell=sh

attach_hid() {
    gadget_hid
    server_start
    client_attach "${HID_ID}"
}

test_list_devices() {
    for _kind in hid storage acm; do
        case "${_kind}" in
        hid) gadget_hid; _id="${HID_ID}" ;;
        storage) gadget_storage; _id="${STORAGE_ID}" ;;
        acm) gadget_acm; _id="${ACM_ID}" ;;
        esac
        _busid=$(original_busid "${_id}")
        server_start
        server_lists "${_id}" "${_busid}" || fail "${_kind}: ${_id} at ${_busid} not listed: $(cat "${T}/list.log")"
        cat "${T}/list.log"
        kill -TERM "${SERVER}"
        wait_until 10 gone "${SERVER}" || fail "usbip-server ignored SIGTERM"
        gadget_remove
    done
}

test_connect_unknown_busid() {
    gadget_hid
    server_start
    client_connect 99-9
    wait_until 15 gone "${CLIENT}" || fail "usbip-client hangs on a busid that does not exist"
    wait "${CLIENT}" && fail "usbip-client reports success for a busid that does not exist"
    vhci_idle || fail "a vhci port was used for a busid that does not exist"
    server_alive "after a request for an unknown busid"
}

test_hid_input() {
    attach_hid
    check_hid_in 200
    check_hid_evdev
}

test_hid_output() {
    attach_hid
    check_hid_out 100
}

test_mass_storage() {
    gadget_storage
    server_start
    client_attach "${STORAGE_ID}"
    check_storage
}

test_cdc_acm() {
    gadget_acm
    server_start
    client_attach "${ACM_ID}"
    check_acm 65536
}

test_detach_and_reimport() {
    attach_hid
    check_hid_in 10
    for _round in 1 2 3; do
        client_detach "${HID_ID}"
        server_alive "after detach ${_round}"
        has_device dummy_hcd "${HID_ID}" || fail "the original device vanished after detach ${_round}"
        client_attach "${HID_ID}"
        check_hid_in 10
        check_hid_out 10
    done
    client_detach "${HID_ID}"
}

# With --no-reconnect, losing the server ends the client: it says so, exits
# with an error, and leaves no dead device behind.
test_server_killed_while_attached() {
    attach_hid
    check_hid_in 5
    wc -l < "${T}/client.log" > "${T}/lines"
    kill -KILL "${SERVER}"
    wait_until 20 not has_device vhci_hcd "${HID_ID}" || fail "the imported device outlives its server by 20s"
    wait_until 20 gone "${CLIENT}" || fail "usbip-client --no-reconnect keeps running without a server"
    wait "${CLIENT}" && fail "usbip-client exits 0 although the server was killed"
    tail -n "+$(($(cat "${T}/lines") + 1))" "${T}/client.log" |
        grep -iE 'disconnect|connection|closed|lost|reset|detached|error' ||
        fail "usbip-client does not report the lost server"
    wait_until 5 vhci_idle || fail "a vhci port is still in use after the server died"
}

# The default address accepts IPv6 as well as IPv4 clients.
test_import_over_ipv6() {
    gadget_hid
    usbip-server --port "${PORT}" --no-confirm >> "${T}/server.log" 2>&1 &
    SERVER=$!
    wait_until 10 grep -q ":$(printf %04X "${PORT}") 0*:0000 0A" /proc/net/tcp6 || fail "not listening on IPv6"
    server_lists "${HID_ID}" "$(original_busid "${HID_ID}")" || fail "not reachable over IPv4: $(cat "${T}/list.log")"
    ADDR="[::1]"
    client_attach "${HID_ID}"
    check_hid_in 10
    check_hid_out 10
    client_detach "${HID_ID}"
}

# Pulling the physical device must end the import and leave the server usable.
test_gadget_unplugged_while_attached() {
    attach_hid
    check_hid_in 5
    gadget_unplug
    wait_until 20 not has_device vhci_hcd "${HID_ID}" || fail "the imported device outlives the physical one by 20s"
    wait_until 20 gone "${CLIENT}" || fail "usbip-client --no-reconnect keeps running after the unplug"
    server_alive "when the device was unplugged"
    server_lists "${HID_ID}" "${BUSID}" && fail "the server still lists the unplugged device"
    wait_until 5 vhci_idle || fail "a vhci port is still in use after the unplug"

    gadget_plug "${HID_ID}"
    _busid=$(original_busid "${HID_ID}")
    wait_until 10 server_lists "${HID_ID}" "${_busid}" || fail "the replugged device is not listed"
    client_attach "${HID_ID}"
    check_hid_in 10
}

# Reported, not gated. "direct" is the same gadget without USB/IP, so the
# difference to "anyplug" is what AnyPlug costs.
test_hid_latency() {
    gadget_hid
    record_latency direct "$(original_hidraw)" 300
    server_start
    client_attach "${HID_ID}"
    _raw=$(need_node hidraw "${HID_ID}") || fail "no imported hidraw node"
    record_latency anyplug "${_raw}" 300
}
