# Contributing to AnyPlug

Thanks for your interest. AnyPlug is a cross-platform USB/IP bridge written in Rust,
with a Kotlin/Android layer and a Windows GUI. We ship to gamers and home users who
depend on it for their peripherals.

For design context, read [`ARCHITECTURE.md`](ARCHITECTURE.md) and
[`PROTOCOL.md`](PROTOCOL.md); for milestones, see [`ROADMAP.md`](ROADMAP.md).

## Table of Contents

- [Code of Conduct](#code-of-conduct)
- [Project Licensing](#project-licensing)
- [How to Ask Questions](#how-to-ask-questions)
- [Filing Bug Reports](#filing-bug-reports)
- [Suggesting Features](#suggesting-features)
- [Reporting Security Issues](#reporting-security-issues)
- [Development Setup](#development-setup)
- [Coding Style](#coding-style)
- [Tests](#tests)
- [Commit Messages and PRs](#commit-messages-and-prs)
- [Areas We Especially Want Help With](#areas-we-especially-want-help-with)
- [Release Process](#release-process)

---

## Code of Conduct

Be respectful and constructive. Disagreement is welcome; rudeness is not.
If you are new to open source, don't worry — maintainers are patient.

## Project Licensing

Released under the **MIT License** ([`LICENSE`](LICENSE)). By contributing, you
agree your work will be distributed under the same terms.

## How to Ask Questions

Open a GitHub issue with the `question` label. Search existing issues first.

## Filing Bug Reports

Include:
- **OS and version**
- **USB device**: VID:PID and description
- **Server and client versions** (release or commit)
- **Exact reproduction steps**
- **Log excerpt** with `RUST_LOG=debug` (focused excerpt, not full buffer)
- **Expected vs. actual behaviour**

For enumeration issues, also include `lsusb -v` (Linux), `usbip list -l` (server),
and client errors from `dmesg` / Event Viewer / `adb logcat`.

## Suggesting Features

Open a GitHub issue with the `enhancement` label. Describe the problem first,
then the proposed solution. Reference a roadmap milestone if applicable.

## Reporting Security Issues

**Do not** open a public issue. Use [`SECURITY.md`](SECURITY.md) for the
private reporting channel (GitHub Security Advisories). Crypto issues
(pairing, Noise sessions, AES-256-GCM) are highest priority and triaged quickly.

---

## Development Setup

[docs/BUILDING.md](docs/BUILDING.md) explains how to build and test each part.
Before opening a pull request:

```bash
cargo test --workspace --exclude anyplug
cargo clippy --workspace --exclude anyplug --all-targets -- -D warnings
cargo fmt --all -- --check
```

`windows/` builds only for Windows (`cargo clippy -p anyplug` there, or with
`--target x86_64-pc-windows-gnu` on Linux). For `android/` run
`./gradlew testDebugUnitTest lintDebug`.

If you change the wire format, update [PROTOCOL.md](PROTOCOL.md) and
`shared/usbip-core/tests/golden_vectors.rs`. If you change USB or connection
handling, run `ci/run-e2e.sh`.

## Adding a USB Descriptor Fixture

Test fixtures live in `shared/usbip-core/tests/fixtures/`. Each fixture is a
directory with `descriptor.bin` (raw USB descriptor bytes) and `metadata.toml`
(expected fields).

### Capturing a descriptor dump

- **Linux**: `sudo lsusb -d <VID:PID> -v` or `sudo usbhid-dump -e descriptor -d <VID:PID>`
- **Windows**: [USB Device Tree Viewer](https://www.uwe-sieber.de/usbtreeview_e.html) or `RUST_LOG=debug` server log
- **macOS**: `system_profiler SPUSBDataType` or `ioreg -p IOUSB -l -w 0`

### Creating a new fixture

1. `mkdir -p shared/usbip-core/tests/fixtures/<name>`
2. Place raw descriptor bytes in `descriptor.bin` (little-endian, USB order):
   Device (18B) > Config (9B) > Interface (9B) > [class-specific] > Endpoint (7B)
3. Create `metadata.toml` with expected fields (all optional):

   ```toml
   [device]
   vendor_id = 0x046d
   product_id = 0xc261
   device_class = 0
   max_packet_size0 = 64

   [interface]
   class = 3
   num_endpoints = 1

   [[endpoints]]
   address = 0x81
   transfer_type = "interrupt"
   ```

4. Verify: `cargo test -p usbip-core --test descriptor_fixtures`
5. Commit: `git add shared/usbip-core/tests/fixtures/<name>/ && git commit -m "test(fixtures): add <device> descriptor fixture"`

Full schema at `shared/usbip-core/tests/fixtures/README.md`.

## Coding Style

**Boring, small, immutable.**

- **No emojis** in source, comments, commits, or docs.
- **Immutability by default** — return new data, don't mutate.
- **Many small files** — 200-400 lines typical, 800 max.
- **Explicit error handling** — no `unwrap()` in non-test code. Use `Result`
  and `usbip_core::error::UsbIpError`; map foreign errors at the boundary.
- **Validate at boundaries** — treat network, USB, and filesystem input as hostile.
- **Comments explain *why*,** not *what*.

Run `cargo fmt` and `cargo clippy` before pushing. For Kotlin, follow the
[Android Kotlin style guide](https://developer.android.com/kotlin/style-guide).

## Tests

Write the test first where you can. Bug fixes need a test that fails without the
fix. Unit tests live next to the code, tests of the public interface in `tests/`,
and what needs a kernel in `ci/e2e/`.

## Commit Messages and PRs

### Branch and commit

- Branch from `main`. One topic per branch.
- **Conventional commits**: `feat:`, `fix:`, `refactor:`, `docs:`, `test:`,
  `chore:`, `perf:`, `ci:`. Subject line: imperative, 50-72 characters.
- Body explains *why*. Reference issues: `Closes #123` or `Refs #123`.
- **Sign your commits.** Unsigned commits will not be merged.

### Pull request workflow

1. Open a **draft PR early** for direction feedback.
2. Before requesting review, run the checks under [Development Setup](#development-setup).
3. Describe what the PR does, why, and how you tested it. Link the issue.
4. **One approval** suffices for most changes. Architectural changes (wire
   format, crypto, Windows/Android service lifecycle) need a maintainer review.
5. **Squash-merge** is default. Request rebase-merge in the PR description if needed.

### What we will push back on

- PRs mixing formatting, refactoring, and behaviour changes. Split them.
- New dependencies without prior discussion.
- Crypto changes without accompanying test vectors.

---

## Areas We Especially Want Help With

1. **Trying it on real hardware**, with
   [docs/HARDWARE-TESTS.md](docs/HARDWARE-TESTS.md). Nothing helps more.
2. **A Mac**, to run the server and client for the first time.
3. **Descriptor fixtures** of devices you own, see above.
4. What [ROADMAP.md](ROADMAP.md) lists as missing.

## Release Process

The maintainer tags a version; [docs/BUILDING.md](docs/BUILDING.md#releases) says
what happens then.
