# Changelog

Notable changes to kb. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[semantic versioning](https://semver.org).

## Unreleased

- Right-click a page, a link or an image for a menu: go back or reload, open
  a link or image in a new window or a link in your default browser, copy an
  address, a link's text or either as Markdown, search the web for selected
  text, copy a selector, view source, or inspect the element. Sites with a
  menu of their own keep it; Alt+right-click shows kb's there too. A
  right-click in a frame from another site doesn't open it yet. On a Mac, a
  misspelled word in a text field offers suggestions to replace it with, from
  the system's spell checker.
- On macOS, Edge or Chrome opens from the Dock while kb is running. kb ran
  the browser's own app, and macOS took that headless copy for the app the
  user opens, so a click in the Dock went to a browser with no windows. kb
  now runs Edge, Chrome and Chromium from a clone of the app in
  `~/.kittybrowser/browsers`, which on APFS is made at once and shares the
  app's space until the app is updated; kb makes a new one then, and deletes
  the old when it next starts. The clone is started so that it doesn't
  register with the browser's updater, and the user's own browser is still
  the one kept up to date. Brave, whose updater kb doesn't know, runs as
  before, and `KB_CLONE=0` runs any browser so.
- On macOS, a page no longer shakes when a scroll reaches its top or bottom.
  Each small step kb scrolled by set off the rubber band again, pulling the
  page and letting it spring back until the scroll ran out. The page now
  stops at its end.
- Chrome gets 60 seconds to start, not 20, before kb gives up on it: a cold
  start on a slow machine could take longer, and kb stopped a Chrome that
  would have come up.
- Scrolling over a slow link (ssh, or Rex showing kb on another machine)
  keeps up. Each frame asks the terminal to say when it has it, and the
  next waits for that rather than piling up behind it, so the page shows
  where it is, not where it was seconds ago. A page that animates by itself
  (an advertisement) is drawn less often on such a link, leaving it to
  what you do.
- Arrow keys and Page Down scroll in one step, not an animation: held over
  a slow link, the animations queued up, and the page came to rest seconds
  after the key.
- The logo, and the light that circles it while the first page loads, are
  drawn in sixel too: in Windows Terminal, where there was only a black
  pane until the page came.
- A page that asks for a passkey or security key (Google's 2-Step
  Verification, for one) no longer stalls: kb can't show Chrome's passkey
  prompt, so it turns the request down at once and the site offers its
  other ways to sign in. Before, the request waited unanswered and the
  page took no clicks, not even on "Try another way". A box over the
  page says so, and for agents the click or open that set it off reports it.

## 0.4.0 — 2026-12-07

- Installing is one command on every OS: the install script on macOS and
  Linux, and on Windows a new PowerShell script (`irm
  https://raw.githubusercontent.com/graiz/kittybrowser/main/install.ps1 |
  iex`) that puts kb in `%LOCALAPPDATA%\Programs\kb` and adds it to the
  PATH.
- The README is short: what kb is, installing, and three steps to use it
  with Claude Code. The keys, terminals, agent commands, configuration and
  troubleshooting moved to docs/USING.md, docs/AGENT-GUIDE.md,
  docs/CONFIGURATION.md and docs/TROUBLESHOOTING.md.
- ASCII mode draws text in its own colour when the page sets it with
  `color-mix()`, `oklch()`, `lab()` or `color()`. Such text was drawn black,
  which on a dark page left it unreadable: the body text of sites built
  with Tailwind 4, for one.
- ASCII mode keeps its letters on long pages. The reader that finds the
  text in view measured every text node in the document, and on a long page
  (a Wikipedia article, an MDN reference) ran out of its 40 ms: kb then drew
  the page's own text as blocks for five seconds and tried again. It now
  passes over the parts of the page far from the window, and has 100 ms.
- `kb ctl ascii` (and the MCP tool `ascii`) lets an agent draw the page in
  characters or in pixels again: `on`, `off`, `blocks` or `letters`, or no
  mode to ask how it is drawn. A headless kb, which has no pane, says so.
- kb runs natively on Windows (#34, by Ranch Hand Robotics): in Windows
  Terminal, which draws pages in sixel, with Edge, Chrome, Chromium or
  Brave. Its data is in `%LOCALAPPDATA%\KittyBrowser` behind an owner-only
  ACL, and `kb ctl`, `kb list` and `kb mcp` reach it through a named pipe
  only the user can open. Releases have a zip for Windows on Intel and ARM,
  and `cargo install kittybrowser` builds it.
- `kb ctl screenshot --out -` writes the PNG to the output, on every OS.
- A smoke test (`KB_SMOKE=1 cargo test --test smoke`) drives a headless kb
  with a real browser; CI runs it on macOS, Linux and Windows.
- `kb bench` no longer has its two JPEG modes (`jpeg 100` and `jpeg 90`,
  pixels by file). kb only ever asks Chrome for PNG frames, so it no longer
  decodes JPEG, and depends on one fewer crate (`zune-jpeg`).
- kb's browser no longer loads extensions. Edge signs kb's profile in to
  the user's account by itself and syncs their extensions into it, and
  those opened pages of their own (Raycast's, Superhuman's), which kb showed
  as extra windows. `KB_EXTENSIONS=1` lets them load.
- kb draws pages in sixel where the terminal has sixel but not kitty
  graphics (Windows Terminal, foot, xterm, mlterm), and inside tmux where
  the terminal has it: each frame whole, so slower, but in pixels, with the
  agent's pointer painted in. Kitty graphics still come first, and
  characters last. `KB_SIXEL=1` draws in sixel anywhere it works. The
  encoder started from the one in #34.
- In WezTerm kb draws in sixel. WezTerm draws kitty images laid over each
  other wrong (icons in fragments, menus see-through) and hung, in every
  window, within seconds of an agent driving kb. Kitty graphics mode in the
  ⋮ menu switches to kitty graphics anyway, with a warning.
- kb runs in terminals without kitty graphics (Terminal.app, xterm, inside
  tmux), drawing each page in characters: the page's text as text, in its
  colours and wrapped where the page wraps it, and pictures in coloured
  blocks, each cell the block and two colours closest to Chrome's pixels.
  kb asks first; before, it said why it couldn't run and stopped. To see a
  page this way in any terminal, choose ASCII mode in the ⋮ menu (under
  Select element), or type `about:ascii` in the address field. To go back,
  the same item offers Exit ASCII mode, or type `about:ascii` again.
- In ASCII mode the page's text is set in the terminal's type: a letter a
  cell and a line a row, with margins, padding, table rows and pictures
  rounded to whole rows. Lines break where the terminal would, text stays
  on the page under it as it scrolls, and a drag selects the letters shown,
  which are drawn the other way round as a terminal shows its selection.
  On Wikipedia 90% of lines sit on the row grid, and on Hacker News all of
  them, against about a third in the page's own type. `about:ascii-type`
  or `KB_ASCII_TYPE=off` keeps the page's own type.
- ASCII mode shows Chinese, Japanese and Korean text, two cells a letter,
  keeps icon fonts' icons (Material Symbols, Font Awesome) as pictures
  rather than their names, and no longer runs words together where the
  page's source breaks a line (`decidedto`). Text under a cookie banner or
  a sticky header is no longer drawn over it, and reading a page's text
  takes up to half as long, so big pages (Stack Overflow) no longer fall
  back to blurry blocks.
- Hovering a picture in ASCII mode shows its alt text beside the mouse, or
  an SVG's title, a `title`, or the label of a button that shows only an
  icon.
- Scrolling with a trackpad follows the finger. Terminals report a trackpad
  as a tick per row, and each tick used to move the page a whole row at
  once, a few times a second; now the page glides on from each tick at the
  finger's speed, a few pixels a frame. Replaying a recorded scroll, the page
  trails the finger by 40 to 60 ms instead of about 85, and stands still in
  under half the frames while the finger moves, instead of 86%. When the
  fingers stop, the page goes on to the end of that row. A mouse wheel's
  notch scrolls as far as it did; spun notch after notch, it may end a row
  further.
- A scroll down no longer shakes the page sideways: the drift across that
  terminals report among a trackpad's ticks down is dropped until the scroll
  is mostly across.
- A terminal that is slow to take what kb draws no longer holds up keys and
  scrolls on their way to the page; when it catches up it gets the latest
  frame.
- Where the terminal reads files (Rex on the same machine), frames are sent
  as moved layers there too, the page's pixels moved where it scrolled and
  only the rest sent, now by file, in place of the changed tiles kb sent
  before.
- Over ssh, a slow scroll no longer makes kb send the whole page again every
  few dozen steps; frames reached the far end in half the time.
- `KB_TRACE=FILE` writes a timeline of scrolling (ticks, scrolls sent,
  frames, bytes), and `tools/scroll/` replays a recorded scroll and scores
  it.
- A popup or a new tab a page opened can be closed with the mouse again:
  the window switcher in the bar has a ✕ (‹ 2/3 › ✕), as a tab does. It
  shows only while there is more than one window, so it never quits kb.
  Since 0.3.0 only Ctrl+W, or Back on the window's first page, closed one.
- The ⋮ menu is grouped as Chrome's is, and offers more: Find in page,
  Close window (when there's one to close) and Zoom, then Select element,
  View source, Network performance and Developer tools (with
  `--devtools`), then Keyboard shortcuts and Quit browser. Each item shows
  its keys.
- Zoom from the menu, as in Chrome's: its Zoom row has − and + around the
  percentage, and they leave the menu open to zoom again; the percentage
  resets it, as Ctrl+0 does (100%, or out until a wide page fits). On the
  row, Left and Right (or − and +) zoom too, and Enter resets. Terminals
  often keep Ctrl+= and Ctrl+- for their own font size, so this may be the
  only way to zoom.

## 0.3.0 — 2026-11-24

- The address field turns orange while an agent drives kb: any command over
  `kb ctl` or MCP lights it, and it goes back 10 seconds after the last.
  Typing in the field shows it as usual; `kb list` doesn't count.
- An orange pointer shows the agent at work on the page: it drifts to where
  the agent clicks, hovers or types, wiggles slowly there between commands,
  and fades away a second after the address field goes back. kb draws it in
  the terminal, over the page, so the page, its screenshots and its HTML
  never see it.
- The bar ends with Chrome's ⋮ menu, in place of ✕ (Alt+F or Alt+E opens
  it from the keyboard): Select element (inspect mode), View source (the
  page's HTML, as it is now, opened in `$EDITOR` in the pane, as git opens
  one for a commit message), Network performance (when the page's first
  byte came, when it was ready and loaded, its requests and bytes, and its
  slowest requests), and Quit browser, which asks first in a dialog like
  a page's confirm, as Ctrl+W on the last window does now too. A popup
  is closed with Ctrl+W, or Back on its first page. The window switcher now
  comes before the badge, so a download's progress sits next to ⋮.
- `kb ctl pick` asks the user to point at an element: kb goes into inspect
  mode in the pane, the user clicks the element they mean, and the agent
  gets its selector, size, styles and text. The skill tells agents to ask
  for a pick rather than guess a selector from the user's words. The page
  gets no click; Esc cancels; it waits up to a minute.
- The selector inspect mode and `pick` give for an element is the sturdiest
  that matches it alone: its id, a test id, name or label, a link's address,
  or class names a person wrote, on it or a close ancestor, before falling
  back to its position. Ids and classes a build made (React's `:r3:`,
  `css-9l1wwj`) are skipped. A link, or anything in one, also gets a `link`
  line with where it goes.
- `storage` only reads, and clearing is its own command, `clear-storage`,
  so an MCP client can allow one and ask before the other. `storage --clear`
  fails and names the new command.
- `kb mcp serve --read-only` offers only the tools that read the page and
  refuses calls to the rest; `--tools A,B,...` offers only those named,
  failing to start on a name that isn't a tool. They go in any order with
  `-i NAME`, and `--read-only` wins. Every MCP tool carries `readOnlyHint`
  and `destructiveHint` annotations and a title, so a client can skip asking
  before reading and ask before a click, typing, `eval`, `clear-storage` or
  `quit`.
- A page stuck in a script that never yields no longer leaves kb unable to
  leave it. `status` answered "kb dropped the command unanswered" after
  30 s, and `open` and `reload` never got the page to go, until kb was
  restarted. Now `status` answers after 5 s, without the title, saying the
  page isn't answering; and `open`, `reload`, `back` and `forward` stop the
  script after 5 s, leave the page, and say they did.
- A page's `alert`, `confirm`, `prompt` and "Leave site?" dialogs are asked
  in the pane, as Chrome asks them, when the user set them off: a window
  over the page with the page's host, its message, and Cancel and OK. Enter
  accepts, Esc cancels. Dialogs an agent's command sets off are still
  answered at once; while one waits for the user, commands that need its
  page fail and say so, and `status` and `window` name it. `kb ctl dialog ask` goes back to asking after
  `dialog accept` or `dismiss`.
- A file field the user clicks opens a file chooser in the pane: places on
  the left, the folder's files as `ls -la` lists them, and a File name field
  that follows the selection, takes a typed path, and completes with Tab.
  Space or Ctrl+click marks several files. It names the computer the files
  come from, which over ssh isn't the user's own. Agents can't see or drive
  it.
- Files that look like keys, passwords or sign-ins are refused to
  `kb ctl upload`, and the file chooser asks the user a second time before
  sending one.
- `~/.kittybrowser`, which holds sign-ins, history and the control socket,
  is made readable only by you, and one an earlier kb left open to others
  is tightened, as is the control socket. A link in its place is followed,
  as ssh follows one at `~/.ssh`, but the folder must be yours; run with
  `sudo` and HOME kept, kb uses yours. On a filesystem that holds no Unix
  modes kb runs as before, and `kb doctor` says the folder isn't private.
- Frames passed to the terminal by file go in a private folder with a name
  no one can guess, made once per run and removed as kb quits, not under a
  predictable name in the shared temporary directory. A kb that was killed
  leaves its folder; the next kb to start removes it once it has sat
  unchanged for ten minutes.
- `kb ctl screenshot` saves to a folder of your own in the temporary
  directory (`kb-screenshots-UID`), readable only by you, rather than
  straight into the temporary directory, which on Linux is shared. The
  system still clears old ones. `--out` writes as before, as `cp` would;
  when the image goes to a pipe, a device or `kb ctl`'s own output
  (`--out /dev/stdout > shot.png`), no path is printed into it.
- Text from a page (titles, page text, console messages, `eval` results,
  errors) is printed by `kb ctl`, `kb list` and kb's errors with its control
  characters shown as �, so a page can't retitle your terminal or write its
  clipboard through them. The address, find and inspect boxes drop them.
- Downloads are reported by the command that caused them, with where the
  file was saved: `downloaded report.pdf (240 KB) to ~/Downloads/report.pdf`.
  They go where Chrome would put them, numbered when a name repeats. While
  one runs, the bar shows `Downloading 4.2 of 20 MB` and `kb ctl status`
  says how far it has come; `kb ctl console` records each one that
  finished. When one ends, the bar says `Saved report.pdf to ~/Downloads`,
  or that it failed, as Chrome's download bubble does, so a small file
  saved between redraws isn't missed. `kb ctl open` on a file to download says so rather than failing
  with `net::ERR_ABORTED`. Quitting cancels downloads still running, so no
  part of a file is left behind.
- `kb ctl click` on a link whose text wraps onto two lines clicks the
  link's text. It used to click the middle of the link's box, which can be
  empty space beside the text, miss, and still answer `clicked`. A click
  whose point lands on empty space around an element now fails and says
  so.
- `kb ctl upload` given something other than a file field sets the files of
  the field it belongs to, without clicking: the field a label is for, the
  one inside a button, or the one in a close ancestor within its form. It
  clicks and answers the file chooser only when no field belongs to the
  element, so a wrong selector no longer clicks a button that does
  something else. The answer names the field and how it was found.
- `kb ctl upload` reports the files it sent, with their sizes on disk.
  Before, it read the field back, and a page that takes the files in its
  change handler and empties the field was reported as given no files; now
  kb says the page cleared the field.
- The logo on a blank kb holds still, and spins only while a page loads,
  until that page is drawn. Before, it spun for 12 seconds whether or not
  anything was loading, then stopped with the light parked on its ring;
  at rest it now shows the plain logo.
- The cursor stays in the address field while the logo shows. Each frame of
  the logo left it beside the logo until the bar was next drawn, so it
  jumped back and forth.

## 0.2.0 — 2026-11-21

- The first release with prebuilt kbs for macOS and Linux, on ARM and
  Intel: `brew install graiz/tap/kittybrowser`, the install script, or
  `cargo install kittybrowser` from crates.io. Only `cargo install` needs
  Rust.
- `kb --name NAME` starts a kb that answers to `kb ctl -i NAME` and keeps
  its cookies in a profile of its own (`~/.kittybrowser/profiles/NAME`),
  whatever other kbs are running, so a site signed in to there stays signed
  in after a restart. A second kb with the same name is refused. `kb list`
  shows named kbs. `KB_SOCKET`, which shared the first kb's profile, is gone.
- `kb mcp serve -i NAME` drives that kb only, and its instructions say so.
  MCP number parameters (`timeout`, `limit`, `count`, `number`) are typed as
  numbers and honoured; before, `{"timeout": 2}` was silently read as 10.
- `kb ctl upload SELECTOR FILE...` chooses files for a file field, or clicks
  a button and answers the file chooser it opens, and reports the files as
  the page sees them. A click that opens a chooser says so.
- `kb ctl window` lists the windows a page opened, and `window N` shows one
  without closing the others.
- Selectors reach into an iframe from the same site with `iframe >>> sel`.
  A click that lands inside a frame no longer counts as missed, which made
  kb click the frame a second time by script.
- `KB_HEADLESS_IDLE=0` keeps a headless kb running until told to quit.
- When Chrome doesn't answer within 20 s of starting, or a headless kb's
  first page never starts to load, kb stops and says why (on macOS, it can
  be waiting for the keychain) rather than leave every command to time out
  after 70 s. A
  command Chrome never answers fails after 30 s, saying so.
- A socket path too long for Unix (a long `HOME`) is refused with a clear
  message. kb's profiles are readable only by the user (0700). A quitting kb
  frees its number or name at once, and a kb that can't read the terminal
  size no longer leaves its socket behind.

- An Intel build of kb on Apple Silicon starts Chrome natively. It used to
  start it under Rosetta as well, where JavaScript ran about six times
  slower, and a page that works hard in script could hold the page's thread
  until kb's commands timed out. The client hints now give the machine's
  architecture rather than kb's build's, and `kb doctor` notes an Intel
  build.
- Scrolling follows the trackpad: each wheel tick the terminal sends moves
  the page one row of the pane, rather than 60 CSS pixels, which made a
  trackpad several times too fast. A mouse wheel moves as many rows a notch
  as the terminal's own scrollback, and a burst of ticks reaches the page
  as one scroll.
- In Rex, `kb ctl` and `kb mcp serve` without `-i` go to the kb in the
  caller's Rex session, not the lowest-numbered, which was often the user's
  own elsewhere. Several there is an error that lists them.
- `kb --headless URL` runs kb in the background without a pane, driven by
  `kb ctl` alone, with the same profile and commands. It prints its id,
  `kb ctl -i ID quit` stops it (and quits any kb), and it stops by itself
  after ten minutes without a command (`KB_HEADLESS_IDLE`). The skill has
  agents finish this way when the user closes their pane to get it out of
  the way. It answers once the first page has loaded, as `kb ctl open`
  does, or after 15 seconds if the page is slow.
- `kb ctl console --all` heads only the pages that logged something.
- `kb ctl viewport WIDTH` lays the page out at that width and as tall as
  fills the pane, rather than shrinking it into the top of the pane.
- Each kb has an id as well as a number (`3-a7f2`), shown by `kb list` and
  `status` and printed by `kb --headless`. `kb ctl -i ID` reaches that kb
  only: once it closes, its number passes to the next kb to start, but its
  id stops working, so an agent can't drive someone else's kb by mistake.
- `kb ctl` shows a command's help with `--help` anywhere; `back` on a
  popup answers once it has closed; `text --section` finds a heading by its
  words, whatever the punctuation.
- `kb ctl wait` refuses an empty `--text`, which passed at once, and
  `--visible` waits for the element to take up room; `status` says how many
  windows are open.
- Sign-in popups work ("Continue with Google" and the like): a window a
  page opens is shown over it, and when it closes the page is shown again,
  signed in. Before, kb loaded it in place of the page, which then never
  heard back. With more than one window open, the bar shows "‹ 2/3 ›" to
  switch between them, as do Ctrl+Tab and Ctrl+PageDown (Ctrl+Shift+Tab,
  Ctrl+PageUp back); ✕, Ctrl+W, or Back on a window's first page, closes
  the one shown.
- The logo no longer covers the help on a blank page, and the help's keys
  line up however long they are.
- Fewer captchas: navigator.webdriver is false, the client hints
  (Sec-CH-UA) name the browser and system, and pages see a real screen
  and a window bigger than themselves.
- A ✕ at the right of the bar quits, after asking "Quit KittyBrowser?"
  (Yes or Enter, No or Esc).
- `kb doctor` checks the terminal (asking it directly whether it draws kitty
  graphics), tmux, screen and Zellij, Chrome, the data folder, the agent
  skill and the MCP server, and says what to fix.
- kb asks the terminal when it starts, and in one without the kitty
  graphics protocol (Terminal, iTerm2, tmux, screen, Zellij), or with no
  Chrome, says why and where kb runs instead of showing a blank pane
  (`KB_FORCE=1` skips the terminal's question).
- Prebuilt kb for macOS and Linux (Intel and ARM) on each release, and
  `install.sh`, so installing doesn't need Rust once a release is out.
- Copy: Cmd+C or Ctrl+C copies the selection, or the address while editing
  it, to the system clipboard through the terminal; what pages copy
  themselves (copy buttons) goes there too.
- The bar follows the terminal's colours, and pages are told you prefer
  dark mode when the terminal is dark (`--dark`, `--light`, and
  `kb ctl scheme` override it).
- The mouse pointer changes shape over links, text and controls.
- The mouse's back and forward buttons go back and forward.
- Key bindings can be changed in `~/.kittybrowser/keys`; `kb keys` lists them.
- Inspect mode (Ctrl+Shift+C): outline elements under the mouse, click one
  for its selector, size and styles; the selector is copied.
- Chrome DevTools on F12, with `kb --devtools`.
- Function keys reach the page, and `kb ctl press F5` works.
- Much faster over ssh: when the terminal can't read kb's files, only what
  moved or changed is sent. A scroll step went from 1.1 MB to about 5 KB and
  155 to 109 ms, a keystroke from 1.1 MB to a few KB and 110 to 72 ms.
- Pages no longer come out cropped and stretched on a Mac whose display is
  asleep, where Chrome cut frames to its headless window.
- Frames are decoded faster (base64), which helps locally too.
- `kb bench` has a typing scene (`--scene type`), `--modes`, the bytes sent
  to the terminal, and `KB_BENCH_DUMP` and `KB_BENCH_HOLD` for looking at
  frames.
- `kb list`, `kb ctl` and the other subcommands exit quietly when their
  output is cut short (`kb list | head`), rather than panicking.

## 0.1.0

The first version.

- A browser in a terminal pane: headless Chrome drawn with the kitty graphics
  protocol, with the mouse and keyboard, an address bar with completion from
  history, back and forward, find, zoom, and a persistent profile.
- Several kbs at once, one per pane, listed by `kb list`.
- Fast drawing: frames handed to the terminal by file where it's accepted,
  only changed blocks redrawn, and frames paced when the page is idle;
  `kb bench` to measure it.
- `kb ctl`, to drive a running kb from another program: navigation, reading
  (`outline`, `text --section`, `find`, `links`, `tables`, `images`),
  actions (`click`, `type`, `select`, `press`, `wait`, ...), and debugging
  (`console`, `network`, `check`, `style --why`, `box`, `listeners`,
  `storage`, `throttle`, `viewport`, `screenshot`).
- The same commands as an MCP server, off until `kb mcp on`.
- An agent skill, installed with `kb skill install`.
