# Interoperability with the reference implementation from the kernel tree
# (tools/usb/usbip): its client against our server, our client against its
# daemon. The control tests use the reference on both sides; if they fail, the
# VM is at fault and not AnyPlug.
# shellcheck shell=sh

# ---- Control: reference on both sides ----------------------------------------

test_control_stock_to_stock() {
    gadget_hid
    stock_server_start "${HID_ID}"
    stock_attach "${HID_ID}"
    check_hid_in 50
    check_hid_out 50
    stock_detach "${HID_ID}"
}

# ---- Reference client, AnyPlug server ----------------------------------------

test_stock_client_lists_our_server() {
    gadget_hid
    server_start
    timeout 20 usbip --tcp-port "${PORT}" list -r "${ADDR}" > "${T}/usbip.log" 2>&1 || fail "usbip list failed"
    cat "${T}/usbip.log"
    grep -q "$(original_busid "${HID_ID}"): .*(${HID_ID})" "${T}/usbip.log" || fail "usbip list does not show ${HID_ID}"
    # Interface 0: HID, boot subclass, keyboard.
    grep -q '(03/01/01)' "${T}/usbip.log" || fail "usbip list does not show the HID interface"
}

test_stock_client_our_server_hid() {
    gadget_hid
    server_start
    stock_attach "${HID_ID}"
    check_hid_in 50
    check_hid_out 50
    stock_detach "${HID_ID}"
    server_alive "after usbip detach"
    stock_attach "${HID_ID}"
    check_hid_in 10
}

# Refused with a reply it understands, not with a hang or a broken connection.
test_stock_client_is_refused_by_default() {
    gadget_hid
    SERVER_ACCESS="" server_start
    timeout 20 usbip --tcp-port "${PORT}" list -r "${ADDR}" > "${T}/usbip.log" 2>&1
    [ $? -ne 124 ] || fail "usbip list hangs"
    grep -q "${HID_ID}" "${T}/usbip.log" && fail "usbip list shows the device"
    timeout 20 usbip --tcp-port "${PORT}" attach -r "${ADDR}" -b "$(original_busid "${HID_ID}")" >> "${T}/usbip.log" 2>&1
    _code=$?
    cat "${T}/usbip.log"
    [ "${_code}" -ne 0 ] && [ "${_code}" -ne 124 ] || fail "usbip attach: exit code ${_code}"
    vhci_idle || fail "usbip attach got the device"
    server_alive "after refusing usbip"
}

test_stock_client_our_server_storage() {
    gadget_storage
    server_start
    stock_attach "${STORAGE_ID}"
    check_storage
}

test_stock_client_our_server_acm() {
    gadget_acm
    server_start
    stock_attach "${ACM_ID}"
    check_acm 65536
}

# ---- AnyPlug client, reference server ----------------------------------------

test_our_client_lists_stock_server() {
    gadget_hid
    stock_server_start "${HID_ID}"
    server_lists "${HID_ID}" "$(original_busid "${HID_ID}")" || fail "not listed: $(cat "${T}/list.log")"
    cat "${T}/list.log"
}

test_our_client_stock_server_hid() {
    gadget_hid
    stock_server_start "${HID_ID}"
    client_attach "${HID_ID}"
    check_hid_in 50
    check_hid_out 50
    client_detach "${HID_ID}"
    client_attach "${HID_ID}"
    check_hid_in 10
}

test_our_client_stock_server_storage() {
    gadget_storage
    stock_server_start "${STORAGE_ID}"
    client_attach "${STORAGE_ID}"
    check_storage
}

test_our_client_stock_server_acm() {
    gadget_acm
    stock_server_start "${ACM_ID}"
    client_attach "${ACM_ID}"
    check_acm 65536
}

# ---- Latency ------------------------------------------------------------------

# Same device, same client, two servers, taking turns. The host compares the
# medians; see LATENCY_LIMIT in verify_results.py.
test_latency_against_reference() {
    gadget_hid
    for _ in 1 2; do
        stock_server_start "${HID_ID}"
        stock_attach "${HID_ID}"
        record_latency reference "$(need_node hidraw "${HID_ID}")" 300
        stock_detach "${HID_ID}"
        kill -TERM "${SERVER}"
        wait_until 10 gone "${SERVER}" || fail "usbipd ignored SIGTERM"
        usbip unbind -b "$(original_busid "${HID_ID}")" >> "${T}/usbipd.log" 2>&1 || fail "usbip unbind failed"

        server_start
        stock_attach "${HID_ID}"
        record_latency anyplug "$(need_node hidraw "${HID_ID}")" 300
        stock_detach "${HID_ID}"
        kill -TERM "${SERVER}"
        wait_until 10 gone "${SERVER}" || fail "usbip-server ignored SIGTERM"
    done
}
