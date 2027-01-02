# NoSleep

[![CI](https://github.com/hu553in/no-sleep/actions/workflows/ci.yml/badge.svg)](https://github.com/hu553in/no-sleep/actions/workflows/ci.yml)

NoSleep is a macOS menu bar alarm that checks whether you stayed awake. By default, three minutes
after you press **Stop**, it pings and asks **Are you awake?** If you miss the 90-second check, the
520 Hz alarm rings again.

## Install

Install on Apple silicon (macOS 13 or later) with [Homebrew](https://brew.sh):

```bash
brew install --cask hu553in/tap/no-sleep
```

You can also download `NoSleep-macos-arm64.zip` from a
[release](https://github.com/hu553in/no-sleep/releases). To build from source on macOS 13 or later,
install the Xcode Command Line Tools, [stable Rust](https://www.rust-lang.org/tools/install), and
[cargo-about](https://github.com/EmbarkStudios/cargo-about):

```bash
git clone https://github.com/hu553in/no-sleep.git
cd no-sleep
make build
```

For manual installs, move `NoSleep.app` to **Applications**. Open it and choose **Add Alarm** from
the menu bar to set a one-time or daily alarm. Keep NoSleep running and your Mac awake for alarms to
ring. Use **Settings -> Launch at Login** (off by default) to start NoSleep automatically when you
log in.

NoSleep is ad hoc signed and not notarized. If macOS blocks it, remove the download quarantine and
open it again:

```bash
xattr -dr com.apple.quarantine /Applications/NoSleep.app
```

## Alarm settings

- **Alarm Protection** is on by default. It keeps supported outputs unmuted at full volume and
  blocks quitting from the first ring through the wake-up check. With upcoming alarms, **Quit** asks
  for confirmation unless an alarm is locked. With protection off, alarms use your current volume
  and end when you press **Stop**.
- **Lock Alarms Before Ringing** is off by default and requires **Alarm Protection**. Choose **30
  min**, **1 hr**, **3 hr**, **6 hr**, or **12 hr**. During that interval before an enabled alarm
  rings, you can still change whether it repeats. The menu and MCP block changing its time,
  disabling it, or deleting it. While any alarm is locked, you also cannot quit, shorten the lock,
  turn off **Alarm Protection**, or change the wake-up check delay or timeout.
- **Wake-Up Check Delay** sets the wait after **Stop**. Choose **Off** to skip the check while
  keeping protection during the ring.
- **Wake-Up Check Timeout** sets how long you have to press **I'm awake**.

## MCP server

Connect an MCP client over Streamable HTTP to `http://127.0.0.1:7521/mcp` to list, get, create,
update, or delete alarms. The server is on by default and accepts local connections without
credentials.

Use **Settings -> MCP Server** to turn it off or on. If the port is busy, NoSleep asks for another.
Use the port shown in the menu.

## Development

Install Git, Make, Rust through rustup, Bun, and Homebrew, then install the check tools:

```bash
rustup component add rustfmt clippy llvm-tools
brew install cargo-audit cargo-about cargo-llvm-cov shfmt shellcheck lefthook actionlint
make check
```

Run `make check-static` to skip the vulnerability audit, license check, and tests. Append `-fix` to
either target to apply fixes first. For optional Git hooks, install Cocogitto (`cog`) and run
`lefthook install`.

### Releases

Configure Git to sign commits with a key GitHub recognizes. You need permission to push to `main`
and create `v*` tags.

Install `cargo-edit` for `cargo set-version` and a compatible version of
[Node.js](https://github.com/release-it/release-it/blob/main/package.json). Run the release command
from a clean `main` checkout tracking `origin/main`.

```bash
make release-patch
```

Use `make release-minor` or `make release-major` for a larger bump. CI publishes the release ZIP
with generated release notes and opens a cask update PR in
[`hu553in/homebrew-tap`](https://github.com/hu553in/homebrew-tap). This needs the
`HOMEBREW_TAP_TOKEN` Actions secret with **Contents** and **Pull requests** read/write access on
that repo.

## Credits

Andrii Drozdenko's [MacAlarm](https://github.com/adrozdenko/mac-alarm) inspired NoSleep. MacAlarm is
available under the [MIT License](https://github.com/adrozdenko/mac-alarm/blob/main/LICENSE).

## License

[MIT](LICENSE). Packaged apps include `LICENSE` and `THIRD_PARTY_LICENSES.txt` in
`Contents/Resources`.
