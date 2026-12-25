#!/bin/sh
# Installs AnyPlug on Linux (x86_64, arm64, armv7) and the server on macOS.
#
#   install.sh server      share the USB devices of this computer
#   install.sh client      use devices of other computers (Linux only)
#   install.sh both
#   install.sh uninstall   remove programs and services, keep keys and settings
#
# Options:
#   --allow VID:PID        share only this device (repeatable), such as 046d:c261
#   --tailscale            share only within the tailnet
#   --no-service           install the programs only, start nothing at boot
#   --version TAG          a certain release, such as v0.6.0; default: the latest
#   --from DIR             use programs from DIR, such as target/release, instead
#                          of a download
#   --purge                with uninstall: also remove keys and settings
#
# Run it again to update. Keys, paired computers and settings are kept. Options
# that differ from the installed ones are refused instead of replacing them.
#
# Works with Raspberry Pi OS and RetroPie, and with Lakka and LibreELEC, whose
# system is read-only: there everything goes to /storage.
#
# Downloads are checked against the SHA256SUMS of the release. That detects
# damaged files, not a forged release.
set -eu

RELEASES="${ANYPLUG_RELEASES_URL:-https://github.com/stanvx/AnyPlug/releases}"
LAUNCHD_LABEL=io.github.stanvx.anyplug.server

say() { printf '%s\n' "$*"; }
die() { printf 'Error: %s\n' "$*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

usage() {
    cat <<'USAGE'
Usage: install.sh server|client|both [--allow VID:PID]... [--tailscale]
                  [--no-service] [--version TAG] [--from DIR]
       install.sh uninstall [--purge]
USAGE
}

# --- What to do ---------------------------------------------------------------

action='' allow='' tailscale=no service=yes version=latest from='' purge=no
parse_arguments() {
    while [ $# -gt 0 ]; do
        case "$1" in
        --allow | --version | --from) [ $# -ge 2 ] || die "$1 needs a value" ;;
        esac
        case "$1" in
        server | client | both | uninstall)
            [ -z "$action" ] || die "choose one of server, client, both and uninstall"
            action=$1
            ;;
        --allow)
            printf '%s\n' "$2" | grep -Eqi '^[0-9a-f]{4}:[0-9a-f]{4}$' ||
                die "--allow needs VID:PID, such as 046d:c261, not \"$2\""
            allow="$allow $2"
            shift
            ;;
        --tailscale) tailscale=yes ;;
        --no-service) service=no ;;
        --version) version=$2 && shift ;;
        --from) from=$2 && shift ;;
        --purge) purge=yes ;;
        -h | --help) usage && exit 0 ;;
        *) usage >&2 && die "unknown argument: $1" ;;
        esac
        shift
    done
    [ -n "$action" ] || { usage >&2; exit 2; }
    case "$version" in
    latest | v*) ;;
    *) version=v$version ;;
    esac
}

# --- Where to put it ----------------------------------------------------------

detect_system() {
    bin=/usr/local/bin
    # macOS only: owned by root, as are all folders above it.
    programs_dir=/Library/PrivilegedHelperTools
    units=/etc/systemd/system
    state=/var/lib/anyplug
    options_file=/etc/anyplug/server.env
    client_config=/etc/usbip-client/config.toml
    sudo='sudo '
    case "$(uname -s)" in
    Linux) system=linux ;;
    Darwin)
        system=macos
        state='/Library/Application Support/AnyPlug'
        ;;
    *) die "this script supports Linux and macOS. For Windows see docs/SETUP.md" ;;
    esac
    if [ -d /storage/.config ] && grep -Eqi 'libreelec|lakka' /etc/os-release 2>/dev/null; then
        system=libreelec
        bin=/storage/anyplug
        units=/storage/.config/system.d
        state=/storage/.config/anyplug
        options_file=/storage/.config/anyplug-server.env
        client_config=/storage/.config/usbip-client.toml
        sudo=''
    fi
}

# The part of the names of release files that ci/package-release.sh calls SUFFIX.
release_suffix() {
    [ "$system" != macos ] || { echo universal-macos; return; }
    case "$(uname -m)" in
    x86_64 | amd64) echo x86_64-linux ;;
    aarch64 | arm64) echo aarch64-linux ;;
    armv7* | armv8l) echo armv7-linux-gnueabihf ;;
    armv6*) die "there is no build for ARMv6 (Raspberry Pi 1, Zero and Zero W). A Raspberry Pi 2 or newer or a Zero 2 W works" ;;
    *) die "there is no build for $(uname -m), only for x86_64, arm64 and armv7. docs/BUILDING.md explains how to build it" ;;
    esac
}

uses_systemd() { [ "$system" != macos ] && [ -d /run/systemd/system ] && has systemctl; }

# --- Programs -----------------------------------------------------------------

download() { # URL FILE
    if has curl; then
        curl -fsSL --retry 2 -o "$2" "$1"
    elif has wget; then
        wget -q -O "$2" "$1"
    else
        die "curl or wget is needed"
    fi
}

sha256() {
    if has sha256sum; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d ' ' -f 1
}

# Puts the program and its service file into $work/NAME.
fetch() { # NAME
    mkdir -p "$work/$1"
    if [ -n "$from" ]; then
        [ -f "$from/$1" ] || die "there is no $1 in $from"
        cp "$from/$1" "$work/$1/"
        copy_service_files "$1"
        return
    fi
    suffix=$(release_suffix)
    file=$1-$suffix.tar.gz
    if [ "$version" = latest ]; then url=$RELEASES/latest/download; else url=$RELEASES/download/$version; fi
    if [ ! -f "$work/SHA256SUMS" ]; then
        download "$url/SHA256SUMS" "$work/SHA256SUMS" ||
            die "could not download $url/SHA256SUMS. Check the connection and the version. Releases up to v0.5.1 cannot be installed with this script; build from source and use --from"
    fi
    expected=$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$work/SHA256SUMS")
    [ -n "$expected" ] || die "this release has no $file"
    say "Downloading $file"
    download "$url/$file" "$work/$file" || die "could not download $url/$file"
    [ "$(sha256 "$work/$file")" = "$expected" ] ||
        die "$file is damaged: its checksum is not the one in SHA256SUMS. Nothing was installed"
    tar -xzf "$work/$file" -C "$work/$1"
    [ -f "$work/$1/$1" ] || die "$file does not contain $1"
}

# With --from the service files come from the source tree around this script.
copy_service_files() { # NAME
    here=$(cd "$(dirname "$0")" && pwd)
    for file in "$here/systemd/$1.service" "$here/../macos/$LAUNCHD_LABEL.plist"; do
        [ ! -f "$file" ] || cp "$file" "$work/$1/"
    done
}

# Before anything changes: do the programs run here, and is all there?
check() { # NAME
    chmod 755 "$work/$1/$1"
    "$work/$1/$1" --help >/dev/null || die "$1 does not run on this computer ($(uname -m)). Nothing was changed"
    [ "$service" = yes ] || return 0
    if [ "$system" = macos ]; then file=$LAUNCHD_LABEL.plist; else file=$1.service; fi
    [ -f "$work/$1/$file" ] || die "$file is missing from the download. Nothing was changed"
}

# Replacing the options could drop an --allow, and so share every device.
check_options() {
    wanted=$(server_options)
    [ -n "$wanted" ] || return 0
    if [ "$system" = macos ]; then
        file=/Library/LaunchDaemons/$LAUNCHD_LABEL.plist
        [ -f "$file" ] || return 0
        current=$(sed -n "s|.*<string>$programs_dir/usbip-server</string>||p" "$file" |
            sed -e 's|</string><string>| |g' -e 's|<[^>]*>||g')
    else
        file=$options_file
        [ -f "$file" ] || return 0
        current=$(sed -n 's/^ANYPLUG_SERVER_OPTIONS=//p' "$file" | tail -n 1 | tr -d "\"'")
    fi
    if [ -n "$current" ] && [ "$current" != "$wanted" ]; then
        die "the server is already set up with other options: $current
Change them in $file, or delete it and run this again. Nothing was changed"
    fi
}

server_options() {
    options=''
    [ "$tailscale" = no ] || options=' --tailscale'
    for id in $allow; do options="$options --allow $id"; done
    printf '%s' "${options# }"
}

install_program() { # NAME
    if [ "$system" = macos ]; then
        # The service runs as root, and Homebrew gives /usr/local/bin to a user,
        # who could replace the program there.
        mkdir -p "$programs_dir" "$bin"
        cp "$work/$1/$1" "$programs_dir/$1.new"
        chown root:wheel "$programs_dir/$1.new"
        chmod 755 "$programs_dir/$1.new"
        mv "$programs_dir/$1.new" "$programs_dir/$1"
        ln -sf "$programs_dir/$1" "$bin/$1"
        say "Installed $programs_dir/$1"
        return
    fi
    mkdir -p "$bin"
    # Replaced as a whole, since the old one may be running.
    cp "$work/$1/$1" "$bin/$1.new"
    chmod 755 "$bin/$1.new"
    if [ "$system" = libreelec ]; then
        # /var is lost at every restart there, so the keys are elsewhere, and
        # commands typed by hand have to find them too.
        mv "$bin/$1.new" "$bin/$1.bin"
        printf '#!/bin/sh\nexport ANYPLUG_STATE_DIR=%s\nexec %s/%s.bin "$@"\n' "$state" "$bin" "$1" >"$bin/$1"
        chmod 755 "$bin/$1"
    else
        mv "$bin/$1.new" "$bin/$1"
    fi
    say "Installed $bin/$1"
}

# --- Settings and services ----------------------------------------------------

write_server_options() {
    options=$(server_options)
    if [ -f "$options_file" ] && [ -z "$options" ]; then return; fi
    mkdir -p "$(dirname "$options_file")"
    cat >"$options_file" <<EOF
# Options for the usbip-server service; "usbip-server --help" lists them.
# Example: ANYPLUG_SERVER_OPTIONS="--allow 046d:c261 --tailscale"
# Afterwards: ${sudo}systemctl restart usbip-server
ANYPLUG_SERVER_OPTIONS="$options"
EOF
}

write_client_config() {
    [ ! -f "$client_config" ] || return 0
    mkdir -p "$(dirname "$client_config")"
    cat >"$client_config" <<EOF
# Devices that the usbip-client service keeps connected. Pair first:
#   ${sudo}usbip-client pair SERVER
# "usbip-client list SERVER" shows the bus IDs.
# Afterwards: ${sudo}systemctl restart usbip-client
#
#[[connections]]
#server = "192.168.1.20"
#busid = "1-2"
EOF
}

install_systemd_service() { # NAME
    unit=$work/$1/$1.service
    mkdir -p "$units"
    if [ "$system" = libreelec ]; then
        (umask 077 && mkdir -p "$state")
        sed -e "s|/usr/local/bin/usbip-client daemon|$bin/usbip-client daemon --config $client_config|" \
            -e "s|/usr/local/bin/|$bin/|" -e "s|/etc/anyplug/server.env|$options_file|" \
            -e "s|=/var/lib/anyplug|=$state|" -e '/^StateDirectory/d' \
            -e "s|^ProtectSystem=strict|&\nReadWritePaths=$state|" "$unit" >"$units/$1.service"
    else
        cp "$unit" "$units/$1.service"
    fi
    chmod 644 "$units/$1.service"
    systemctl daemon-reload
    systemctl enable "$1.service" >/dev/null 2>&1 || die "could not enable $1.service"
    systemctl restart "$1.service" || true
    sleep 2
    if systemctl is-active --quiet "$1.service"; then
        say "Started the service $1, now and at every start"
    else
        failed="$failed $1"
    fi
}

install_launchd_service() {
    target=/Library/LaunchDaemons/$LAUNCHD_LABEL.plist
    options=''
    [ "$tailscale" = no ] || options='<string>--tailscale</string>'
    for id in $allow; do options="$options<string>--allow</string><string>$id</string>"; done
    # Without options, keep those of the installed one.
    if [ ! -f "$target" ] || [ -n "$options" ]; then
        sed "s|<string>$programs_dir/usbip-server</string>|&$options|" \
            "$work/usbip-server/$LAUNCHD_LABEL.plist" >"$target"
    fi
    chown root:wheel "$target"
    chmod 644 "$target"
    launchctl bootout "system/$LAUNCHD_LABEL" 2>/dev/null || true
    # The old process may need a moment to end.
    launchctl bootstrap system "$target" 2>/dev/null || { sleep 5 && launchctl bootstrap system "$target"; } ||
        die "launchd did not accept $target"
    say "Started the service $LAUNCHD_LABEL, now and at every start"
}

prepare_vhci() {
    if [ "$system" = linux ]; then
        mkdir -p /etc/modules-load.d
        echo vhci-hcd >/etc/modules-load.d/anyplug.conf
    fi
    if ! modprobe vhci-hcd 2>/dev/null && [ ! -d /sys/devices/platform/vhci_hcd.0 ]; then
        vhci_missing=yes
    fi
}

# --- Main actions -------------------------------------------------------------

install_all() {
    case "$action" in
    server) programs=usbip-server ;;
    client) programs=usbip-client ;;
    both) programs='usbip-server usbip-client' ;;
    esac
    if [ "$system" = macos ] && [ "$action" != server ]; then
        die "using devices on a Mac needs a specially signed build, see docs/SETUP.md. \"install.sh server\" works"
    fi
    if [ "$service" = yes ] && [ "$system" != macos ] && ! uses_systemd; then
        say "This system does not run systemd, so nothing will start at boot."
        service=no
    fi
    if [ "$service" = yes ] && [ "$action" != client ]; then check_options; fi
    work=$(mktemp -d)
    trap 'rm -rf "${work:?}"' EXIT
    vhci_missing=no failed=''
    # Not joined with "&&", which would turn "set -e" off inside of them.
    for name in $programs; do
        fetch "$name"
        check "$name"
    done
    for name in $programs; do install_program "$name"; done
    case "$programs" in *usbip-client*) prepare_vhci ;; esac
    if [ "$service" = no ]; then
        :
    elif [ "$system" = macos ]; then
        install_launchd_service
    else
        case "$programs" in *usbip-server*) write_server_options ;; esac
        case "$programs" in *usbip-client*) write_client_config ;; esac
        for name in $programs; do install_systemd_service "$name"; done
    fi
    next_steps
}

next_steps() {
    prefix=$sudo
    [ "$system" != libreelec ] || prefix=$bin/
    say ""
    say "Next steps"
    case "$programs" in *usbip-server*)
        [ "$service" = yes ] || say "  Start sharing:      ${prefix}usbip-server"
        say "  See your devices:   ${prefix}usbip-server list"
        say "  Pair a computer:    ${prefix}usbip-server pair"
        ;;
    esac
    case "$programs" in *usbip-client*)
        say "  Pair with a server: ${prefix}usbip-client pair SERVER"
        say "                      (\"usbip-server pair\" on the server shows the code)"
        say "  See its devices:    ${prefix}usbip-client list SERVER"
        say "  Use one:            ${prefix}usbip-client connect SERVER BUSID"
        [ "$service" = no ] || say "  Always connect it:  add it to $client_config"
        ;;
    esac
    if [ "$vhci_missing" = yes ]; then
        say ""
        say "Warning: the kernel module vhci-hcd is not available, so devices cannot be used yet."
        say "On Ubuntu: ${sudo}apt install linux-modules-extra-$(uname -r)"
        say "Other systems need a kernel that includes it."
    fi
    for name in $failed; do
        say ""
        say "Error: the service $name does not start. The reason is in: ${sudo}journalctl -u $name -n 20" >&2
    done
    [ -z "$failed" ]
}

uninstall() {
    if [ "$system" = macos ]; then
        launchctl bootout "system/$LAUNCHD_LABEL" 2>/dev/null || true
        rm -f "/Library/LaunchDaemons/${LAUNCHD_LABEL:?}.plist" "${programs_dir:?}/usbip-server"
    elif uses_systemd; then
        for name in usbip-server usbip-client; do
            [ -f "$units/$name.service" ] || continue
            systemctl disable --now "$name.service" >/dev/null 2>&1 || true
        done
    fi
    for name in usbip-server usbip-client; do
        rm -f "${bin:?}/${name:?}" "${bin:?}/${name:?}.bin" "${units:?}/${name:?}.service"
    done
    if [ "$system" = linux ]; then rm -f /etc/modules-load.d/anyplug.conf; fi
    ! uses_systemd || systemctl daemon-reload
    if [ "$purge" = yes ]; then
        rm -rf "${state:?}"
        rm -f "${options_file:?}" "${client_config:?}"
        say "Removed AnyPlug, its keys and settings"
    else
        say "Removed AnyPlug. Kept, for a later installation:"
        for path in "$state" "$options_file" "$client_config"; do
            [ ! -e "$path" ] || say "  $path"
        done
        say "\"uninstall --purge\" removes these too"
    fi
}

# In a function, so that an interrupted download of this script runs nothing.
main() {
    parse_arguments "$@"
    detect_system
    [ "$(id -u)" = 0 ] || die "run this as root, with sudo"
    if [ "$action" = uninstall ]; then uninstall; else install_all; fi
}

main "$@"
