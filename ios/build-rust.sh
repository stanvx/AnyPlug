#!/usr/bin/env bash
# Build the Rust engine for the platform and architectures that Xcode is
# building, into BUILT_PRODUCTS_DIR. Called by an Xcode build phase; run by hand
# it builds for a device.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/rust"
export PATH="${HOME}/.cargo/bin:${PATH}"
command -v cargo > /dev/null || {
    echo "error: cargo is missing, see https://rustup.rs" >&2
    exit 1
}

PLATFORM="${PLATFORM_NAME:-iphoneos}"
OUT="${BUILT_PRODUCTS_DIR:-${PWD}/target}"
PROFILE=release
[[ "${CONFIGURATION:-Release}" == Debug ]] && PROFILE=dev
DIRECTORY="${PROFILE/dev/debug}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${PWD}/target}"
# Build scripts of dependencies run on the Mac and must not get the iOS SDK.
unset SDKROOT

LIBRARIES=()
for arch in ${ARCHS:-arm64}; do
    case "${PLATFORM}/${arch}" in
    iphoneos/arm64) target=aarch64-apple-ios ;;
    iphonesimulator/arm64) target=aarch64-apple-ios-sim ;;
    iphonesimulator/x86_64) target=x86_64-apple-ios ;;
    *)
        echo "error: cannot build for ${PLATFORM} on ${arch}" >&2
        exit 1
        ;;
    esac
    rustup target add "${target}"
    cargo build --locked --lib --profile "${PROFILE}" --target "${target}"
    LIBRARIES+=("${CARGO_TARGET_DIR}/${target}/${DIRECTORY}/libanyplug_ios.a")
done
mkdir -p "${OUT}"
xcrun lipo -create "${LIBRARIES[@]}" -output "${OUT}/libanyplug_ios.a"
