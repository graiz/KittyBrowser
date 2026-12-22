# Troubleshooting

Start with `kb doctor`: it checks the terminal, tmux and Zellij, Chrome and
kb's data folder, and prints what to fix.

- **Over ssh:** kb works, drawing through the terminal and sending only
  what moved or changed: a scroll step is a few KB. OpenSSH 10 and later
  hold back what you type for up to 20 ms to hide your typing rhythm; for a
  host you trust, `ObscureKeystrokeTiming no` in its `~/.ssh/config` block
  makes typing into kb quicker.
- **"no Chrome, Chromium, Edge or Brave found":** install one, or set
  `KB_CHROME`.
- **"supports neither":** kb asks the terminal when it starts, and where it
  draws neither kitty graphics nor sixel, as in Terminal or inside screen
  or Zellij, offers to draw pages in characters. For pixels, run it in
  Ghostty, kitty, WezTerm or Rex.
- **Pages are slow to draw:** the terminal draws sixel but not kitty
  graphics, so each frame goes whole (`kb doctor` says which). A terminal
  with kitty graphics sends only what changed.
- **In WezTerm, icons or menus look broken:** that is kitty graphics mode,
  which WezTerm doesn't fully support. Choose Exit kitty graphics mode in
  the ⋮ menu to go back to sixel.
- **Inside tmux, the page looks zoomed in and soft:** tmux made the pane
  before it learned the terminal's cell size, and scales kb's images up to
  fit. Open a new tmux window or pane and start kb there.
- **Nothing is drawn, or escape codes appear:** the terminal didn't answer
  kb's question in time (over a very slow link, say), and doesn't support
  the protocol either.
- **The page is blurry or tiny:** set `--scale` to your display's pixel
  ratio.
- **Pages are slow on Apple Silicon, or a heavy one never finishes
  loading:** check `kb doctor` for a note that kb is an Intel build. It
  starts Chrome natively anyway, but reinstall kb with the install script,
  which picks the Apple Silicon build.
- **Sites show their phone layout:** the pane is narrow. Widen it, zoom out
  with Ctrl+-, or have the agent run `kb ctl viewport 1280`.
- **A kb you can't find:** `kb list` shows the ones running, with the pane
  each is in; quit one with Ctrl+Q in its pane.
- **"Chrome didn't answer" or "didn't start loading" at start, on macOS:**
  Chrome may be waiting for the keychain, which holds the key it encrypts
  cookies with. This happens when kb runs with a `HOME` that isn't your own,
  or as a service before you have logged in. Run kb with your own `HOME`,
  from a session that is logged in. `KB_CHROME_ARGS=--use-mock-keychain`
  also works, but then cookies are stored with a fixed key, readable by
  anyone who can read the profile.
- **The browser kb uses won't open from the Dock while kb runs, on macOS:**
  kb runs Edge, Chrome and Chromium from a clone of the app so that they can. That
  needs `~/.kittybrowser` on the same APFS disk as the app, and `KB_CLONE`
  not `0`; with `KB_LOG` set, kb says why it couldn't. Brave isn't cloned:
  install Chrome too, or name another browser with `KB_CHROME`.
- **"longer than a Unix socket's path can be":** kb's socket lives in
  `~/.kittybrowser`, and Unix sockets allow about 100 characters of path.
  Run kb with a shorter `HOME`.
