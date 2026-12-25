#!/usr/bin/env bash
# Install the pinned Rust toolchain on a CI runner and make it the default.
#
# Usage: ./ci/setup-rust.sh [COMPONENT...]
#
# The version is pinned so that a new stable release with new clippy lints
# cannot turn an unrelated pull request red. Raise it here, and in Dockerfile.
set -euo pipefail

RUST_VERSION="1.97.0"

rustup toolchain install "${RUST_VERSION}" --profile minimal --no-self-update
for component in "$@"; do
    rustup component add --toolchain "${RUST_VERSION}" "${component}"
done
rustup default "${RUST_VERSION}"
rustc --version --verbose
