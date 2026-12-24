# Helpers for the end-to-end suites. Sourced by run-suite.sh, one process per
# test, under BusyBox sh. ${T} is a scratch directory owned by the test.
#
# "Original" is the gadget as it appears behind dummy_hcd. "Imported" is the
# copy that USB/IP attached through vhci_hcd. Tests must only ever read from
# device nodes that imported_* returned.
# shellcheck shell=sh

export NO_COLOR=1 HOME=/tmp/home RUST_BACKTRACE=1
# Keys and pairings, so that no test sees those of another one.
export ANYPLUG_STATE_DIR="${T}/state"
export RUST_LOG="${RUST_LOG:-info}"

ADDR=127.0.0.1
PORT=3240
GADGET=/config/usb_gadget/e2e
HID_ID=1d6b:0104
STORAGE_ID=0525:a4a5
ACM_ID=0525:a4a7
GAMEPAD_ID=1209:0001
STORAGE_IMG=/tmp/lun0.img

fail() {
    echo "FAIL: $*"
    echo "$*" > "${T}/reason"
    exit 1
}

# wait_until SECONDS COMMAND...  polls ten times a second
wait_until() {
    _tries=$(($1 * 10))
    shift
    while [ "${_tries}" -gt 0 ]; do
        "$@" && return 0
        sleep 0.1
        _tries=$((_tries - 1))
    done
    return 1
}

not() { ! "$@"; }
# Exited, or a zombie that this shell has not reaped yet.
gone() {
    case "$(sed 's/.*) //' "/proc/$1/stat" 2>/dev/null)" in "" | Z*) return 0 ;; esac
    return 1
}

# ---- Finding devices in sysfs ----------------------------------------------

# usb_device HCD VID:PID  prints the sysfs path of the matching device
usb_device() {
    for _d in /sys/bus/usb/devices/*; do
        [ -f "${_d}/idVendor" ] || continue
        _real=$(readlink -f "${_d}")
        case "${_real}" in */"$1".*) ;; *) continue ;; esac
        [ "$(cat "${_d}/idVendor" 2>/dev/null):$(cat "${_d}/idProduct" 2>/dev/null)" = "$2" ] || continue
        echo "${_real}"
        return 0
    done
    return 1
}
has_device() { usb_device "$1" "$2" > /dev/null; }
original_busid() { basename "$(usb_device dummy_hcd "$1")"; }

# imported_node CLASS VID:PID  prints /dev/NAME of a class device (hidraw,
# input, tty, block) that hangs off the imported USB device
imported_node() {
    _dev=$(usb_device vhci_hcd "$2") || return 1
    for _n in /sys/class/"$1"/*; do
        case "$(readlink -f "${_n}")" in "${_dev}"/*) ;; *) continue ;; esac
        _name=$(basename "${_n}")
        case "$1/${_name}" in
        input/event*) _node="/dev/input/${_name}" ;;
        input/* | block/*[0-9]) continue ;;
        *) _node="/dev/${_name}" ;;
        esac
        [ -e "${_node}" ] || continue
        echo "${_node}"
        return 0
    done
    return 1
}
have_node() { imported_node "$1" "$2" > /dev/null; }

need_node() { # CLASS VID:PID
    wait_until 15 have_node "$1" "$2" || fail "no imported $1 node for $2 appeared under vhci_hcd"
    imported_node "$1" "$2"
}

# All vhci ports are free (status 004 on high speed, 004 on super speed ports).
vhci_idle() {
    ! awk '$1 == "hs" || $1 == "ss" { if ($3 != "004") busy = 1 } END { exit !busy }' \
        /sys/devices/platform/vhci_hcd.0/status
}

# ---- Gadgets ---------------------------------------------------------------

gadget_begin() { # VID:PID PRODUCT
    mkdir -p "${GADGET}/strings/0x409" "${GADGET}/configs/c.1/strings/0x409" || fail "configfs gadget"
    echo "0x${1%:*}" > "${GADGET}/idVendor"
    echo "0x${1#*:}" > "${GADGET}/idProduct"
    echo 0x0200 > "${GADGET}/bcdUSB"
    echo AnyPlug > "${GADGET}/strings/0x409/manufacturer"
    echo "$2" > "${GADGET}/strings/0x409/product"
    echo E2E0001 > "${GADGET}/strings/0x409/serialnumber"
    echo e2e > "${GADGET}/configs/c.1/strings/0x409/configuration"
}

gadget_plug() { # VID:PID
    basename "$(ls -d /sys/class/udc/dummy_udc.0)" > "${GADGET}/UDC" || fail "binding the gadget to dummy_udc failed"
    wait_until 10 has_device dummy_hcd "$1" || fail "gadget $1 did not enumerate on dummy_hcd"
    # Let the original driver finish probing before a server takes the device.
    sleep 1
}
gadget_unplug() { echo "" > "${GADGET}/UDC"; }

gadget_hid() {
    gadget_begin "${HID_ID}" "E2E Keyboard"
    _f="${GADGET}/functions/hid.usb0"
    mkdir -p "${_f}" || fail "no HID gadget function"
    echo 1 > "${_f}/protocol"
    echo 1 > "${_f}/subclass"
    echo 8 > "${_f}/report_length"
    # Boot keyboard: 8 byte input report, 1 byte output report (LEDs).
    {
        printf '\005\001\011\006\241\001' # keyboard
        printf '\005\007\031\340\051\347\025\000\045\001\165\001\225\010\201\002' # eight modifier bits
        printf '\225\001\165\010\201\003' # reserved byte
        printf '\225\005\165\001\005\010\031\001\051\005\221\002\225\001' # five LEDs (output)
        printf '\165\003\221\003' # LED padding
        printf '\225\006\165\010\025\000\045\145\005\007\031\000\051\145' # six key codes
        printf '\201\000\300' # end
    } > "${T}/report_desc"
    cat "${T}/report_desc" > "${_f}/report_desc" || fail "report descriptor rejected"
    ln -s "${_f}" "${GADGET}/configs/c.1/"
    gadget_plug "${HID_ID}"
    [ -e /dev/hidg0 ] || fail "/dev/hidg0 missing"
}

gadget_storage() {
    dd if=/dev/zero of="${STORAGE_IMG}" bs=1M count=16 2>/dev/null
    gadget_begin "${STORAGE_ID}" "E2E Disk"
    _f="${GADGET}/functions/mass_storage.usb0"
    mkdir -p "${_f}" || fail "no mass storage gadget function"
    echo 1 > "${_f}/lun.0/removable"
    echo "${STORAGE_IMG}" > "${_f}/lun.0/file" || fail "backing file rejected"
    ln -s "${_f}" "${GADGET}/configs/c.1/"
    gadget_plug "${STORAGE_ID}"
}

gadget_acm() {
    gadget_begin "${ACM_ID}" "E2E Serial"
    _f="${GADGET}/functions/acm.usb0"
    mkdir -p "${_f}" || fail "no ACM gadget function"
    ln -s "${_f}" "${GADGET}/configs/c.1/"
    gadget_plug "${ACM_ID}"
    [ -e /dev/ttyGS0 ] || fail "/dev/ttyGS0 missing"
}

gadget_remove() {
    [ -d "${GADGET}" ] || return 0
    echo "" > "${GADGET}/UDC" 2>/dev/null
    rm -f "${GADGET}"/configs/c.1/*.usb0
    rmdir "${GADGET}"/configs/c.1/strings/0x409 "${GADGET}"/configs/c.1 \
        "${GADGET}"/functions/*.usb0 "${GADGET}"/strings/0x409 "${GADGET}"
}

# ---- AnyPlug server and client ----------------------------------------------

listening() { grep -q ":$(printf %04X "${PORT}") 0*:0000 0A" /proc/net/tcp; }

# Serves everybody, unless SERVER_ACCESS is set to something else.
server_start() {
    # shellcheck disable=SC2086 # may be empty or several options
    usbip-server --bind "${ADDR}" --port "${PORT}" ${SERVER_ACCESS---allow-unpaired} >> "${T}/server.log" 2>&1 &
    SERVER=$!
    wait_until 10 listening || fail "usbip-server is not listening on ${ADDR}:${PORT}"
    gone "${SERVER}" && fail "usbip-server exited at startup"
    return 0
}
server_alive() { ! gone "${SERVER}" || fail "usbip-server died: ${1:-unexpectedly}"; }

# server_lists VID:PID BUSID  the device is on one line of the client's listing
server_lists() {
    timeout 10 usbip-client list "${ADDR}:${PORT}" > "${T}/list.log" 2>&1 || return 1
    grep -i "$1" "${T}/list.log" | grep -qw -- "$2"
}

pair() { # pair the client with the running server, both through the command line
    usbip-server pair > "${T}/pair.log" 2>&1 &
    _pair=$!
    wait_until 10 grep -q '^Pairing code: ' "${T}/pair.log" || fail "usbip-server pair shows no code"
    grep -q 'no running server' "${T}/pair.log" && fail "usbip-server pair does not notice the running server"
    CODE=$(sed -n 's/^Pairing code: //p' "${T}/pair.log")
    usbip-client pair "${ADDR}:${PORT}" "${CODE}" >> "${T}/client.log" 2>&1 || fail "pairing: $(tail -n 1 "${T}/client.log")"
    wait_until 10 gone "${_pair}" || fail "usbip-server pair does not notice the client"
    wait "${_pair}" || fail "usbip-server pair reports a failure: $(tail -n 1 "${T}/pair.log")"
}

client_connect() { # BUSID
    # shellcheck disable=SC2086 # may be empty or several options
    usbip-client connect "${ADDR}:${PORT}" "$1" --no-reconnect ${CLIENT_ACCESS-} >> "${T}/client.log" 2>&1 &
    CLIENT=$!
}

attached_or_exited() { has_device vhci_hcd "$1" || gone "${CLIENT}"; }

client_attach() { # VID:PID  import through AnyPlug's client, wait for vhci
    BUSID=$(original_busid "$1")
    [ -n "${BUSID}" ] || fail "the original $1 has no busid"
    client_connect "${BUSID}"
    wait_until 15 attached_or_exited "$1" || fail "imported $1 did not appear on vhci_hcd within 15s"
    gone "${CLIENT}" && fail "usbip-client exited instead of attaching: $(tail -n 1 "${T}/client.log")"
    return 0
}

client_detach() { # VID:PID  SIGTERM must detach and exit
    kill -TERM "${CLIENT}"
    wait_until 10 gone "${CLIENT}" || fail "usbip-client ignored SIGTERM for 10s"
    wait_until 10 not has_device vhci_hcd "$1" || fail "imported $1 is still on vhci_hcd after SIGTERM"
    wait_until 5 vhci_idle || fail "a vhci port is still in use after SIGTERM"
}

# ---- Reference server and client (tools/usb/usbip) ---------------------------

stock_server_start() { # VID:PID
    usbip bind -b "$(original_busid "$1")" >> "${T}/usbipd.log" 2>&1 || fail "usbip bind failed"
    usbipd -4 --tcp-port "${PORT}" >> "${T}/usbipd.log" 2>&1 &
    SERVER=$!
    wait_until 10 listening || fail "usbipd is not listening"
}

stock_attach() { # VID:PID
    _busid=$(original_busid "$1")
    timeout 20 usbip --tcp-port "${PORT}" attach -r "${ADDR}" -b "${_busid}" >> "${T}/usbip.log" 2>&1 ||
        fail "usbip attach: $(tail -n 2 "${T}/usbip.log")"
    wait_until 15 has_device vhci_hcd "$1" || fail "the device attached by usbip did not enumerate on vhci_hcd"
}

stock_detach() { # VID:PID
    usbip port >> "${T}/usbip.log" 2>&1
    _port=$(awk '$3 != "004" && ($1 == "hs" || $1 == "ss") { print $2 + 0; exit }' /sys/devices/platform/vhci_hcd.0/status)
    usbip detach -p "${_port}" >> "${T}/usbip.log" 2>&1 || fail "usbip detach -p ${_port} failed"
    wait_until 10 not has_device vhci_hcd "$1" || fail "still attached after usbip detach"
}

# ---- Proof that data flows through the imported device ----------------------

check_hid_in() { # COUNT
    _raw=$(need_node hidraw "${HID_ID}") || fail "no imported hidraw node"
    usbprobe hid-in /dev/hidg0 "${_raw}" "$1" 2>&1 | tee "${T}/hid-in.log"
    grep -q 'all bytes match' "${T}/hid-in.log" || fail "HID input through ${_raw}: $(tail -n 3 "${T}/hid-in.log")"
}

check_hid_out() { # COUNT
    _raw=$(need_node hidraw "${HID_ID}") || fail "no imported hidraw node"
    usbprobe hid-out /dev/hidg0 "${_raw}" "$1" 2>&1 | tee "${T}/hid-out.log"
    grep -q 'all bytes match' "${T}/hid-out.log" || fail "HID output through ${_raw}: $(tail -n 3 "${T}/hid-out.log")"
}

check_hid_evdev() {
    _ev=$(need_node input "${HID_ID}") || fail "no imported evdev node"
    usbprobe hid-key /dev/hidg0 "${_ev}" 2>&1 | tee "${T}/hid-key.log"
    grep -q 'seen on evdev' "${T}/hid-key.log" || fail "key press through ${_ev}: $(tail -n 3 "${T}/hid-key.log")"
}

drop_caches() {
    sync
    echo 3 > /proc/sys/vm/drop_caches
}

same() { [ "$(sha256sum < "$1")" = "$(sha256sum < "$2")" ]; }

check_storage() { # raw pattern both ways, then a mounted file system
    _disk=$(need_node block "${STORAGE_ID}") || fail "no imported block device"
    _size=$(($(cat "/sys/class/block/${_disk##*/}/size") * 512))
    [ "${_size}" = 16777216 ] || fail "${_disk} reports ${_size} bytes, expected 16777216"

    head -c 4194304 /dev/urandom > /tmp/pattern
    dd if=/tmp/pattern of="${_disk}" bs=64k seek=128 conv=fsync,notrunc 2>> "${T}/dd.log" || fail "write to ${_disk} failed"
    dd if="${STORAGE_IMG}" of=/tmp/backing bs=64k skip=128 count=64 2>> "${T}/dd.log"
    same /tmp/pattern /tmp/backing || fail "the pattern written to ${_disk} is not in the backing file"

    # Change the backing file behind the imported disk, so that the read below
    # cannot be served from a cache on the importing side.
    head -c 4194304 /dev/urandom > /tmp/pattern2
    dd if=/tmp/pattern2 of="${STORAGE_IMG}" bs=64k seek=128 conv=notrunc 2>> "${T}/dd.log"
    drop_caches
    dd if="${_disk}" of=/tmp/readback bs=64k skip=128 count=64 2>> "${T}/dd.log" || fail "read from ${_disk} failed"
    same /tmp/pattern2 /tmp/readback || fail "data read from ${_disk} differs from the backing file"

    dd if="${E2E_DIR}/ext2.img" of="${_disk}" bs=64k conv=fsync,notrunc 2>> "${T}/dd.log" || fail "writing the file system failed"
    mkdir -p /tmp/mnt
    mount -t ext2 "${_disk}" /tmp/mnt || fail "cannot mount ${_disk}"
    head -c 700000 /tmp/pattern > /tmp/file
    cp /tmp/file /tmp/mnt/file || fail "writing a file on ${_disk} failed"
    umount /tmp/mnt || fail "umount ${_disk}"
    drop_caches
    mount -t ext2 -o ro "${_disk}" /tmp/mnt || fail "cannot remount ${_disk}"
    same /tmp/file /tmp/mnt/file || fail "the file read back from ${_disk} differs"
    umount /tmp/mnt || fail "umount ${_disk}"
    echo "storage: raw pattern and ext2 file verified through ${_disk}"
}

check_acm() { # BYTES in each direction
    _tty=$(need_node tty "${ACM_ID}") || fail "no imported tty node"
    usbprobe tty "${_tty}" /dev/ttyGS0 "$1" 2>&1 | tee "${T}/tty-out.log"
    grep -q 'all match' "${T}/tty-out.log" || fail "serial host to gadget: $(tail -n 1 "${T}/tty-out.log")"
    usbprobe tty /dev/ttyGS0 "${_tty}" "$1" 2>&1 | tee "${T}/tty-in.log"
    grep -q 'all match' "${T}/tty-in.log" || fail "serial gadget to host: $(tail -n 1 "${T}/tty-in.log")"
}

original_hidraw() { # the device node of the gadget without USB/IP
    for _n in /sys/class/hidraw/*; do
        case "$(readlink -f "${_n}")" in */dummy_hcd.*) echo "/dev/$(basename "${_n}")" && return 0 ;; esac
    done
    fail "no hidraw node on the original device"
}

record_latency() { # LABEL HIDRAW COUNT
    usbprobe latency /dev/hidg0 "$2" "$3" "$1" > "${T}/latency.out" 2> "${T}/latency.log" ||
        fail "latency run $1: $(tail -n 3 "${T}/latency.log")"
    sed 's/^/LATENCY /' "${T}/latency.out"
    cat "${T}/latency.out" >> "${SHARE}/latency.jsonl"
}

# ---- Between tests ---------------------------------------------------------

cleanup() {
    umount /tmp/mnt 2>/dev/null
    killall -q -TERM usbip-client usbprobe
    sleep 0.5
    killall -q -KILL usbip-client usbprobe
    awk '($1 == "hs" || $1 == "ss") && $3 != "004" { print $2 + 0 }' /sys/devices/platform/vhci_hcd.0/status |
        while read -r _p; do echo "${_p}" > /sys/devices/platform/vhci_hcd.0/detach; done
    killall -q -TERM usbip-server usbipd
    sleep 0.5
    killall -q -KILL usbip-server usbipd
    for _d in /sys/bus/usb/drivers/usbip-host/*-*; do
        [ -e "${_d}" ] && usbip unbind -b "$(basename "${_d}")"
    done
    gadget_remove
    rm -f "${STORAGE_IMG}" /tmp/pattern /tmp/pattern2 /tmp/backing /tmp/readback /tmp/file
    wait_until 10 vhci_idle
}
