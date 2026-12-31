# Using kb

The keys, what kb keeps where, which terminals draw what, and notes for
each OS. For getting started, see the [README](../README.md).

## Opening pages

```sh
kb                     # start with the address field focused
kb example.com         # open a page
kb rust traits         # anything that isn't an address is a web search
kb ./page.html         # a local file
```

The top row holds back, forward and reload buttons and the address field; the
page fills the rest of the pane. The mouse works on both: click the buttons,
click the address to edit it, and click, drag and scroll the page.

| Key | Does |
| --- | --- |
| Cmd+L or Ctrl+L | Edit the address (it starts selected, so typing replaces it) |
| Enter / Esc | Go to the address / cancel the edit |
| Right, End | Accept the suggested completion (Backspace rejects it) |
| Cmd+F or Ctrl+F | Find on the page. Enter and Shift+Enter (or Cmd+G, Shift+Cmd+G) go to the next and previous match; Esc closes |
| Ctrl+[ and Ctrl+], or Alt+Left and Alt+Right | Back, forward |
| Cmd+R or Ctrl+R | Reload |
| Cmd+C or Ctrl+C | Copy the selection (or the address while editing it) to the system clipboard |
| Ctrl+Shift+C or Cmd+Shift+C | Inspect: hover to outline elements, click one for its selector, size and styles |
| Alt+F or Alt+E, or ⋮ in the bar | The menu: Find in page; Close window, when there's one to close; Zoom (− and + step it with the menu left open, the percentage resets it; Left, Right and Enter on the row); Select element (inspect), View source (the page's HTML in `$EDITOR`), Network performance (the slowest requests and load times), Developer tools (with `--devtools`); Keyboard shortcuts, Quit browser |
| Right-click on the page | A menu for what is under the mouse. The page: Back, Forward, Reload, copy its address, open it in your default browser, View source. A link or an image: open it in a new window, copy its address, or copy it as Markdown; a link also opens in your default browser. Copy and Search the web, when text is selected. On a Mac, a misspelled word in a text field: suggestions to replace it with. Copy selector and Inspect, for the element clicked. A site with a menu of its own shows that instead; Alt+right-click shows kb's anyway. Some terminals keep these clicks for themselves |
| F12, Ctrl+Shift+I or Cmd+Alt+I | Open Chrome DevTools for the page (start kb with `--devtools`) |
| Ctrl+= and Ctrl+- | Zoom in and out; the zoom shows at the right of the bar |
| Ctrl+0 | Zoom to 100%, or out until a page too wide for the pane fits |
| Ctrl+/ | Help: the keys, and the page, zoom, viewport and pane sizes |
| Ctrl+Tab, Ctrl+PageDown | Next window: a popup or a new tab a page opened (‹ › in the bar) |
| Ctrl+Shift+Tab, Ctrl+PageUp | Previous window |
| Ctrl+W | Close the window shown (✕ beside ‹ › in the bar); on the last one, ask to quit |
| Ctrl+Q | Quit (Quit browser in the ⋮ menu asks first) |

Every other key goes to the page. The mouse's back and forward buttons go
back and forward. `kb keys` lists the bindings; change them in
`~/.kittybrowser/keys`, one per line (`ctrl+shift+i devtools`, or
`alt+left none` to let the page have a key), and running kbs pick up the
change at once.

- **Command keys** need a terminal with the kitty keyboard protocol that
  doesn't keep them for itself. In Rex, Cmd+F, Cmd+G and Cmd+R are Rex's own,
  so use Ctrl+F, Ctrl+G and Ctrl+R there. Ctrl+[ and Ctrl+] also need the
  protocol.
- **Address completion** comes from pages you have visited, kept in
  `~/.kittybrowser/history`. Nothing you type is sent to a suggestion
  service.
- **Cookies and logins** are kept in `~/.kittybrowser/profile`, separate from
  your everyday Chrome.
- **Several kbs** can run at once, one per pane, and `kb list` numbers them.
  Chrome won't share a profile, so the second and later ones have their own
  cookies (`profile-2`, ...); history is shared.
- **A named kb**, `kb --name work`, answers to `kb ctl -i work` and always
  keeps its cookies in `~/.kittybrowser/profiles/work`, however many other
  kbs are running: sign in there once and it stays signed in.
- **Copying** goes through the terminal (OSC 52), so it reaches your
  clipboard even over SSH. It catches what pages copy themselves, such as a
  code block's copy button.
- **Colours:** the bar takes the terminal's colours, and pages are told you
  prefer dark mode when the terminal's background is dark. `--dark` or
  `--light` overrides that.
- **The mouse pointer** changes over links, text and controls, in terminals
  that support it (kitty, Ghostty).
- **Popups**, such as a sign-in window, are shown over the page; ‹ › in the
  bar switch between open windows, and ✕ beside them (or Ctrl+W) closes the
  one shown.
- **Downloads** go where Chrome puts them, usually `~/Downloads`, and the
  bar shows how far one has come while it runs.
- **Zoom** reflows the page as in a desktop browser. Zoomed in, text is a
  little soft, because Chrome renders at 100% and the image is enlarged.

## Terminals

| Terminal | kb draws pages in |
| --- | --- |
| [Ghostty](https://ghostty.org), [kitty](https://sw.kovidgoyal.net/kitty), [Rex](https://www.superlogical.com) | Pixels, with kitty graphics: the fastest |
| [WezTerm](https://wezterm.org), [Windows Terminal](https://aka.ms/terminal) 1.22+, foot, xterm, mlterm, and tmux in a terminal that has sixel | Pixels, with sixel: each frame whole, so slower |
| Terminal.app, screen, Zellij | Characters (ASCII mode) |

kb asks the terminal what it can draw when it starts, and `kb doctor` says
what it found. Where the terminal draws neither, kb offers ASCII mode: the
page's text as text, set in the terminal's own type, and pictures in
coloured blocks; hovering a picture shows its alt text. To try ASCII mode
anywhere, choose it in the ⋮ menu, type `about:ascii` in the address field,
start kb with `KB_ASCII=1`, or have an agent run `kb ctl ascii on`; the same
places turn it off. `about:ascii-type` switches between the terminal's type
and the page's own.

WezTerm has kitty graphics too, but draws overlapping kitty images wrong and
slows down until it hangs, so kb uses sixel there (Kitty graphics mode in
the ⋮ menu tries them anyway). kb knows WezTerm by `TERM_PROGRAM`, which ssh
doesn't pass on, so over ssh start kb with `KB_SIXEL=1`.

## Notes for each OS

### macOS

On a non-retina display, start kb with `--scale 1`.

### Linux

kb looks for `google-chrome`, `google-chrome-stable`, `chromium`,
`chromium-browser`, `microsoft-edge` and `brave-browser` on your `PATH`; set
`KB_CHROME=/path/to/browser` for anything else. On a HiDPI screen, start kb
with `--scale 2`. Linux builds cleanly but has had little use, so please
open an issue with what you find.

### Windows

kb runs natively on Windows 11, without WSL, in Windows Terminal 1.22 or
later, with Edge, Chrome, Chromium or Brave. Support is new: CI builds and
tests it with a real browser, but it hasn't had the daily use the Mac has.

kb keeps its profiles and settings in `%LOCALAPPDATA%\KittyBrowser`, which
only you can open (an owner-only ACL), and `kb ctl`, `kb list` and `kb mcp`
reach a kb through a named pipe that only you can open and nothing on the
network can. Screenshots without `--out` go in a `screenshots` folder there.
View source opens Notepad unless `VISUAL` or `EDITOR` names
another editor. Windows Terminal keeps some keys for itself (Ctrl+Tab,
Ctrl+Shift+C); change its bindings, or kb's in
`%LOCALAPPDATA%\KittyBrowser\keys`.
