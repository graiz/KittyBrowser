# Configuration

Flags and environment variables. Most people need none of them; `kb
--help` lists the flags too.

| Setting | Does |
| --- | --- |
| `--scale N` | Device pixels per CSS pixel: 2 by default on macOS, 1 elsewhere |
| `--dark`, `--light` | The colour scheme pages are told you prefer; by default, the terminal's |
| `--name NAME` | Answer to `kb ctl -i NAME` and keep a profile of its own, `~/.kittybrowser/profiles/NAME` |
| `--devtools` | Serve Chrome DevTools on a port of 127.0.0.1, for F12 (any program on this machine can then reach the browser) |
| `~/.kittybrowser/keys` | Key bindings; `kb keys` shows the format and what's bound |
| `KB_CHROME` | The browser to run, if kb doesn't find one |
| `KB_CLONE=0` | On macOS, run Edge, Chrome or Chromium from its own app rather than kb's clone of it in `~/.kittybrowser/browsers`; the Dock then can't open that browser while kb runs |
| `KB_CHROME_ARGS` | Extra flags for Chrome, separated by spaces |
| `KB_EXTENSIONS=1` | Let the browser load extensions; by default kb turns them off, including ones synced to a signed-in profile, and ones named with `--load-extension` in `KB_CHROME_ARGS` |
| `KB_TRANSFER=pty` | Always send frames through the terminal, never by file |
| `KB_TRANSFER=png` | Through the terminal, and each frame whole as a PNG: for a terminal that shows kb's page broken over ssh |
| `KB_FORCE` | Start without asking the terminal whether it draws kitty graphics |
| `KB_SIXEL` | Draw pages in sixel, as in a terminal without kitty graphics, without asking the terminal |
| `KB_ASCII` | Draw pages in characters, as in a terminal without kitty graphics: the page's text as text, the rest in blocks; `KB_ASCII=letters` draws the rest in ASCII art, and `KB_ASCII=sextants` adds the finer 2 by 3 blocks where kb would leave them out |
| `KB_ASCII_TYPE=off` | In ASCII mode, keep the page's own type instead of setting it in the terminal's |
| `KB_HEADLESS_IDLE` | Seconds a headless kb (`kb --headless`) waits for a command before quitting by itself; default 600, and 0 for never |
| `KB_LOG` | A file to append diagnostics to (sizes, frames, clicks) |
