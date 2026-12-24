# Building

Get [Rust](https://rustup.rs). CI and releases use the version in
[ci/setup-rust.sh](../ci/setup-rust.sh); older ones may not work. A C compiler is
needed as well. libusb is compiled along unless pkg-config finds one on the
system.

```bash
git clone https://github.com/stanvx/AnyPlug && cd AnyPlug
```

| Path | What |
|---|---|
| `shared/usbip-core` | Protocol, pairing, encryption |
| `server/usbip-server` | The server |
| `client/usbip-client` | The client for Linux and macOS, and the library for Windows |
| `windows` | `anyplug.exe`: window, command line, service. Builds only for Windows |
| `android` | Phone and TV apps, in Kotlin only |
| `web` | Web console |

## Linux and macOS

```bash
cargo build --release -p usbip-server -p usbip-client
sudo packaging/install.sh both --from target/release      # Linux, optional
```

On Debian and Ubuntu `sudo apt install build-essential` provides the compiler, on
macOS `xcode-select --install`. A macOS client that can attach devices needs
[signing](SETUP.md#signing-a-build-maintainers).

### Static binaries, also for other processors

Releases contain static binaries, which run on every distribution:

```bash
ci/setup-zigbuild.sh        # once; needs Python
ci/build-static.sh aarch64-unknown-linux-musl
```

The other targets are `x86_64-unknown-linux-musl` and
`armv7-unknown-linux-musleabihf`.

## Windows

On Windows, with the C++ build tools of Visual Studio:

```powershell
cargo build --release -p anyplug
```

On Linux, with the installer:

```bash
sudo apt install gcc-mingw-w64-x86-64 nsis
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu -p anyplug
makensis installer/windows/anyplug.nsi
```

## Android

Needs JDK 17 and the Android SDK with `platforms;android-34` and
`build-tools;34.0.0`. No NDK and no Rust.

```bash
cd android
./gradlew :app:assembleDebug :tv:assembleDebug
./gradlew testDebugUnitTest lintDebug
```

The packages are in `app/build/outputs/apk` and `tv/build/outputs/apk`. Release
builds are signed if these are set: `ANDROID_KEYSTORE_PATH`,
`ANDROID_SIGNING_KEY_ALIAS`, `ANDROID_SIGNING_STORE_PASSWORD`,
`ANDROID_SIGNING_KEY_PASSWORD`.

## Web console

Needs Node.js 22 and pnpm.

```bash
cd web
pnpm install
pnpm dev       # http://localhost:3000
pnpm test
pnpm build     # static files in web/out, for any web server
```

It talks to the REST API of a server started with
`usbip-server --api-port --api-allow-origin http://localhost:3000`. The address
of the API is set in the console, or with `NEXT_PUBLIC_API_BASE` when building.

## Tests

```bash
cargo test --workspace --exclude anyplug
cargo clippy --workspace --exclude anyplug --all-targets -- -D warnings
cargo fmt --all -- --check
ci/run-e2e.sh core                          # in a virtual machine, see below
sudo ci/test-installer.sh target/debug      # only on a throwaway machine
python3 ci/check-docs.py target/debug       # commands and links in the documentation
```

`ci/run-e2e.sh` builds a small Linux system, starts it in QEMU, creates simulated
USB devices there, and sends data through server and client. `interop` instead of
`core` tests against the USB/IP tools of Linux. The packages it needs are listed
in [.github/workflows/e2e-linux.yml](../.github/workflows/e2e-linux.yml).

Without USB devices, `usbip-server --fake-devices 1-1:046d:c261` lists a made-up
one, which can be paired with and listed but does nothing.

## Releases

A tag `v*` starts [release.yml](../.github/workflows/release.yml), which builds
everything and publishes only if all files in
[ci/package-release.sh](../ci/package-release.sh) exist. Starting it by hand is a
rehearsal without publishing.
