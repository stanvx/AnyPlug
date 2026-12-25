# AnyPlug server and AnyPlug client, end to end.
# Each test_NAME runs in its own process; see run-suite.sh and lib.sh.
# shellcheck shell=sh

GAMEPAD_ID=1209:0001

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

# The kernel owns an unencrypted connection, so the device outlives the client.
# The next start of the client has to detach it.
test_client_killed_while_attached() {
    attach_hid
    check_hid_in 5
    kill -KILL "${CLIENT}"
    wait_until 5 gone "${CLIENT}"
    has_device vhci_hcd "${HID_ID}" || fail "the device is gone, so this tests nothing"
    client_connect 99-9
    wait_until 15 gone "${CLIENT}" || fail "usbip-client hangs on a busid that does not exist"
    wait_until 10 vhci_idle || fail "the device of the killed client is still attached"
    server_alive "after the client was killed"
    client_attach "${HID_ID}"
    check_hid_in 10
}

# The default address accepts IPv6 as well as IPv4 clients.
test_import_over_ipv6() {
    gadget_hid
    usbip-server --port "${PORT}" --allow-unpaired >> "${T}/server.log" 2>&1 &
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

# Without options the server only serves paired clients, and their traffic is
# encrypted: vhci_hcd gets one end of a socket pair instead of the connection.
test_paired_import() {
    gadget_hid
    SERVER_ACCESS="" server_start
    usbip-client list "${ADDR}:${PORT}" > "${T}/list.log" 2>&1 && fail "an unpaired client gets the device list"
    grep -q 'usbip-client pair' "${T}/list.log" || fail "an unpaired client is not told what to do"
    pair
    CLIENT_ACCESS=--encrypt client_attach "${HID_ID}"
    grep -q 'paired=true encrypted=true' "${T}/server.log" || fail "the import is not encrypted"
    check_hid_in 200
    check_hid_out 100
    check_hid_evdev
    client_detach "${HID_ID}"
    # The code was for one use.
    usbip-client pair "${ADDR}:${PORT}" "${CODE}" >> "${T}/client.log" 2>&1 && fail "a pairing code works twice"
    client_attach "${HID_ID}"
    check_hid_in 10

    # Revoking ends the session.
    _name=$(usbip-server clients 2>/dev/null | awk 'NR == 2 { print $2 }')
    usbip-server revoke "${_name}" || fail "cannot revoke ${_name}"
    wait_until 10 not has_device vhci_hcd "${HID_ID}" || fail "the device outlives the pairing"
    wait_until 20 gone "${CLIENT}" || fail "usbip-client keeps running after it was revoked"
    usbip-client list "${ADDR}:${PORT}" && fail "a revoked client gets the device list"
    server_alive "after revoking a client"
}

test_paired_mass_storage() {
    gadget_storage
    SERVER_ACCESS="" server_start
    pair
    client_attach "${STORAGE_ID}"
    check_storage
}

# Authenticated, but the kernel gets the connection itself.
test_paired_plaintext_import() {
    gadget_hid
    SERVER_ACCESS=--allow-plaintext server_start
    pair
    CLIENT_ACCESS=--plaintext client_attach "${HID_ID}"
    grep -q 'paired=true encrypted=false' "${T}/server.log" || fail "the import is not a paired one without encryption"
    check_hid_in 100
    check_hid_out 50
    client_detach "${HID_ID}"
}

# The device that the iOS app exports: no USB hardware on the server's side at
# all, and the input comes from a script.
test_virtual_gamepad() {
    mkfifo "${T}/script" || fail "mkfifo"
    # Keeps the pipe open, so that the script does not end.
    exec 3<> "${T}/script"
    SERVER_ACCESS="--virtual-gamepad ${T}/script" server_start
    pair
    client_connect 1-1
    wait_until 15 attached_or_exited "${GAMEPAD_ID}" || fail "the gamepad did not appear on vhci_hcd within 15s"
    _ev=$(need_node input "${GAMEPAD_ID}") || fail "no evdev node"
    grep -q "AnyPlug Gamepad" /proc/bus/input/devices || fail "the input device has another name"
    usbprobe gamepad "${T}/script" "${_ev}" 2>&1 | tee "${T}/gamepad.log"
    grep -q 'seen on evdev' "${T}/gamepad.log" || fail "input through ${_ev}: $(tail -n 1 "${T}/gamepad.log")"
    client_detach "${GAMEPAD_ID}"
    client_connect 1-1
    need_node input "${GAMEPAD_ID}" || fail "cannot import the gamepad again"
    server_alive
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
    client_detach "${HID_ID}"
    pair
    client_attach "${HID_ID}"
    _raw=$(need_node hidraw "${HID_ID}") || fail "no imported hidraw node"
    record_latency anyplug-encrypted "${_raw}" 300
}
