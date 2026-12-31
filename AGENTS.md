# AGENTS.md

Instructions for coding agents (and people) working on this repository.
For what kb is and how to use it, read [README.md](README.md); for how it
works, [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Build and check

```sh
cargo build --release
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

All four must pass before a change is done. CI runs the last three on
macOS, Linux and Windows (fmt on Linux only), and the release workflow does
the release builds. The Linux job also lints the macOS code, because main
doesn't require the macOS job (GitHub can be short of Macs); wait for that
job before merging a change to macOS code. To check the Linux build from a Mac: `rustup target add
x86_64-unknown-linux-gnu`, then `cargo clippy --target
x86_64-unknown-linux-gnu -- -D warnings`. The Windows build likewise:
`rustup target add x86_64-pc-windows-msvc`, then `cargo clippy
--all-targets --target x86_64-pc-windows-msvc -- -D warnings` (checking
needs no Windows linker).

`KB_SMOKE=1 cargo test --test smoke -- --nocapture` starts a headless kb
with a real browser and drives it with `kb ctl`; CI runs it on all three.

To try a change, install it and run it in a pane: `cargo install --path .`,
then `kb URL`. A kb that is already running keeps its old code; quit it
(Ctrl+Q) and start it again. Check that `command -v kb` is
`~/.cargo/bin/kb`: a released kb from Homebrew (`/opt/homebrew/bin/kb`) or
the install script (`~/.local/bin/kb`) can come first on the PATH, and
then `kb` runs that release instead of your change. Remove it while you work
on kb (`brew uninstall kittybrowser`, or `rm ~/.local/bin/kb`).

## Where things are

```
src/main.rs            arguments; dispatches kb, kb ctl, kb mcp, kb list, kb skill, kb doctor, kb bench
src/files.rs           private folders and files: the data directory, frames, screenshots
src/files_windows.rs   the same on Windows, private by an owner-only DACL
src/platform.rs        the home folder and file URLs, on each OS
src/platform/windows.rs  Win32 helpers: the user's SID, DACLs, wide strings, names
src/app.rs             the event loop: terminal input, Chrome's messages, drawing
src/ui.rs              the top bar: buttons, address field, completion, find
src/history.rs         visited pages, for address completion
src/scroll.rs          wheel ticks into scrolls: the glide, and one axis at a time
src/link.rs            how fast frames reach the terminal, asked with CSI 5 n
src/menu.rs            the ⋮ menu, and the menu of a right-click on the page
src/spelling.rs        suggestions for a misspelled word, from macOS's spell checker
src/modal.rs           boxes drawn over the page: a grid of cells, frames, buttons
src/dialog.rs          a page's alert, confirm, prompt or leave-site dialog, asked in the pane
src/picker.rs          the file chooser a page opens, asked in the pane
src/secrets.rs         which files look like keys or passwords, kept from pages
src/splash.rs          the logo shown until the first page (assets/logo.svg)
src/engine/cdp.rs      DevTools protocol over Chrome's debugging pipe
src/engine/chrome.rs   starts Chrome; commands to the page, events from it
src/engine/clone.rs    on macOS, the clone of the browser's app that kb runs
src/engine/windows.rs  starts Chrome on Windows: its two pipes, in a job object
src/term/              raw mode, input decoding, pane size, kitty graphics, sixel
src/term/windows.rs    the console on Windows: its modes, and keys and mouse from it
src/control.rs         the socket that kb ctl and the MCP server talk to; instances
src/control_windows.rs the same over a named pipe, on Windows
src/commands.rs        the agent commands: one table drives kb ctl, its help and MCP
src/devtools.rs        carries the agent commands out, and the page-side scripts
src/downloads.rs       the files pages download, and how commands report them
src/cli.rs             kb ctl and kb list
src/doctor.rs          kb doctor, and what kb says in a terminal it can't draw in
src/mcp.rs             kb mcp
src/skill.rs           kb skill; the skill's text is skill/SKILL.md
src/bench.rs           kb bench
src/headless.rs        kb --headless: the browser without a pane, for kb ctl alone
src/trace.rs           KB_TRACE: a timeline of scrolling, for tools/scroll/
tools/scroll/          replay a recorded scroll into kb and score it
tests/smoke.rs         a headless kb driven with kb ctl, with KB_SMOKE=1
```

## Conventions

- **Match the code around you.** Comments explain why, not what, in full
  sentences; names are plain words. Keep the comment density you find.
- **Few dependencies.** kb depends on `libc`, `serde_json`, and `png` to
  decode frames, and `miniz_oxide` (already under `png`) to compress what
  it sends through the terminal; on Windows, `windows-sys` for the console,
  named pipes, ACLs and job objects, with only the features it uses. Adding
  a crate needs a reason the standard library can't meet, stated in the
  pull request.
- **No async runtime.** Threads and channels; the app thread never blocks on
  Chrome. See "Agent tools" in docs/ARCHITECTURE.md for how commands wait.
- **macOS, Linux and Windows.** Keep Unix and Win32 calls behind their
  `cfg` gates, and don't break any of the three. Windows Terminal draws
  sixel, not kitty graphics, so a change to drawing there is a change to
  the sixel path.
- **Unit tests** go next to the code (`#[cfg(test)] mod tests`). Anything
  that parses or decides (input bytes, URLs, selectors, command arguments,
  sizes) should have them. Behaviour that needs Chrome is checked by hand in
  a running kb; say what you checked in the pull request.

## Changing an agent command

`kb ctl` and the MCP server are both generated from the table in
`src/commands.rs`. To add or change a command:

1. Add or edit its entry in `COMMANDS`. Its help text is what agents read,
   so say what it does, what it returns, and when it fails.
2. Carry it out in `Devtools::command` in `src/devtools.rs`. Answers are read
   by models: say what happened, name the element, and when something fails,
   say why and what to try (`see: kb ctl box`).
3. Prefer failing loudly to a false success: a click that didn't land, a
   hidden element, a page that didn't load.
4. Update `skill/SKILL.md` if agents should know about it, and the command
   list in docs/AGENT-GUIDE.md.
5. Try it in a running kb on a real page, and on the failure cases.

The skill is compiled into the binary; after changing `skill/SKILL.md`, run
`cargo install --path .` and `kb skill install` to use it.

## Releasing

kb is released three ways: archives on a GitHub release (which `install.sh`
downloads), the `kittybrowser` crate on crates.io, and the `kittybrowser`
formula in the Homebrew tap at
[graiz/homebrew-tap](https://github.com/graiz/homebrew-tap). To release:

1. On a branch, bump `version` in Cargo.toml and run `cargo build` so
   Cargo.lock follows. In CHANGELOG.md, rename `## Unreleased` to
   `## X.Y.Z — YYYY-MM-DD` and start an empty `## Unreleased` above it.
   Merge it to main once CI passes.
2. From main, check the crate: `cargo publish --dry-run`.
3. Tag main and push the tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.
   `.github/workflows/release.yml` builds kb for macOS, Linux and Windows,
   on ARM and Intel, and attaches the archives (zips for Windows) and their
   checksums to a GitHub release.
4. Publish the crate: `cargo publish`. A published version can't be
   replaced, only yanked, so do this after the release builds succeed.
5. Update the tap: in a clone of graiz/homebrew-tap, run
   `./update.sh X.Y.Z`, which puts the new version and the release's
   checksums in `Formula/kittybrowser.rb`. Commit and push it, then check
   it installs: `brew update && brew upgrade kittybrowser` (or
   `brew install graiz/tap/kittybrowser`), then `kb --version`.

Versions follow semantic versioning: before 1.0, a release that changes how
a command or flag behaves bumps the minor version, and one with only fixes
bumps the patch.

## Safety

The control socket can run JavaScript in the user's logged-in pages. Keep it
mode 0600 in the user's data directory, keep the MCP server off by default,
and don't add ways to reach kb from the network.
On Windows, use current-user DACLs and local-only named pipes; never replace
private IPC with an unauthenticated local TCP port.
