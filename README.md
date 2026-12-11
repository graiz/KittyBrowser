<p align="center">
  <img src="assets/social.png" alt="KittyBrowser: a real web browser in your terminal, built to work beside coding agents" width="820">
</p>

<p align="center">
  <a href="https://github.com/graiz/kittybrowser/actions/workflows/ci.yml"><img src="https://github.com/graiz/kittybrowser/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey" alt="macOS, Linux and Windows">
  <img src="https://img.shields.io/badge/written%20in-Rust-orange" alt="Written in Rust">
</p>

# KittyBrowser (`kb`)

**A real web browser in your terminal, so you and your coding agent can look
at the same page.**

<p align="center">
  <img src="assets/demo.gif" alt="In Ghostty, typing kb https://news.ycombinator.com/ opens Hacker News in the pane; splitting the window opens the kittybrowser GitHub page and a Wikipedia article beside it" width="800">
</p>

- **Real pages, not a text version.** kb runs Chrome and draws each page in
  your terminal: the actual layout, fonts and images. Click, scroll, type
  and search as in any browser.
- **Your agent works in it while you watch.** It opens your dev server,
  clicks through a flow, checks for errors, tries a phone width, or reads
  documentation, in a pane right beside its own.
- **Your sign-ins stay.** kb keeps its own profile, so you sign in to a site
  once, and you can take over with the mouse at any time. Passkeys and
  security keys don't work in kb: sign in with a password or another way,
  once.

## Install

You need Chrome, Edge, Brave or Chromium, and a terminal that can show
pictures. **Ghostty, kitty or Rex** are fastest; **WezTerm and Windows
Terminal** (1.22 or later) work too, a little slower. Terminal.app and some
others show pages as text instead, and `kb doctor` tells you which you have
([more on terminals](docs/USING.md#terminals)). You don't need the kitty
terminal, despite the name.

**macOS and Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/graiz/kittybrowser/main/install.sh | sh
```

This downloads a prebuilt kb to `~/.local/bin`; it doesn't need sudo.

**Windows** (in PowerShell):

```powershell
irm https://raw.githubusercontent.com/graiz/kittybrowser/main/install.ps1 | iex
```

This downloads a prebuilt kb to `%LOCALAPPDATA%\Programs\kb` and adds it
to your PATH; it doesn't need admin rights.

Then check your setup and open a page:

```sh
kb doctor                 # checks your terminal and browser, and says what to fix
kb news.ycombinator.com
```

To update, run the install command again.

<details>
<summary>Other ways to install, and uninstalling</summary>

**Homebrew** (macOS and Linux): `brew install graiz/tap/kittybrowser`, and
`brew upgrade kittybrowser` to update.

**Cargo**, which needs [Rust](https://rustup.rs): `cargo install
kittybrowser` for the latest release, or `cargo install --git
https://github.com/graiz/kittybrowser` for the latest code. On Windows this
also needs the Visual Studio C++ build tools.

**Somewhere else:** set `KB_INSTALL_DIR` before running the install script.

**Uninstalling:**

```sh
kb skill remove                 # if you installed the agent skill
kb mcp off                      # if you turned on the MCP server
rm ~/.local/bin/kb              # or brew uninstall kittybrowser, or cargo uninstall kittybrowser
rm -rf ~/.kittybrowser          # history, profiles and cookies
```

On Windows, delete `%LOCALAPPDATA%\Programs\kb` and
`%LOCALAPPDATA%\KittyBrowser`.

</details>

## Using kb

```sh
kb                     # start with the address field focused
kb example.com         # open a page
kb rust traits         # anything that isn't an address is a web search
kb ./page.html         # a local file
```

The mouse works as you'd expect. A few keys to start with:

| Key | Does |
| --- | --- |
| Ctrl+L | Type an address |
| Ctrl+F | Find on the page |
| Ctrl+/ | Show all the keys |
| Ctrl+Q | Quit |

Everything else, from zooming and popups to key bindings, is in
[Using kb](docs/USING.md).

## Use it with Claude Code (or another agent)

1. **Install the skill**, which teaches Claude Code (or any agent that reads
   skills) how to use kb:

   ```sh
   kb skill install
   ```

2. **Ask for what you want to see**, in a new Claude Code session:

   > Open localhost:3000 in kb and check the sign-up form works on a phone.

3. **Watch it work.** The agent opens kb in a pane beside its own and
   drives it there; while it does, kb's address field turns orange. In
   terminals that let programs split panes (kitty, WezTerm, and
   [Rex](https://www.superlogical.com)) the agent opens the pane itself. In
   others, such as Ghostty and Windows Terminal, split a pane yourself and
   run `kb` there first; the agent finds it.

Scripts and other agents can drive kb too, with commands like these:

```sh
kb ctl open http://localhost:3000    # waits for the page, reports errors
kb ctl check                         # fails on console errors or failed requests
kb ctl click 'text=Save'
kb ctl screenshot --out page.png
```

For agents that use MCP rather than skills, such as Cursor or Codex, turn on
kb's MCP server with `kb mcp on`; it prints how to register it.
[kb for agents and scripts](docs/AGENT-GUIDE.md) covers every command,
running kb without a pane, and the MCP server.

**Security:** anything running as you can drive kb, including pages you're
signed in to. An agent can upload files to a page, but not ones that look
like keys or passwords (`~/.ssh`, `.env` files and the like): only you can
pick those. See [Security](docs/AGENT-GUIDE.md#security) and
[SECURITY.md](.github/SECURITY.md).

## Status

Early but usable. Used daily on macOS; Linux and Windows support is newer,
so please [open an issue](https://github.com/graiz/kittybrowser/issues) with
what you find. If kb is useful to you, a star helps other people find it.

## Help and documentation

Run `kb doctor` first: it checks your terminal, browser and setup, and says
what to fix.

- [Using kb](docs/USING.md): all the keys, terminals, and notes for each OS.
- [kb for agents and scripts](docs/AGENT-GUIDE.md): `kb ctl`, headless kb,
  the MCP server, security.
- [Configuration](docs/CONFIGURATION.md): flags and environment variables.
- [Troubleshooting](docs/TROUBLESHOOTING.md): fixes for common problems.
- [Architecture](docs/ARCHITECTURE.md) and [roadmap](docs/ROADMAP.md): how kb
  works, and what's next.
- [CHANGELOG](CHANGELOG.md) and [contributing](.github/CONTRIBUTING.md).

## License

MIT. See [LICENSE](LICENSE).
