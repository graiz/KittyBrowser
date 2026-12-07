# kb for coding agents and scripts

Everything an agent, a script or CI can do with kb: `kb ctl`, headless
kbs, selectors, the MCP server, and what that access means for security.
For setting it up with Claude Code, see the [README](../README.md#use-it-with-claude-code-or-another-agent).

## The skill

```sh
kb skill install    # installs the skill to ~/.claude/skills/kb
```

The skill teaches an agent (Claude Code, or any agent that reads skills) to
open kb in a pane beside its own, find which kb is its own, and work in it
while you watch. Its text is [`skill/SKILL.md`](../skill/SKILL.md); `kb skill
show` prints it.

While an agent sends kb commands, the address field turns orange, and it
goes back 10 seconds after the last one.

## Driving kb with `kb ctl`

Any program can drive a running kb with `kb ctl`:

```sh
kb ctl open http://localhost:3000    # waits for the load, reports errors
kb ctl check                         # exit 1 on console errors, failed requests or an error page
kb ctl click 'text=Save'             # reports the errors, dialogs and downloads it causes
kb ctl screenshot --out page.png
kb ctl viewport 375x800              # a phone width; viewport reset to undo
kb ctl outline                       # read a page: headings, then...
kb ctl text --section Installation   # ...just one section
```

## Without a pane: headless kb

With nobody watching (a script, CI, or an agent whose pane the user
closed), `kb --headless URL` runs the same browser in the background
without a pane and prints its id; `kb ctl -i ID quit` stops it, and it
stops by itself after ten minutes without a command.

For a browser that runs unattended, as a service or for a scheduled agent,
give it a name: `kb --headless --name bot URL` keeps its own profile, so a
site signed in to once stays signed in, and never touches your own kbs.
`KB_HEADLESS_IDLE=0` keeps it running until `kb ctl -i bot quit`. To sign
in by hand first, run `kb --name bot` in a pane, sign in, and quit it.

## Commands

`kb ctl --help` lists every command and `kb ctl <command> --help` describes
one:

- **Navigating:** open, reload, back, forward, status, check, viewport, quit.
- **Reading:** outline, text (the main content, an element, or
  `--section HEADING`), find, links, tables, images, html, screenshot
  (`--size small|normal|sharp|WIDTH`).
- **Acting:** click (`--double`, `--at X,Y`), hover, type, select, upload
  (files for a file field, or the chooser a button opens), press, scroll,
  wait, dialog, window (list a page's popups and switch between them),
  throttle, scheme (dark or light mode), ascii (draw the pane in characters).
- **Debugging:** console, network, eval, style (`--why` explains which CSS
  rule won), box, listeners, storage, clear-storage (cookies and storage
  for the site, to test a first visit).
- **Asking the user:** pick (the user clicks an element in the pane, and
  the agent gets its selector).

## Selectors, and which kb

Selectors are CSS (reaching into shadow DOM, and with `iframe >>> sel`
into a frame from the same site), `text=Some words`, `@N` from
`kb ctl links`, or `:focus`. With several kbs running, pick one with
`kb ctl -i N` (its number in `kb list`), `-i ID` (its id, such as `3-a7f2`,
which unlike the number isn't reused by a kb started later), or `-i NAME`.
Without one, `kb ctl` and the MCP server go to the kb in the caller's Rex
session, if there is one (several is an error), else the lowest-numbered.

## The MCP server

The same commands are available as an MCP server, which is off until you turn
it on: `kb mcp on` (it prints how to register it with Claude Code), `kb mcp
off`, `kb mcp status`. `kb mcp serve -i NAME` drives only the kb with that
name, so an agent given it can't reach the kbs in your panes. Add
`--read-only` to offer only the tools that read (status, text, screenshot,
storage and the like) and refuse the rest, or `--tools open,text,screenshot`
to offer only those; `--read-only` wins over `--tools`. Each tool tells the
client whether it only reads or can destroy something (`click`, `type`,
`eval`, `clear-storage`, `quit`), so a client can ask before those.

## Security

kb listens on a socket in `~/.kittybrowser` that only your user
can open. Anything running as you can use that socket to run JavaScript in
pages you are logged in to in kb. Such a program could already read your
files, but it's worth knowing before you turn on the MCP server. The folder
and its profiles are yours alone, as are the screenshots and frames kb
leaves in the temporary directory. `upload` sends files
from your computer to the page, so an agent driving kb can send any file
you can read, except ones that look like keys, passwords or sign-ins
(`~/.ssh`, `~/.aws`, `.env` files, private keys, browser cookies): those
only you can send, by choosing them in the page's file chooser, which agents
can't see or drive. See
[SECURITY.md](../.github/SECURITY.md).
