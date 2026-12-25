#!/bin/sh
# Wraps usbip-client in an app bundle and signs it with the entitlement that
# attaching devices needs. macOS accepts the entitlement only together with a
# provisioning profile, and a profile only inside a bundle.
#
# Usage: macos/package-client.sh TEAM_ID "Developer ID Application: ..." PROFILE
set -eu

if [ $# -ne 3 ]; then
    sed -n '2,6p' "$0"
    exit 2
fi
team=$1 identity=$2 profile=$3
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
app=$root/target/AnyPlugClient.app
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n 1)

(cd "$root" && cargo build --release -p usbip-client)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$root/target/release/usbip-client" "$app/Contents/MacOS/"
sed "s/VERSION/$version/" "$here/client-Info.plist" >"$app/Contents/Info.plist"
cp "$profile" "$app/Contents/embedded.provisionprofile"

entitlements=$(mktemp)
trap 'rm -f "$entitlements"' EXIT
sed "s/TEAM_ID/$team/" "$here/client.entitlements" >"$entitlements"
codesign --force --options runtime --timestamp --entitlements "$entitlements" \
    --sign "$identity" "$app"
codesign --verify --strict --verbose=2 "$app"
echo "$app"
