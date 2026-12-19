//! The event loop: owns the terminal, the engine, and the UI state.
//!
//! Loop: wait for input or a message from the engine; update state; draw
//! only what changed. Row 1 is the top bar, the page image fills the rest.

use crate::control::{self, Output, Request};
use crate::devtools::{Asking, Devtools, Page};
use crate::dialog::{self, Dialog, Kind};
use crate::engine::chrome::{self, Chrome, PageEvent};
use crate::history::History;
use crate::keys::{Action, Bindings};
use crate::menu::{self, Menu};
use crate::picker::{self, Picker};
use crate::term::ascii::{AsciiPage, Style, Text};
use crate::term::cursor::{self, AgentCursor};
use crate::term::input::{Button, Event, Key, KeyCode, Mouse, MouseKind, Parser};
use crate::term::page::{PageImage, Route};
use crate::term::sixel::SixelPage;
use crate::term::size::{self, Window};
use crate::term::{self, graphics, Graphics, Support};
use crate::ui::{self, AddressBar, Edit, Hit};
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub struct Options {
    pub url: Option<String>,
    /// Device pixels per CSS pixel.
    pub scale: f64,
    /// Whether `scale` was given (--scale); if not, it is worked out from
    /// the terminal's cells.
    pub scale_given: bool,
    /// Serve Chrome DevTools on a local port, for `devtools` (F12).
    pub devtools: bool,
    /// Tell pages to use a dark (true) or light colour scheme, rather than
    /// following the terminal's background.
    pub dark: Option<bool>,
    /// The name given with --name: the kb answers to it, and keeps its own
    /// profile, rather than taking a number.
    pub name: Option<String>,
}

/// How long a note in the bar stays.
const NOTICE: Duration = Duration::from_millis(2500);
/// How long the word that a passkey was turned down stays over the page.
/// It needs no answer, and an agent driving kb shouldn't wait on one.
const PASSKEY_SHOWN: Duration = Duration::from_secs(10);
/// How old the shadow's copy of the page may get while the page moves
/// under a box: its colour, darkened, changes too little to see sooner.
const SHADE_AGE: Duration = Duration::from_millis(500);

/// Find the element under a point and the pointer it calls for, as CSS
/// names it: what the page asks for, or where it says `auto`, a text cursor
/// over text and fields and an arrow elsewhere. With `tips`, after a
/// newline, what the page says of what is there that a picture drawn in
/// characters can't: a picture's alt text, an SVG's title or label, a
/// `title`, or the label of a button or link that shows only an icon.
const POINTER: &str = "((x, y, tips) => { let e = document.elementFromPoint(x, y); \
  while (e && e.shadowRoot) { const i = e.shadowRoot.elementFromPoint(x, y); if (!i || i === e) break; e = i; } \
  if (!e) return 'default'; \
  const said = v => (v || '').replace(/\\s+/g, ' ').trim().slice(0, 300); \
  const tip = () => { for (const h of document.elementsFromPoint(x, y).slice(0, 8)) \
    for (let el = h, k = 0; el && k < 4; el = el.parentElement, k++) { \
      if (el.matches('img, area, input[type=image]') && said(el.alt)) return said(el.alt); \
      if (el.localName === 'svg') { const t = el.querySelector(':scope > title'); \
        if (said(t && t.textContent) || said(el.getAttribute('aria-label'))) return said(t && t.textContent) || said(el.getAttribute('aria-label')); } \
      if (said(el.getAttribute('title'))) return said(el.getAttribute('title')); \
      if (el.matches('a, button, [role=button]') && !said(el.textContent) && said(el.getAttribute('aria-label'))) return said(el.getAttribute('aria-label')); } \
    return ''; }; \
  const shape = (() => { \
  const c = getComputedStyle(e).cursor.split(',').pop().trim(); \
  if (c !== 'auto') return c; \
  if (e.isContentEditable || e.matches('textarea, input:not([type=button], [type=submit], [type=reset], \
    [type=checkbox], [type=radio], [type=range], [type=color], [type=file], [type=image])')) return 'text'; \
  const r = document.caretRangeFromPoint && document.caretRangeFromPoint(x, y); \
  if (r && r.startContainer.nodeType === 3) { const t = document.createRange(); t.selectNodeContents(r.startContainer); \
    for (const b of t.getClientRects()) if (x >= b.left && x <= b.right && y >= b.top && y <= b.bottom) return 'text'; } \
  return 'default'; })(); \
  const said_there = tips ? tip() : ''; \
  return said_there ? shape + '\\n' + said_there : shape; })";

/// The pointer shapes terminals know, by their CSS names.
const POINTERS: &[&str] = &[
    "default",
    "context-menu",
    "help",
    "pointer",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "e-resize",
    "n-resize",
    "ne-resize",
    "nw-resize",
    "s-resize",
    "se-resize",
    "sw-resize",
    "w-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "col-resize",
    "row-resize",
    "all-scroll",
    "zoom-in",
    "zoom-out",
];

/// Inspect mode: outline the element under a point the way Chrome's
/// inspector does (margin, border, padding and content, with a label), and
/// remember it as the one a click would pick. Drawn into the page, in a
/// layer that ignores the mouse.
const HOVER: &str = "((x, y) => { let e = document.elementFromPoint(x, y); \
  while (e && e.shadowRoot) { const i = e.shadowRoot.elementFromPoint(x, y); if (!i || i === e) break; e = i; } \
  let root = document.getElementById('__kb_inspect'); \
  if (!root) { root = document.createElement('div'); root.id = '__kb_inspect'; \
    root.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647'; \
    for (let i = 0; i < 5; i++) root.appendChild(document.createElement('div')); \
    document.documentElement.appendChild(root); } \
  if (!e || root.contains(e)) return; \
  globalThis.__kbInspected = e; \
  const r = e.getBoundingClientRect(), s = getComputedStyle(e), n = v => Math.max(0, parseFloat(v) || 0); \
  const sides = what => ['Top', 'Right', 'Bottom', 'Left'].map(k => n(s[what.replace('*', k)])); \
  const m = sides('margin*'), b = sides('border*Width'), p = sides('padding*'); \
  const [margin, border, padding, content, label] = root.children; \
  const layer = (el, left, top, w, h, edge, color) => { el.style.cssText = 'position:fixed;box-sizing:content-box;' + \
    'left:' + left + 'px;top:' + top + 'px;width:' + Math.max(0, w) + 'px;height:' + Math.max(0, h) + 'px;' + \
    'border-style:solid;border-color:' + color + ';border-width:' + edge.map(v => v + 'px').join(' '); }; \
  layer(margin, r.left - m[3], r.top - m[0], r.width, r.height, m, 'rgba(246,178,107,.66)'); \
  layer(border, r.left, r.top, r.width - b[1] - b[3], r.height - b[0] - b[2], b, 'rgba(255,229,153,.66)'); \
  layer(padding, r.left + b[3], r.top + b[0], r.width - b[1] - b[3] - p[1] - p[3], r.height - b[0] - b[2] - p[0] - p[2], p, 'rgba(147,196,125,.55)'); \
  layer(content, r.left + b[3] + p[3], r.top + b[0] + p[0], r.width - b[1] - b[3] - p[1] - p[3], r.height - b[0] - b[2] - p[0] - p[2], [0, 0, 0, 0], 'transparent'); \
  content.style.background = 'rgba(111,168,220,.66)'; \
  const name = e.localName + (e.id ? '#' + e.id : '') + [...e.classList].slice(0, 3).map(c => '.' + c).join(''); \
  label.textContent = name + '  ' + Math.round(r.width) + ' × ' + Math.round(r.height); \
  const top = r.top - m[0] > 24 ? r.top - m[0] - 22 : Math.min(innerHeight - 22, r.bottom + m[2] + 4); \
  label.style.cssText = 'position:fixed;left:' + Math.max(0, Math.min(r.left, innerWidth - 200)) + 'px;top:' + top + 'px;' + \
    'background:#202124;color:#e8eaed;font:12px/20px ui-monospace,Menlo,monospace;padding:0 6px;border-radius:3px;' + \
    'white-space:nowrap;max-width:90vw;overflow:hidden;text-overflow:ellipsis'; })";

/// Take inspect mode's outline off the page.
const UNHOVER: &str = "document.getElementById('__kb_inspect')?.remove(); delete globalThis.__kbInspected;";

/// Describe the element inspected, as lines for a box: what it is, a
/// selector for it, its box and its main styles, and where it links to.
///
/// The selector is the sturdiest one that matches it alone: its own id,
/// then attributes people put there to find it (test ids, names, labels, a
/// link's address), then class names a person wrote; failing those, one of
/// them on a close ancestor with the element's own; only then its position
/// below the nearest ancestor that has one. Names a build made (React's `:r3:`, hashes such as
/// `css-9l1wwj`) are skipped, as they change with the next build.
const DESCRIBE: &str = r#"(function() { const el = this, s = getComputedStyle(el), r = el.getBoundingClientRect(), n = Math.round;
  const name = el.localName + (el.id ? '#' + el.id : '') + [...el.classList].map(c => '.' + c).join('');
  const one = sel => { try { return document.querySelectorAll(sel).length === 1; } catch (e) { return false; } };
  const quoted = v => '"' + v.replace(/\\/g, '\\\\').replace(/"/g, '\\"') + '"';
  const madeId = v => /^:|\d{4,}|^[0-9a-f-]{8,}$/i.test(v) || /[a-z]\d[a-z]|\d[a-z]\d/i.test(v);
  const madeClass = v => /^(css|sc|jsx|emotion|svelte|tw)-/.test(v) || /[a-z]\d|\d[a-z]/i.test(v);
  const own = e => { const tag = e.localName, out = [];
    if (e.id && !madeId(e.id)) out.push('#' + CSS.escape(e.id));
    for (const a of ['data-testid', 'data-test', 'data-test-id', 'data-qa', 'data-cy', 'name', 'aria-label', 'alt', 'title']) {
      const v = e.getAttribute(a); if (v && v.length < 80) out.push(tag + '[' + a + '=' + quoted(v) + ']'); }
    const href = tag === 'a' && e.getAttribute('href');
    if (href && href.length < 200) out.push('a[href=' + quoted(href) + ']');
    const classes = [...e.classList].filter(c => !madeClass(c)).slice(0, 2);
    if (classes.length) out.push(tag + classes.map(c => '.' + CSS.escape(c)).join(''));
    return out; };
  let selector = own(el).find(one);
  for (let up = el.parentElement, depth = 0; !selector && up && up !== document.documentElement && depth < 8; up = up.parentElement, depth++)
    for (const a of own(up).filter(one)) { selector = [...own(el), el.localName].map(b => a + ' ' + b).find(one); if (selector) break; }
  if (!selector) { const path = [];
    for (let e = el; e && e.nodeType === 1; e = e.parentElement) {
      const named = e !== el && own(e).find(one);
      if (named) { path.unshift(named); break; }
      const same = e.parentElement ? [...e.parentElement.children].filter(c => c.localName === e.localName) : [];
      path.unshift(e.localName + (same.length > 1 ? ':nth-of-type(' + (same.indexOf(e) + 1) + ')' : ''));
      if (e.localName === 'body') break; }
    selector = path.join(' > '); }
  const text = (el.innerText || el.value || '').replace(/\s+/g, ' ').trim();
  const lines = ['\u0002' + name, 'selector  ' + selector,
    'size      ' + n(r.width) + 'x' + n(r.height) + ' at ' + n(r.left + scrollX) + ',' + n(r.top + scrollY),
    'display   ' + s.display + (s.position !== 'static' ? ', position ' + s.position : ''),
    'font      ' + s.fontSize + ' ' + s.fontWeight + ' ' + s.fontFamily.split(',')[0],
    'color     ' + s.color + ' on ' + s.backgroundColor,
    'margin    ' + s.margin, 'padding   ' + s.padding];
  if (text) lines.push('text      ' + (text.length > 60 ? text.slice(0, 60) + '…' : text));
  const link = el.closest('a[href]');
  if (link) lines.push('link      ' + link.href);
  return {lines, selector}; }).call(globalThis.__kbInspected)"#;

/// How long the address field stays orange after an agent's last command.
const DRIVEN: Duration = Duration::from_secs(10);
/// In sixel the whole frame is sent again to move the agent's pointer, so
/// it moves at most ten times a second, not thirty, and only while it is
/// on its way somewhere or fading.
const SIXEL_POINTER_GAP: Duration = Duration::from_millis(100);

/// How long `kb ctl pick` waits for the user: at most a minute, so that the
/// answer comes before `kb ctl` stops waiting for it.
const PICK_WAIT: f64 = 60.0;

/// `kb ctl pick --timeout`, in seconds.
fn pick_timeout(seconds: Option<&str>) -> Result<Duration, String> {
    let seconds = match seconds {
        Some(seconds) => {
            seconds.parse::<f64>().ok().filter(|s| *s > 0.0).ok_or("--timeout needs a number of seconds")?
        }
        None => PICK_WAIT,
    };
    Ok(Duration::from_secs_f64(seconds.min(PICK_WAIT)))
}

/// The answer to `kb ctl pick`: the element's details as inspect mode
/// shows them, its name first.
fn picked(lines: &[String]) -> String {
    let lines: Vec<String> = lines
        .iter()
        .map(|line| match line.strip_prefix('\u{2}') {
            Some(name) => format!("picked {name}"),
            None => line.clone(),
        })
        .collect();
    lines.join("\n")
}

/// Set while an editor has the terminal, so that the input thread leaves
/// the keys typed to it alone.
static INPUT_PAUSED: AtomicBool = AtomicBool::new(false);
/// Answers to status requests the input thread has read, in all.
static ANSWERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The page's HTML as it is now, with its doctype, for View source.
const SOURCE: &str = "(document.doctype ? new XMLSerializer().serializeToString(document.doctype) + '\\n' : '') + \
  document.documentElement.outerHTML";

/// The page's timings, from its own Performance API, for Network
/// performance: when its first byte came, when the DOM was ready and when
/// it loaded (0 for not yet), in milliseconds from the start, and each
/// resource's time and bytes over the network.
const TIMINGS: &str = "(() => { const nav = performance.getEntriesByType('navigation')[0]; \
  const resources = performance.getEntriesByType('resource').map(r => ({url: r.name, kind: r.initiatorType, \
    ms: r.duration, bytes: r.transferSize})); \
  return {first_byte: nav ? nav.responseStart : 0, ready: nav ? nav.domContentLoadedEventEnd : 0, \
    load: nav ? nav.loadEventEnd : 0, bytes: nav ? nav.transferSize : 0, resources}; })()";

/// The slowest requests the network box lists.
const SLOWEST: usize = 12;

/// The lines of the network box, from `TIMINGS`, with `failed` requests
/// counted by kb: the page's milestones, its totals, and its slowest
/// requests.
fn network_lines(timings: &serde_json::Value, failed: usize) -> Vec<String> {
    let number = |value: &serde_json::Value| value.as_f64().unwrap_or(0.0);
    let seconds = |ms: f64| format!("{:.2} s", ms / 1000.0);
    let mut lines = vec![format!("{}Network performance", ui::TITLE_LINE)];
    let milestone =
        |name: &str, ms: f64| format!("{name} {}", if ms > 0.0 { seconds(ms) } else { "not yet".to_owned() });
    lines.push(
        [
            milestone("first byte", number(&timings["first_byte"])),
            milestone("DOM ready", number(&timings["ready"])),
            milestone("loaded", number(&timings["load"])),
        ]
        .join(" · "),
    );
    let mut resources: Vec<&serde_json::Value> = timings["resources"].as_array().into_iter().flatten().collect();
    let bytes = number(&timings["bytes"]) + resources.iter().map(|r| number(&r["bytes"])).sum::<f64>();
    let mut totals =
        format!("{} requests · {} over the network", resources.len() + 1, crate::downloads::size(bytes as u64));
    if failed > 0 {
        let _ = std::fmt::Write::write_fmt(&mut totals, format_args!(" · {failed} failed"));
    }
    lines.push(totals);
    if !resources.is_empty() {
        resources.sort_by(|a, b| number(&b["ms"]).total_cmp(&number(&a["ms"])));
        lines.push(String::new());
        lines.push("\tSlowest first (time, bytes, kind, address)".to_owned());
        for resource in resources.iter().take(SLOWEST) {
            // Nothing counted: from the cache, or another site that keeps
            // its sizes to itself.
            let size = match number(&resource["bytes"]) as u64 {
                0 => "–".to_owned(),
                bytes => crate::downloads::size(bytes),
            };
            let url = resource["url"].as_str().unwrap_or("");
            let url = url.split_once("://").map_or(url, |(_, rest)| rest);
            let kind = resource["kind"].as_str().unwrap_or("");
            lines.push(format!("{:>7}  {size:>8}  {kind:<6}  {url}", seconds(number(&resource["ms"]))));
        }
        if resources.len() > SLOWEST {
            lines.push(format!("\t…and {} more", resources.len() - SLOWEST));
        }
    }
    lines.push(String::new());
    lines.push("\tkb ctl network lists every request. Any key closes this.".to_owned());
    lines
}

/// A file name for a page's source, from its host: example.com.html.
fn source_name(url: &str) -> String {
    let host: String = ui::host_of(url)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect();
    let host = host.trim_matches('.');
    format!("{}.html", if host.is_empty() { "page" } else { host })
}

enum Msg {
    Term(Event),
    TermClosed,
    Chrome(serde_json::Value),
    /// A command from `kb ctl` or the MCP server.
    Control(Request),
    ChromeClosed,
    /// The terminal has taken the last frame drawn (see `term::reached`).
    Written,
    /// The terminal answered a status request (see `link`), when the input
    /// thread read it: the main loop may be busy a while before it looks.
    Answered(Instant),
}

/// Where the wheel was turned, in page pixels, and the keys held.
#[derive(Default, Clone, Copy)]
struct WheelAt {
    x: f64,
    y: f64,
    modifiers: u32,
}

/// What waits to be drawn: a new frame, or only the bar and what is over
/// the page.
#[derive(Default)]
struct Undrawn {
    frame: bool,
    other: bool,
}

/// How often to check whether the pane changed size.
const TICK: Duration = Duration::from_millis(100);
/// How often the glide steps the page on, at most, while it has some way to
/// go: about two steps to each of Chrome's frames. Every 16 ms added 4 to 8
/// ms of lag.
const GLIDE_STEP: Duration = Duration::from_millis(8);
/// Presses this close in time and place count as a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Steps are moved ahead of Chrome's frame while it showed the page
/// scrolling that way this recently.
const PREDICT_WITHIN: Duration = Duration::from_millis(250);
/// The wheel turned this many CSS pixels from where it last did is over
/// something else, which may scroll by itself.
const MOVED_AWAY: f64 = 32.0;
/// Frames of a scroll come for this long after the wheel stops.
const IN_FLIGHT_FRAMES: Duration = Duration::from_millis(150);
/// A frame this long after the page last moved that shows it still says
/// it has stopped (Chrome's frames come 20 to 50 ms after a step).
const STOPPED: Duration = Duration::from_millis(100);
/// What was moved ahead of Chrome's frame is put right by drawing the last
/// frame again, if no new one has come in this long (the page didn't move).
const PREDICT_CHECK: Duration = Duration::from_millis(150);
/// How long the page is left alone before what was softened to fit a slow
/// link is sharpened.
const SETTLE: Duration = Duration::from_millis(300);
/// How long after the last key, click or command the page counts as in use.
const ACTIVE: Duration = Duration::from_millis(500);
/// The least time between frames when the page isn't in use, and when the
/// pane doesn't have focus either.
const IDLE_GAP: Duration = Duration::from_millis(100);
const UNFOCUSED_GAP: Duration = Duration::from_millis(500);
/// Cell size to assume, in device pixels, until the terminal tells us.
const FALLBACK_CELL: (u32, u32) = (16, 34);
/// In characters, the least time between readings of the page's text, and
/// how long to wait for one.
const TEXT_GAP: Duration = Duration::from_millis(100);
/// How long after a key, click or scroll the text is read again with no
/// frame: long enough for the glide that carries a scroll on.
const TEXT_AFTER_INPUT: Duration = Duration::from_secs(1);
/// How long the letters wait for a frame before following the scroll the
/// text was read at.
const TEXT_SCROLL_WAIT: Duration = Duration::from_millis(120);
const TEXT_WAIT: Duration = Duration::from_secs(2);

/// What to take the terminal to draw: kitty graphics with KB_FORCE, sixel
/// with KB_SIXEL (neither asks), or what it answers; one that doesn't
/// answer is taken to draw kitty graphics.
fn choose_support(force: bool, sixel: bool, ask: impl FnOnce() -> Option<Support>) -> Support {
    let kitty = Support { kitty: true, sixel: false };
    if force {
        kitty
    } else if sixel {
        Support { kitty: false, sixel: true }
    } else {
        ask().unwrap_or(kitty)
    }
}

/// How `kb ctl ascii MODE` asks the page to be drawn: in characters in a
/// style, or (None) in pixels. `now` is how it is drawn now, and `graphics`
/// whether the terminal can draw images at all.
fn ascii_wanted(mode: &str, now: Option<Style>, graphics: bool) -> Result<Option<Style>, String> {
    // Sextants only where the terminal draws images: one that can't may
    // have a font that lacks them (see main's KB_ASCII).
    let blocks = Style::Blocks { sextants: graphics };
    match mode {
        "on" => Ok(Some(now.unwrap_or(blocks))),
        "blocks" => Ok(Some(match now {
            Some(style @ Style::Blocks { .. }) => style,
            _ => blocks,
        })),
        "letters" => Ok(Some(Style::Letters)),
        "off" if !graphics => Err("this terminal can't draw images (neither kitty graphics nor sixel), so the page \
             stays in characters; ascii blocks or ascii letters change how. see: kb doctor"
            .to_owned()),
        "off" => Ok(None),
        other => Err(format!("ascii takes on, off, blocks or letters, not {other:?}")),
    }
}

/// Whether box `over` covers all of `rect`.
fn covers(over: ui::Rect, rect: ui::Rect) -> bool {
    over.col <= rect.col
        && over.row <= rect.row
        && rect.col + rect.width <= over.col + over.width
        && rect.row + rect.height <= over.row + over.height
}

/// Append a line to the file named by KB_LOG, if set. For diagnosing
/// terminals: what size was detected, what frames arrived, where clicks went.
fn log(line: std::fmt::Arguments) {
    static FILE: OnceLock<Option<Mutex<File>>> = OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("KB_LOG")?;
        File::options().create(true).append(true).open(path).ok().map(Mutex::new)
    });
    if let Some(file) = file {
        let _ = writeln!(file.lock().unwrap(), "{line}");
    }
}

/// How far one wheel tick scrolls the page, in CSS pixels across and down:
/// one column or one row of the pane it is shown in. Terminals report a
/// trackpad by sending a tick each time the fingers move a row's height (a
/// column's width across), and a mouse wheel as a few rows a notch, so this
/// keeps the page under the fingers and moves it as far as the terminal's
/// own scrollback would. `viewport` is in CSS pixels and `shown` in cells.
fn wheel_step(viewport: (u32, u32), shown: (u16, u16)) -> (f64, f64) {
    (viewport.0 as f64 / shown.0.max(1) as f64, viewport.1 as f64 / shown.1.max(1) as f64)
}

struct App {
    chrome: Chrome,
    scale: f64,
    window: Window,
    /// Cell size from the terminal's reply to `CSI 16 t`, for terminals
    /// whose window size carries no pixels.
    reported_cell: Option<(u32, u32)>,
    pixel_mouse: bool,
    bar: AddressBar,
    /// The find field, while it is open in the address bar's place.
    find: Option<AddressBar>,
    /// What was last searched for, offered again next time.
    find_text: String,
    history: History,
    devtools: Devtools,
    /// The page's viewport in CSS pixels.
    viewport: (u32, u32),
    /// A viewport size asked for with `kb ctl viewport`, in place of the
    /// pane's; a height of 0 means as tall as fills the pane.
    fixed: Option<(u32, u32)>,
    /// The cells the page image covers: the whole pane below the bar, or
    /// less when a fixed viewport has another shape.
    shown: (u16, u16),
    url: String,
    loading: bool,
    /// The newest frame, kept to redraw at a new size.
    frame: Option<String>,
    /// Whether the terminal reads frames from temporary files.
    by_file: bool,
    /// The file the terminal was asked whether it can read.
    file_query: Option<std::path::PathBuf>,
    /// The page's image on the screen.
    page: PageImage,
    /// Whether the terminal draws images, kitty or sixel, or said it doesn't.
    graphics: bool,
    /// The page drawn as sixel images, whole each frame: where the
    /// terminal draws sixel but not kitty graphics, in WezTerm, with
    /// KB_SIXEL, or after Exit kitty graphics mode.
    sixel: Option<SixelPage>,
    /// What the terminal said it can draw, for the ⋮ menu to offer a choice
    /// where it has both.
    support: Support,
    /// Whether kb runs in WezTerm, which draws kitty images laid over each
    /// other wrong, and hangs on the agent's pointer moving over the page.
    wezterm: bool,
    /// In sixel, the cells blanked as boxes were drawn again or went away
    /// since the frame: blanking them wiped the page's pixels there too, so
    /// where no box covers them any more, the frame is drawn again.
    uncovered: std::cell::RefCell<Vec<ui::Rect>>,
    /// Under tmux, the boxes the last sixel frame was drawn around.
    sixel_holes: Vec<ui::Rect>,
    /// The page drawn in characters in place of the image: in a terminal
    /// that can't draw images, with KB_ASCII, or after about:ascii.
    ascii: Option<AsciiPage>,
    /// How far the page was scrolled in the newest frame, in CSS pixels,
    /// to keep the page's letters on it.
    frame_scroll: (f64, f64),
    /// When the scroll in `frame_scroll` came with a frame.
    frame_at: Instant,
    /// In characters: whether frames have come since the page's text was
    /// last read, when it was asked for, and the request in flight.
    text_wanted: bool,
    text_asked: Instant,
    text_request: Option<u64>,
    /// In characters: whether the page's type is set to the terminal's,
    /// a letter a cell (experimental; about:ascii-type, KB_ASCII_TYPE=off).
    terminal_type: bool,
    /// Whether frames go through the pty only whole (`KB_TRANSFER=png`).
    png_only: bool,
    /// Browser zoom: 1 is 100%. It scales the device pixels per CSS pixel,
    /// so the page reflows as in a desktop browser and stays sharp.
    zoom: f64,
    /// The id of the request for the page's width, after Ctrl+0.
    fit_request: Option<u64>,
    /// Whether the help is shown, and where it was last drawn.
    help: bool,
    help_rect: Option<ui::Rect>,
    /// This kb's id or name, for `kb ctl -i`.
    instance: String,
    /// The logo, until the first page is ready to draw.
    splash: Option<crate::splash::Splash>,
    /// Whether a page other than the blank one has been committed, so that
    /// its frames replace the logo.
    committed: bool,
    /// When kb started, to turn the loading spinner by.
    started: Instant,
    /// Whether the pane has keyboard focus, as far as the terminal says.
    focused: bool,
    /// When the user or an agent last did something.
    last_input: Instant,
    /// When the page was last acted on: a key, a click, a scroll, a drag
    /// or a command, not the mouse passing over it.
    last_action: Instant,
    /// Keeps each scroll on one axis.
    rails: crate::scroll::Rails,
    /// Spreads scrolls down over time.
    glide: crate::scroll::Glide,
    /// Where the wheel was, in page pixels, and the keys held: where the
    /// glide's scrolls go.
    glide_at: WheelAt,
    /// When the glide last sent the page a step.
    glided: Instant,
    /// What to draw once the terminal has taken the last frame.
    undrawn: Undrawn,
    /// Where the last frame drawn ends in what was written to the terminal.
    drawn_mark: u64,
    /// How fast frames reach the terminal; a frame waits for the last.
    link: crate::link::Link,
    /// How many bytes the last frame took to draw, to pace a slow link.
    frame_bytes: usize,
    /// Status requests sent, counted against `ANSWERS` from when the
    /// terminal was last lent (see `await_answers`).
    queries: u64,
    /// Sharpening found nothing it could send: it waits for a new frame.
    sharpen_held: bool,
    /// When Chrome's frames last showed the page scrolling, and which way
    /// (1 down, -1 up).
    scrolled: Option<(Instant, f64)>,
    /// Frames before this are from scrolling done before the wheel moved
    /// elsewhere, and don't say what scrolls there.
    scrolled_after: Instant,
    /// Device pixels the glide has sent that `predict` hasn't yet moved.
    predict_carry: f64,
    /// Where the page shows scrolled to, in CSS pixels, when it was moved
    /// ahead of Chrome's frames.
    predicted_to: Option<f64>,
    /// When what shows was last moved ahead of Chrome's frame, if no frame
    /// has been drawn since.
    predicted_at: Option<Instant>,
    /// When the last frame, or sharpening, was drawn.
    last_drawn: Instant,
    /// When Chrome was last told it may send another frame.
    last_ack: Instant,
    /// Mouse buttons held, as a DevTools mask.
    buttons: u32,
    last_press: Option<(Instant, f64, f64, u32)>,
    bindings: Bindings,
    /// A note shown at the right of the bar for a moment: "Copied", ...
    notice: Option<(String, Instant)>,
    /// When the passkey box went up, to take it down after PASSKEY_SHOWN.
    passkey_shown: Option<Instant>,
    /// The request for the pointer shape under the mouse, and where to ask
    /// next once it is answered.
    pointer_request: Option<u64>,
    /// In characters: the cell the mouse is over, what the page says of
    /// what is there (`POINTER`'s tip), and where that tip was drawn.
    hover_cell: (u16, u16),
    tip: Option<String>,
    tip_rect: Option<ui::Rect>,
    /// When the pointer was last asked about, and the tip last taken away.
    pointer_asked: Instant,
    tip_cleared: Instant,
    /// The scroll the text was read at, and when, waiting for a frame that
    /// may still come with it: used only if none has come by TEXT_SCROLL_WAIT.
    text_scroll: Option<((f64, f64), Instant)>,
    pointer_next: Option<(f64, f64)>,
    pointer: String,
    /// The terminal's text and background colours, once it has said.
    term_fg: Option<ui::Rgb>,
    term_bg: Option<ui::Rgb>,
    /// The colour scheme pages are told: set with --dark or --light or by
    /// an agent, or else following the terminal.
    dark: Option<bool>,
    /// Whether inspect mode is on, and the request describing the element
    /// picked.
    inspecting: bool,
    describe_request: Option<u64>,
    /// `kb ctl pick` waiting for the user to pick an element, and when each
    /// gives up.
    picks: Vec<(control::Reply, Instant)>,
    /// Whether a pick turned inspect mode on, so that it goes off with it;
    /// and whether the element being described was clicked for a pick.
    inspect_for_pick: bool,
    describe_for_pick: bool,
    /// When an agent last sent a command: the field is orange for DRIVEN
    /// after it, and its cursor fades out after that. And the cursor, once
    /// an agent has come.
    agent_last: Option<Instant>,
    cursor: Option<AgentCursor>,
    /// The ⋮ menu while it is open, and where it was drawn.
    menu: Option<Menu>,
    menu_rect: Option<ui::Rect>,
    /// The page's HTML, asked for to view it in the user's editor; the
    /// editor while it has the pane, and the command it was; and the
    /// folders the source went in, removed as kb quits.
    source_request: Option<u64>,
    editor: Option<(std::process::Child, String)>,
    source_folders: Vec<std::path::PathBuf>,
    /// The page's timings, asked for to show its network performance.
    network_request: Option<u64>,
    /// Lines for the box, in place of the help: an element's details.
    panel: Option<Vec<String>>,
    /// Whether the bar is asking to quit, after a click on its close
    /// button, and whether it was answered yes.
    quit_clicked: bool,
    /// What the page is asking the user, shown over it: a dialog, and a
    /// file chooser (under the dialog, if both), and where they were drawn.
    dialog: Option<Dialog>,
    picker: Option<Picker>,
    modal_rects: Vec<ui::Rect>,
    /// The folder the file chooser was last left in, to open there next.
    last_folder: Option<std::path::PathBuf>,
    /// Frames from Chrome so far, to tell one from the next.
    frames: u64,
    /// The frame decoded, for the shadow the boxes cast on the page: which
    /// frame it was, and when it was decoded.
    shade: Option<(u64, Instant, crate::modal::Shade)>,
}

pub fn run(options: Options) -> Result<(), String> {
    // Checked before the terminal is taken over, so the reason is printed
    // plainly instead of behind a blank pane.
    crate::engine::chrome::find_binary().map_err(|why| format!("{why}\nkb doctor checks your setup."))?;
    let window = size::window().ok_or("can't read the terminal size; to run kb without a pane, use kb --headless")?;
    // Before anything is written to the terminal: a failure after that
    // leaves the terminal's replies to our queries for the shell to read.
    let claim = control::claim(options.name.as_deref())?;
    let profile = claim.profile()?;

    // Asked last, just before raw mode, with nothing left that can fail:
    // when the terminal answers too late for the question, kb's input
    // reader takes the replies instead of the shell.
    // Kitty graphics where the terminal has them (but sixel first in
    // WezTerm), then sixel, then (if the user says so, or asked for it with
    // KB_ASCII) the page in characters. One that doesn't answer is taken to
    // draw kitty graphics.
    let support =
        choose_support(std::env::var_os("KB_FORCE").is_some(), std::env::var_os("KB_SIXEL").is_some(), || {
            term::graphics(crate::doctor::ASK_KB)
        });
    let drawing = support.best(term::in_wezterm());
    if drawing == Graphics::Text && std::env::var_os("KB_ASCII").is_none() && !crate::doctor::ask_for_ascii() {
        claim.socket.remove();
        // Explained already; main has nothing to add.
        return Err(String::new());
    }
    term::enter().map_err(|e| e.to_string())?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        term::leave();
        hook(info);
    }));
    let socket = claim.socket.clone();
    let result = browse(options, &profile, window, claim, drawing, support);
    socket.remove();
    term::leave();
    result
}

fn browse(
    options: Options,
    profile: &std::path::Path,
    window: Window,
    claim: control::Claim,
    drawing: Graphics,
    support: Support,
) -> Result<(), String> {
    let graphics = drawing != Graphics::Text;
    let sixel = drawing == Graphics::Sixel;
    let (tx, rx) = mpsc::channel();
    let instance = control::id().unwrap_or_default();
    let commands = tx.clone();
    let socket = claim.socket.clone();
    claim.listen(move |request| commands.send(Msg::Control(request)).is_ok());
    let written = tx.clone();
    term::write_in_background(move || {
        let _ = written.send(Msg::Written);
    });
    let input = tx.clone();
    std::thread::spawn(move || {
        let mut parser = Parser::default();
        loop {
            // While an editor has the terminal, its keys are its own.
            if INPUT_PAUSED.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            match term::read_events(&mut parser, &INPUT_PAUSED) {
                Ok(Some((events, n))) => {
                    for event in events {
                        if let Event::Mouse(Mouse { kind: MouseKind::Wheel(dx, dy), x, y, .. }) = &event {
                            crate::trace::event("tick", format_args!("{dx}\t{dy}\t{x},{y}\t{n} bytes"));
                        }
                        let message = match event {
                            Event::Status => {
                                ANSWERS.fetch_add(1, Ordering::SeqCst);
                                Msg::Answered(Instant::now())
                            }
                            event => Msg::Term(event),
                        };
                        if input.send(message).is_err() {
                            return;
                        }
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = input.send(Msg::TermClosed);
                    return;
                }
            }
        }
    });

    let scale = match options.scale_given {
        true => options.scale,
        false => size::settled_scale().unwrap_or(options.scale),
    };
    log(format_args!("scale {scale}"));
    let (chrome, mut receiver) = Chrome::launch(profile, scale, options.devtools)?;
    std::thread::spawn(move || {
        while let Ok(Some(message)) = receiver.recv() {
            if tx.send(Msg::Chrome(message)).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::ChromeClosed);
    });

    // What isn't text is drawn in blocks, which come closest to the pixels,
    // or with KB_ASCII=letters in ASCII art. The finer sextant blocks are
    // left out where the terminal can't draw images, whose font may lack
    // them too, unless KB_ASCII=sextants; one that can draws them itself.
    let ascii = match std::env::var("KB_ASCII").ok() {
        Some(v) if v == "letters" => Some(Style::Letters),
        Some(v) => Some(Style::Blocks { sextants: graphics || v == "sextants" }),
        None if !graphics => Some(Style::Blocks { sextants: false }),
        None => None,
    }
    .map(AsciiPage::new);
    let ascii_at_start = ascii.is_some();
    let mut app = App {
        chrome,
        scale,
        window,
        reported_cell: None,
        pixel_mouse: false,
        bar: AddressBar::default(),
        find: None,
        find_text: String::new(),
        history: History::load(crate::data_dir()?.join("history")),
        devtools: Devtools::in_pane(),
        viewport: (0, 0),
        fixed: None,
        shown: (window.cols, window.rows.saturating_sub(1).max(1)),
        url: String::new(),
        loading: false,
        frame: None,
        by_file: false,
        file_query: None,
        page: Default::default(),
        graphics,
        sixel: sixel.then(SixelPage::default),
        support,
        // Only where it answered for both: a terminal started from a
        // WezTerm shell inherits TERM_PROGRAM.
        wezterm: support.kitty && support.sixel && term::in_wezterm(),
        uncovered: Default::default(),
        sixel_holes: Vec::new(),
        ascii,
        frame_scroll: (0.0, 0.0),
        frame_at: Instant::now(),
        text_wanted: false,
        text_asked: Instant::now(),
        text_request: None,
        terminal_type: std::env::var("KB_ASCII_TYPE").map_or(true, |v| v != "off"),
        png_only: false,
        zoom: 1.0,
        fit_request: None,
        help: false,
        help_rect: None,
        instance,
        // The logo is an image, kitty's or sixel.
        splash: if ascii_at_start { None } else { crate::splash::Splash::new(sixel) },
        committed: false,
        started: Instant::now(),
        focused: true,
        last_input: Instant::now(),
        last_action: Instant::now(),
        rails: Default::default(),
        glide: Default::default(),
        glide_at: WheelAt::default(),
        glided: Instant::now(),
        undrawn: Undrawn::default(),
        drawn_mark: 0,
        link: crate::link::Link::default(),
        frame_bytes: 0,
        queries: 0,
        sharpen_held: false,
        scrolled: None,
        scrolled_after: Instant::now(),
        predict_carry: 0.0,
        predicted_to: None,
        predicted_at: None,
        last_drawn: Instant::now(),
        last_ack: Instant::now(),
        buttons: 0,
        last_press: None,
        bindings: Bindings::load(crate::data_dir().ok().map(|dir| dir.join("keys"))),
        notice: None,
        passkey_shown: None,
        pointer_request: None,
        hover_cell: (0, 0),
        tip: None,
        tip_rect: None,
        pointer_asked: Instant::now(),
        tip_cleared: Instant::now(),
        text_scroll: None,
        pointer_next: None,
        pointer: "default".to_owned(),
        term_fg: None,
        term_bg: None,
        dark: options.dark,
        inspecting: false,
        describe_request: None,
        picks: Vec::new(),
        inspect_for_pick: false,
        describe_for_pick: false,
        agent_last: None,
        cursor: None,
        menu: None,
        menu_rect: None,
        source_request: None,
        editor: None,
        source_folders: Vec::new(),
        network_request: None,
        panel: None,
        quit_clicked: false,
        dialog: None,
        picker: None,
        modal_rects: Vec::new(),
        last_folder: None,
        frames: 0,
        shade: None,
    };
    if let Some(dark) = options.dark {
        app.chrome.color_scheme(Some(dark));
    }
    if let Some(error) = app.bindings.errors.first() {
        app.note(&format!("~/.kittybrowser/keys {error}"));
    }
    app.layout();
    // KB_TRANSFER=pty keeps frames on the pty, should files misbehave;
    // KB_TRANSFER=png also sends them whole, for a terminal that can't
    // place parts of images.
    match std::env::var("KB_TRANSFER").as_deref() {
        Ok("png") => app.png_only = true,
        Ok("pty") => {}
        // Files are a kitty graphics transfer; sixel goes through the pty.
        _ if !app.graphics || app.sixel.is_some() => {}
        _ => app.file_query = graphics::ask_about_files(),
    }
    app.chrome.hold_acks();
    app.chrome.start_screencast();
    match options.url.as_deref().and_then(ui::normalize_url) {
        Some(url) => app.navigate(&url),
        None => app.bar.focus(),
    }
    app.draw(false);

    let mut checked = Instant::now();
    let result = loop {
        let mut messages = Vec::new();
        // Wake in time to let Chrome send its next frame.
        let mut wait = match app.chrome.ack_pending() {
            true => app.frame_gap().saturating_sub(app.last_ack.elapsed()).min(TICK),
            false => TICK,
        };
        // Wake when the glide next has a step to send, but no sooner than
        // a step after the last.
        if let Some(due) = app.glide.next_due(Instant::now()) {
            wait = wait.min(due.max(GLIDE_STEP.saturating_sub(app.glided.elapsed())));
        }
        if let Some(splash_wait) = app.splash_wait() {
            wait = wait.min(splash_wait);
        }
        if app.agent_last.is_some() {
            wait = wait.min(cursor::FRAME_GAP);
        }
        // A drawing held back for the terminal goes as soon as it can: a
        // frame once the terminal has answered for the last (see `link`).
        if app.drawable(Instant::now()) {
            wait = Duration::ZERO;
        }
        if let Some(at) = app.predicted_at {
            wait = wait.min(PREDICT_CHECK.saturating_sub(at.elapsed()));
        }
        if let Some(due) = app.link.next_due() {
            wait = wait.min(due.saturating_duration_since(Instant::now()));
        }
        match rx.recv_timeout(wait) {
            Ok(message) => messages.push(message),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break Ok(()),
        }
        messages.extend(rx.try_iter());

        let (mut new_frame, mut redraw) = (false, false);
        let mut quit = None;
        let count = messages.len();
        if messages.iter().any(|message| {
            matches!(message, Msg::Control(_) | Msg::Term(Event::Key(_) | Event::Mouse(_) | Event::Paste(_)))
        }) {
            app.last_input = Instant::now();
        }
        // What can move the page: not the mouse passing over it.
        if messages.iter().any(|message| match message {
            // A command that only reads (status, text) acts on nothing.
            Msg::Control(request) => {
                crate::commands::find(&request.command).is_none_or(|c| c.effect != crate::commands::Effect::Reads)
            }
            Msg::Term(Event::Key(_) | Event::Paste(_)) => true,
            Msg::Term(Event::Mouse(mouse)) => mouse.kind != MouseKind::Move || mouse.button.is_some(),
            _ => false,
        }) {
            app.last_action = Instant::now();
            // A tip is for what the mouse rests on, which a key, a command
            // or a scroll may have moved from under it.
            app.clear_tip();
        }
        let mut messages = messages.into_iter().enumerate().peekable();
        while let Some((index, message)) = messages.next() {
            match message {
                Msg::Term(Event::Mouse(mut mouse)) => {
                    // A burst of wheel ticks scrolls once, by all of them,
                    // rather than sending Chrome a scroll for each row.
                    while let Some((_, Msg::Term(Event::Mouse(next)))) = messages.peek() {
                        let Some(sum) = mouse.add_wheel(next) else { break };
                        mouse = sum;
                        messages.next();
                    }
                    // A burst of moves collapses to the last one.
                    let next_is_move = matches!(
                        messages.peek(),
                        Some((_, Msg::Term(Event::Mouse(Mouse { kind: MouseKind::Move, .. }))))
                    );
                    if !(mouse.kind == MouseKind::Move && next_is_move && index + 1 < count) {
                        redraw |= app.on_mouse(mouse);
                    }
                    if app.quit_clicked {
                        quit = Some(Ok(()));
                        break;
                    }
                }
                Msg::Term(Event::Key(key)) if app.dialog.is_some() || app.picker.is_some() => {
                    // What the page asks has the keys, all but quitting.
                    if app.bindings.action(&key, true) == Some(Action::Quit) {
                        quit = Some(Ok(()));
                        break;
                    }
                    app.modal_key(&key);
                    if app.quit_clicked {
                        quit = Some(Ok(()));
                        break;
                    }
                    redraw = true;
                }
                Msg::Term(Event::Key(key)) => {
                    // Any key closes the help, and does nothing else.
                    if app.help && app.bindings.action(&key, false) != Some(Action::Quit) {
                        app.close_help();
                        continue;
                    }
                    if app.on_key(key) {
                        quit = Some(Ok(()));
                        break;
                    }
                    redraw = true;
                }
                Msg::Term(Event::Color { slot, rgb }) => {
                    log(format_args!("terminal colour {slot}: {rgb:?}"));
                    match slot {
                        10 => app.term_fg = Some(rgb),
                        _ => app.term_bg = Some(rgb),
                    }
                    app.follow_terminal_colors();
                    redraw = true;
                }
                Msg::Term(Event::Paste(text)) => {
                    if let Some(dialog) = &mut app.dialog {
                        dialog.paste(&text);
                        redraw = true;
                    } else if let Some(picker) = &mut app.picker {
                        picker.paste(&text);
                        redraw = true;
                    } else if app.find.is_some() {
                        app.find_edit(|field| field.insert(&text));
                        redraw = true;
                    } else if app.bar.focused() {
                        app.bar.insert(&text);
                        redraw = true;
                    } else {
                        app.chrome.insert_text(&text);
                    }
                }
                Msg::Answered(at) => app.link.answered(at),
                Msg::Term(Event::Status) => {}
                Msg::Term(Event::CellSize { width, height }) => {
                    log(format_args!("terminal reports cell {width}x{height}"));
                    if app.reported_cell != Some((width, height)) {
                        app.reported_cell = Some((width, height));
                        app.layout();
                        new_frame = true;
                    }
                }
                Msg::Term(Event::Graphics { id, ok }) => {
                    log(format_args!("graphics reply for image {id}: {ok}"));
                    if !ok && app.page.lost(id) {
                        // The terminal dropped an image the page was drawn
                        // with: start again from the whole page.
                        let mut out = Vec::new();
                        graphics::delete_all(&mut out);
                        term::write(&out);
                        new_frame = true;
                    }
                    if id == graphics::FILE_QUERY_ID {
                        app.by_file = ok;
                        // If it said no, it didn't delete the file either.
                        if let Some(path) = app.file_query.take() {
                            let _ = std::fs::remove_file(path);
                        }
                    }
                }
                Msg::Term(Event::Focus(focused)) => {
                    log(format_args!("focused: {focused}"));
                    app.focused = focused;
                }
                Msg::Term(Event::PixelMouse(on)) => {
                    log(format_args!("pixel mouse: {on}"));
                    app.pixel_mouse = on;
                }
                Msg::Control(request) => {
                    log(format_args!("control: {} {}", request.command, request.args));
                    // An agent is at work: the address field says so, in
                    // orange, until it has been quiet a while. kb list asking
                    // every kb how it is isn't working this one.
                    if request.args["listing"] != true {
                        app.agent_last = Some(Instant::now());
                        app.bar.set_driven(true);
                        redraw = true;
                    }
                    if request.command == "quit" {
                        let cancelled = app.devtools.cancel_downloads(&mut app.chrome);
                        let _ =
                            request.reply.send(Ok(Output::Text(format!("kb is quitting{cancelled}; its pane closes"))));
                        quit = Some(Ok(()));
                        break;
                    }
                    if request.command == "pick" {
                        match pick_timeout(request.args["timeout"].as_str()) {
                            Ok(timeout) => {
                                // Ended with the pick only if the pick began it.
                                app.inspect_for_pick |= !app.inspecting;
                                app.start_inspecting();
                                app.picks.push((request.reply, Instant::now() + timeout));
                                redraw = true;
                            }
                            Err(error) => {
                                let _ = request.reply.send(Err(error));
                            }
                        }
                        continue;
                    }
                    if request.command == "scheme" {
                        let _ = request.reply.send(app.set_scheme(request.args["scheme"].as_str().unwrap_or("")));
                        continue;
                    }
                    if request.command == "ascii" {
                        let _ = request.reply.send(app.set_ascii(request.args["mode"].as_str().unwrap_or("")));
                        continue;
                    }
                    if request.command == "window" {
                        let (answer, event) = crate::devtools::window(&request.args, &mut app.chrome, &app.devtools);
                        let _ = request.reply.send(answer);
                        if let Some(PageEvent::Shown(url)) = event {
                            app.shown(url);
                            redraw = true;
                        }
                        continue;
                    }
                    if request.command == "viewport" {
                        // The one command about the pane rather than the page.
                        let _ = request.reply.send(app.set_viewport(request.args["size"].as_str().unwrap_or("")));
                        app.clear();
                        new_frame = true;
                        continue;
                    }
                    let page = Page {
                        url: &app.url,
                        loading: app.loading,
                        viewport: app.viewport,
                        scale: app.scale,
                        zoom: app.zoom,
                        viewport_set: app.fixed.is_some(),
                    };
                    app.devtools.command(request, &mut app.chrome, page);
                }
                Msg::Chrome(message) => {
                    if app.fit_request.is_some() && message["id"].as_u64() == app.fit_request {
                        app.fit_request = None;
                        app.fit(message["result"]["result"]["value"].as_f64());
                        new_frame = true;
                        continue;
                    }
                    if let Some(id) = message["id"].as_u64() {
                        if app.text_request == Some(id) {
                            app.text_request = None;
                            let text = message["result"]["result"]["value"].as_str().and_then(Text::parse);
                            // The text is drawn where the page was when it was
                            // read, which a scroll over plain text may send no
                            // frame to say; but never over a frame that came
                            // since it was asked for, which is newer.
                            if let Some(scroll) = text.as_ref().and_then(Text::scroll) {
                                if app.frame_at < app.text_asked && scroll != app.frame_scroll {
                                    app.text_scroll = Some((scroll, Instant::now()));
                                }
                            }
                            if let Some(ascii) = &mut app.ascii {
                                ascii.set_text(text);
                                new_frame = true;
                            }
                            continue;
                        }
                        if app.reply(id, &message) {
                            redraw = true;
                            continue;
                        }
                    }
                    if !app.chrome.shown(&message) {
                        // A window behind the one shown can still ask something.
                        app.devtools.dialog_event(&message, &mut app.chrome);
                        continue;
                    }
                    app.devtools.observe(&message, &mut app.chrome);
                    // The bar shows how a download is going.
                    redraw |= message["method"].as_str().is_some_and(|method| method.starts_with("Browser.download"));
                    // A small file is saved between redraws: say it was, as
                    // Chrome's download bubble does.
                    if let Some(note) = app.devtools.take_download_note() {
                        app.note(&note);
                    }
                    match app.chrome.handle(message) {
                        Some(PageEvent::Frame(png)) => {
                            let fits = app.fits(&png);
                            log(format_args!(
                                "frame {:?}, {} bytes, fits: {fits}",
                                graphics::png_size(&png),
                                png.len()
                            ));
                            // A frame rendered for another size (the pane's
                            // first guess, or the size before a resize) would be
                            // stretched to fill the pane: wait for the right one.
                            // Some pages repaint without changing: the same
                            // frame again is nothing to draw.
                            if fits && app.frame.as_deref() != Some(png.as_str()) {
                                app.frame = Some(png);
                                let moved = app.chrome.frame_scroll().1 - app.frame_scroll.1;
                                if moved != 0.0 && Instant::now() >= app.scrolled_after {
                                    app.scrolled = Some((Instant::now(), moved.signum()));
                                } else if app.scrolled.is_some_and(|(at, _)| at.elapsed() >= STOPPED) {
                                    // The wheel went on, but the page didn't: it
                                    // is at its end, or a box inside it scrolls.
                                    app.scrolled = None;
                                }
                                app.frame_scroll = app.chrome.frame_scroll();
                                app.frame_at = Instant::now();
                                app.text_scroll = None;
                                app.text_wanted = true;
                                app.frames += 1;
                                // The blank page that comes first stays under the logo.
                                new_frame = app.splash.is_none() || app.committed;
                            }
                        }
                        Some(PageEvent::Url(url)) => {
                            app.went_to(url);
                            redraw = true;
                        }
                        Some(PageEvent::Shown(url)) => {
                            app.shown(url);
                            redraw = true;
                        }
                        Some(PageEvent::Loading(loading)) => {
                            app.loading = loading;
                            redraw = true;
                        }
                        Some(PageEvent::Copy(text)) => {
                            app.copy(&text);
                            redraw = true;
                        }
                        Some(PageEvent::Passkey) => {
                            app.passkey_refused();
                            redraw = true;
                        }
                        None => {}
                    }
                }
                Msg::TermClosed => {
                    quit = Some(Ok(()));
                    break;
                }
                Msg::ChromeClosed => {
                    quit = Some(Err("Chrome exited".to_owned()));
                    break;
                }
                // Only to wake the loop, to draw what waited.
                Msg::Written => {}
            }
        }
        if let Some(result) = quit {
            break result;
        }
        redraw |= app.sync_questions();

        if checked.elapsed() >= TICK {
            checked = Instant::now();
            // The spinner in the bar turns while a page loads.
            redraw |= app.loading;
            app.history.save_if_due();
            app.devtools.tick(&mut app.chrome);
            if app.bindings.reload_if_changed() {
                let note = match app.bindings.errors.first() {
                    Some(error) => format!("keys {error}"),
                    None => "Key bindings reloaded".to_owned(),
                };
                app.note(&note);
                redraw = true;
            }
            if app.notice.as_ref().is_some_and(|(_, at)| at.elapsed() >= NOTICE) {
                app.notice = None;
                redraw = true;
            }
            if let Some(at) = app.passkey_shown {
                let passkey = app.dialog.as_mut().filter(|dialog| dialog.id == dialog::PASSKEY);
                match (passkey, PASSKEY_SHOWN.checked_sub(at.elapsed())) {
                    (Some(dialog), Some(left)) => {
                        // Counted down by whole seconds: 10, 9, ... 1.
                        let seconds = left.as_secs() + 1;
                        if dialog.closes_in != Some(seconds) {
                            dialog.closes_in = Some(seconds);
                            redraw = true;
                        }
                    }
                    (Some(_), None) => {
                        app.dialog = None;
                        app.passkey_shown = None;
                        redraw = true;
                    }
                    (None, _) => app.passkey_shown = None,
                }
            }
            if app.bar.driven() && app.agent_last.is_none_or(|at| at.elapsed() >= DRIVEN) {
                app.bar.set_driven(false);
                redraw = true;
            }
            if app.picks.iter().any(|(_, deadline)| *deadline <= Instant::now()) {
                app.expire_picks();
                redraw = true;
            }
            if let Some(window) = size::window().filter(|w| *w != app.window) {
                app.window = window;
                if window.width_px == 0 {
                    term::query_cell_size();
                }
                app.layout();
                // Whatever was on screen is at the old size: start clean.
                app.clear();
                new_frame = true;
            }
        }
        // Paced: stepped at every wake, which each of Chrome's answers to
        // a step is, it sent three times as many scrolls for 4 to 8 ms less
        // lag.
        if app.glided.elapsed() >= GLIDE_STEP {
            app.glide();
        }
        // The page scrolled with no frame to say so, for a while now: plain
        // text on white, whose pixels didn't change. A frame that is only
        // late would have come by now, with pixels to match.
        if let Some((scroll, at)) = app.text_scroll {
            // Frames come at most every frame_gap: the wait is past that.
            if at.elapsed() >= app.frame_gap() + TEXT_SCROLL_WAIT {
                app.text_scroll = None;
                app.frame_scroll = scroll;
                new_frame = true;
            }
        }
        // While the terminal is still taking the last frame, hold this
        // drawing back; when it is ready (`Msg::Written`), it gets the
        // latest frame, not every frame that came meanwhile.
        app.undrawn.frame |= new_frame;
        app.undrawn.other |= redraw;
        if app.predicted_at.is_some_and(|at| at.elapsed() >= PREDICT_CHECK) {
            app.predicted_at = None;
            app.undrawn.frame = true;
        }
        if app.sharpen_due(Instant::now()) {
            app.sharpen();
        } else if app.drawable(Instant::now()) {
            let frame = app.undrawn.frame && app.link.ready(Instant::now());
            app.undrawn.other = false;
            app.undrawn.frame &= !frame;
            app.draw(frame);
            if frame {
                app.drawn_mark = term::mark();
            }
        }
        if app.splash_wait().is_some_and(|wait| wait.is_zero()) {
            app.draw_splash();
        }
        app.move_cursor();
        app.read_text();
        app.check_editor();
        // One frame per gap, or all of them while the page is in use.
        while app.chrome.ack_pending() && app.last_ack.elapsed() >= app.frame_gap() {
            app.chrome.ack();
            if !app.frame_gap().is_zero() {
                app.last_ack = Instant::now();
            }
        }
    };
    socket.remove();
    app.history.save();
    app.page.close();
    // Quit while the editor had the pane: the source was a copy.
    if let Some((mut child, _)) = app.editor.take() {
        let _ = child.kill();
        let _ = child.wait();
        INPUT_PAUSED.store(false, Ordering::SeqCst);
        term::lend(false);
        let _ = term::enter();
    }
    for folder in app.source_folders.drain(..) {
        let _ = std::fs::remove_dir_all(folder);
    }
    app.devtools.cancel_downloads(&mut app.chrome);
    app.chrome.close();
    result
}

impl App {
    /// One cell in device pixels.
    fn cell(&self) -> (u32, u32) {
        let w = self.window;
        if w.width_px > 0 && w.height_px > 0 {
            ((w.width_px / w.cols) as u32, (w.height_px / w.rows) as u32)
        } else {
            self.reported_cell.unwrap_or(FALLBACK_CELL)
        }
    }

    /// The least time between frames from Chrome. None while someone is
    /// using the page; otherwise a page that moves by itself gets ten frames
    /// a second, or two if the pane isn't the one in use, and Chrome is
    /// spared drawing and encoding the rest.
    /// Whether what waits to be drawn can be now: the terminal has taken
    /// the last drawing, and a new frame waits too for the terminal to
    /// have shown the frames before it.
    fn drawable(&mut self, now: Instant) -> bool {
        let wanted = self.undrawn.other || (self.undrawn.frame && self.link.ready(now));
        wanted && term::reached(self.drawn_mark)
    }

    /// Whether to send the page's own pixels where they show softened: the
    /// page has been left alone a while, and the terminal has the rest.
    fn sharpen_due(&mut self, now: Instant) -> bool {
        if self.link.ping_due(now) && term::reached(self.drawn_mark) {
            let mut out = Vec::new();
            self.ask(&mut out);
            term::write(&out);
        }
        self.last_input.elapsed() >= SETTLE
            && !self.sharpen_held
            && self.last_drawn.elapsed() >= self.link.share_gap(self.frame_bytes)
            && self.ascii.is_none()
            && self.sixel.is_none()
            && self.page.soft()
            && self.link.ready(now)
            && term::reached(self.drawn_mark)
    }

    /// Sharpen what shows softened, as much as the link takes in a few
    /// frames' time.
    fn sharpen(&mut self) {
        let mut out = b"\x1b[?2026h".to_vec();
        // A page's pixels come to about a byte each once compressed and
        // encoded, so four frames' budget of bytes is about as many pixels:
        // a pass the user's next scroll waits behind for a quarter of a
        // second at most. `Layers::sharpen` sends at least a row of cells.
        let area = self.link.budget().map_or(u64::MAX, |budget| budget as u64 * 4);
        let Some(sent) = self.page.sharpen(&mut out, area) else {
            // Nothing could be sharpened yet (the page moved ahead of its
            // frame, or placements are crowded): not until the next frame.
            self.sharpen_held = true;
            return;
        };
        crate::trace::event("sharpen", format_args!("{sent}"));
        out.extend_from_slice(b"\x1b[?2026l");
        self.last_drawn = Instant::now();
        self.ask(&mut out);
        term::write(&out);
        self.drawn_mark = term::mark();
    }

    /// End `out`, a drawing, with a status request, to know when the
    /// terminal has it (see `link`): not while the terminal is lent, whose
    /// program would get the answer.
    fn ask(&mut self, out: &mut Vec<u8>) {
        if !term::lent() && self.link.sent(out.len(), Instant::now()) {
            out.extend_from_slice(crate::link::QUERY);
            self.queries += 1;
        }
    }

    fn frame_gap(&self) -> Duration {
        if self.last_input.elapsed() < ACTIVE {
            Duration::ZERO
        } else if self.focused {
            IDLE_GAP.max(self.link.idle_gap(self.frame_bytes))
        } else {
            UNFOCUSED_GAP.max(self.link.idle_gap(self.frame_bytes))
        }
    }

    /// Wipe the screen, images included. The help and what the page asks,
    /// if shown, are drawn again with the next frame.
    fn clear(&mut self) {
        let mut out = b"\x1b[2J".to_vec();
        graphics::delete_all(&mut out);
        term::write(&out);
        self.page.forget();
        if let Some(ascii) = &mut self.ascii {
            ascii.forget();
        }
        self.help_rect = None;
        self.modal_rects.clear();
        self.uncovered.borrow_mut().clear();
        if let Some(sixel) = &mut self.sixel {
            sixel.forget();
        }
        // The logo's black went with the rest.
        if let Some(splash) = &mut self.splash {
            splash.again();
        }
    }

    fn page_rows(&self) -> u16 {
        self.window.rows.saturating_sub(1).max(1)
    }

    /// Size the page's viewport to the cells below the top bar.
    fn layout(&mut self) {
        let (cell_w, cell_h) = self.cell();
        let (cols, rows) = (self.window.cols, self.page_rows());
        // The space for the page, in device pixels.
        let (space_w, space_h) = (cols as f64 * cell_w as f64, rows as f64 * cell_h as f64);
        let (width, height) = match self.fixed {
            // A width alone: as tall as fills the pane once that width fits it.
            Some((width, 0)) => {
                let fit = (space_w / (width as f64 * self.page_scale())).min(1.0);
                let height = (space_h / (self.page_scale() * fit)).floor();
                let cells = |pixels: f64, cell: u32, most: u16| ((pixels / cell as f64).round() as u16).clamp(1, most);
                let shown_w = cells(width as f64 * self.page_scale() * fit, cell_w, cols);
                self.shown = (shown_w, rows);
                (width as f64, height)
            }
            Some((width, height)) => {
                // Shown at its own size if it fits, else shrunk to fit,
                // keeping its shape as nearly as whole cells allow.
                let (frame_w, frame_h) = (width as f64 * self.page_scale(), height as f64 * self.page_scale());
                let fit = (space_w / frame_w).min(space_h / frame_h).min(1.0);
                let cells =
                    |pixels: f64, cell: u32, most: u16| ((pixels * fit / cell as f64).round() as u16).clamp(1, most);
                self.shown = (cells(frame_w, cell_w, cols), cells(frame_h, cell_h, rows));
                (width as f64, height as f64)
            }
            None => {
                self.shown = (cols, rows);
                // Rounded up, so a frame always covers the cells and lines
                // up with them.
                ((space_w / self.page_scale()).ceil(), (space_h / self.page_scale()).ceil())
            }
        };
        log(format_args!(
            "window {:?}, cell {cell_w}x{cell_h} (reported {:?}), viewport {width}x{height}, shown in {:?} cells",
            self.window, self.reported_cell, self.shown
        ));
        self.viewport = (width.round().max(1.0) as u32, height.round().max(1.0) as u32);
        if self.frame.as_deref().is_some_and(|png| !self.fits(png)) {
            self.frame = None;
        }
        self.chrome.resize(self.viewport.0, self.viewport.1, self.scale);
    }

    /// Pane pixels per CSS pixel, zoom included.
    fn page_scale(&self) -> f64 {
        self.scale * self.zoom
    }

    /// Step the zoom up or down through the levels desktop browsers use.
    fn step_zoom(&mut self, up: bool) {
        const LEVELS: [f64; 15] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];
        let next = match up {
            true => LEVELS.iter().find(|level| **level > self.zoom + 0.001),
            false => LEVELS.iter().rev().find(|level| **level < self.zoom - 0.001),
        };
        if let Some(level) = next {
            self.set_zoom(*level);
        }
    }

    fn set_zoom(&mut self, zoom: f64) {
        self.zoom = zoom;
        self.layout();
        self.clear();
    }

    /// Ctrl+0: back to 100%, then ask how wide the page is there, so that
    /// `fit` can zoom out a page too wide for the pane.
    fn zoom_to_fit(&mut self) {
        self.set_zoom(1.0);
        self.fit_request = Some(self.chrome.evaluate_value("document.documentElement.scrollWidth"));
    }

    /// Zoom out so a page `width` CSS pixels wide fits the pane, if it is
    /// wider than the pane at 100%.
    fn fit(&mut self, width: Option<f64>) {
        let Some(width) = width.filter(|width| *width > self.viewport.0 as f64 + 1.0) else { return };
        let zoom = (self.viewport.0 as f64 / width).max(0.25);
        log(format_args!("zoom to fit a page {width} wide: {zoom}"));
        self.set_zoom(zoom);
    }

    /// The help: keys, and what kb knows about the pane and page.
    fn help_lines(&self) -> Vec<String> {
        let mut banner = Vec::new();
        if ui::ART.iter().all(|line| line.chars().count() + 4 <= self.window.cols as usize) {
            banner.extend(ui::ART.iter().map(|line| format!("{}{line}", ui::ART_LINE)));
            banner.push(String::new());
        }
        let mut lines = Vec::new();
        lines.push(format!("{}kb {}: a browser in your terminal", ui::TITLE_LINE, env!("CARGO_PKG_VERSION")));
        lines.push(String::new());
        // The keys as bound now, the first two of each.
        let keys = |action: Action| {
            let all = self.bindings.keys_for(action);
            all.iter().take(2).cloned().collect::<Vec<_>>().join(", ")
        };
        let rows = [
            (Action::Address, "edit the address"),
            (Action::Find, "find on the page; Enter, Shift+Enter: next, previous"),
            (Action::Back, "back (or the mouse's back button)"),
            (Action::Forward, "forward"),
            (Action::Reload, "reload"),
            (Action::Copy, "copy the selection, or the address"),
            (Action::ZoomIn, "zoom in"),
            (Action::ZoomOut, "zoom out"),
            (Action::ZoomReset, "zoom to 100%, or out until the page fits"),
            (Action::Inspect, "inspect an element"),
            (Action::Devtools, "Chrome DevTools (start kb with --devtools)"),
            (Action::NextWindow, "next window: a popup, a new tab (‹ › in the bar)"),
            (Action::PreviousWindow, "previous window"),
            (Action::CloseWindow, "close the window shown (✕ in the bar); on the last one, ask to quit"),
            (Action::Help, "this help"),
            (Action::Quit, "quit (Quit browser in the ⋮ menu asks first)"),
        ]
        .map(|(action, does)| (keys(action), does))
        .into_iter()
        .filter(|(keys, _)| !keys.is_empty())
        .collect::<Vec<_>>();
        // As wide as the widest keys, so each description starts in line.
        let width = rows.iter().map(|(keys, _)| keys.chars().count() + 2).max().unwrap_or(0);
        for (keys, does) in rows {
            lines.push(format!("{keys:<width$}{does}"));
        }
        lines.push(String::new());
        lines.push("\tChange keys in ~/.kittybrowser/keys; kb keys lists them.".to_owned());
        let mut info = vec![String::new()];
        let (cell_w, cell_h) = self.cell();
        for (name, value) in [
            ("page", if self.url.is_empty() { "(none)".to_owned() } else { self.url.clone() }),
            ("zoom", format!("{:.0}%", self.zoom * 100.0)),
            ("viewport", format!("{}x{} CSS pixels", self.viewport.0, self.viewport.1)),
            ("pane", format!("{}x{} cells of {cell_w}x{cell_h} pixels", self.window.cols, self.window.rows)),
            (
                "frames",
                match (self.by_file, self.png_only) {
                    _ if self.ascii.is_some() => "in characters (ASCII mode)".to_owned(),
                    _ if self.sixel.is_some() => "as sixel, each frame whole".to_owned(),
                    (_, true) => "through the pty, whole PNG frames (KB_TRANSFER=png)".to_owned(),
                    (true, false) => "by file, what moved or changed".to_owned(),
                    (false, false) => "through the pty, what moved or changed".to_owned(),
                },
            ),
            ("agents", format!("kb ctl -i {} ...   (kb ctl --help)", self.instance)),
            ("trouble", "kb doctor checks the terminal and Chrome".to_owned()),
        ] {
            info.push(format!("\t{name:<10}{value}"));
        }
        let footer = [String::new(), "\tAny key closes this.                                 by @graiz".to_owned()];

        // In a short pane the banner goes first, then the details, so the
        // keys and the footer always show.
        let room = self.page_rows().saturating_sub(2) as usize;
        let mut all = Vec::new();
        for (with_banner, with_info) in [(true, true), (false, true), (false, false)] {
            all.clear();
            if with_banner {
                all.extend(banner.iter().cloned());
            }
            all.extend(lines.iter().cloned());
            if with_info {
                all.extend(info.iter().cloned());
            }
            all.extend(footer.iter().cloned());
            if all.len() <= room {
                break;
            }
        }
        all
    }

    /// Whether the logo can be drawn: as a kitty image it is sent in a
    /// file, which the terminal must be able to read; as sixel it is sent
    /// whole.
    fn logo_draws(&self) -> bool {
        self.by_file || self.sixel.is_some()
    }

    /// How long until the logo's next frame is due, if one will be. In sixel
    /// a frame is the whole logo sent again, so none is due until the
    /// terminal has taken the last: over a slow link they would pile up in
    /// the writer, and the first page wait behind them.
    fn splash_wait(&self) -> Option<Duration> {
        let splash = self.splash.as_ref().filter(|_| self.logo_draws())?;
        let wait = splash.wait(self.loading)?;
        (self.sixel.is_none() || term::reached(self.drawn_mark)).then_some(wait)
    }

    fn draw_splash(&mut self) {
        let cell = self.cell();
        let (cols, rows) = (self.window.cols, self.page_rows());
        let Some(splash) = &mut self.splash else { return };
        // The bar isn't drawn again here, so the cursor goes back to the
        // address field, not left by the logo for each frame.
        let mut out = b"\x1b[?2026h\x1b7".to_vec();
        if self.help || self.menu.is_some() {
            splash.hide(&mut out, self.loading);
        } else {
            splash.draw(&mut out, cols, rows, cell, 2, self.loading);
        }
        out.extend_from_slice(b"\x1b8");
        // The splash paints the pane black, help, dialogs and all.
        self.help_rect = None;
        self.modal_rects.clear();
        self.tip_rect = None;
        self.render_help(&mut out);
        self.render_menu(&mut out);
        self.render_modal(&mut out);
        out.extend_from_slice(b"\x1b[?2026l");
        term::write(&out);
        if self.sixel.is_some() {
            self.drawn_mark = term::mark();
        }
    }

    /// Show again what a box covered at `rect`, once it is gone: blank
    /// cells show the page image under them, but the page in characters
    /// is in the cells themselves, so it is drawn there again.
    fn uncover(&self, out: &mut Vec<u8>, rect: ui::Rect) {
        ui::blank(out, rect);
        if self.sixel.is_some() && self.ascii.is_none() {
            self.uncovered.borrow_mut().push(rect);
        }
        if let Some(ascii) = &self.ascii {
            // The boxes still drawn, which a wide letter at the edge mustn't
            // be written over.
            let drawn: Vec<ui::Rect> = [self.help_rect, self.tip_rect, self.menu_rect]
                .into_iter()
                .flatten()
                .chain(self.modal_rects.iter().copied())
                .filter(|other| *other != rect)
                .collect();
            ascii.repaint(out, rect, &drawn);
        }
    }

    /// about:ascii: draw the page in characters, or in pixels again. In a
    /// terminal that can't draw images it stays in characters.
    fn toggle_ascii(&mut self) {
        if !self.graphics {
            self.note("This terminal can't draw images, so pages stay in characters");
            return;
        }
        self.draw_in(match self.ascii {
            Some(_) => None,
            None => Some(Style::Blocks { sextants: true }),
        });
    }

    /// Carry out `kb ctl ascii`: on, off, blocks or letters, or with no
    /// mode say how the page is drawn.
    fn set_ascii(&mut self, mode: &str) -> Result<Output, String> {
        let now = self.ascii.as_ref().map(AsciiPage::style);
        if mode.is_empty() {
            return Ok(Output::Text(self.drawn_as(now).to_owned()));
        }
        let wanted = ascii_wanted(mode, now, self.graphics)?;
        if wanted == now {
            return Ok(Output::Text(format!("unchanged: {}", self.drawn_as(now))));
        }
        self.draw_in(wanted);
        Ok(Output::Text(self.drawn_as(wanted).to_owned()))
    }

    /// How the page is drawn in `style`, for kb ctl ascii's answers.
    fn drawn_as(&self, style: Option<Style>) -> &'static str {
        match style {
            Some(Style::Letters) => "the page is drawn in characters: its text as text, the rest in ASCII art",
            Some(Style::Blocks { .. }) => {
                "the page is drawn in characters: its text as text, the rest in block characters"
            }
            None if self.sixel.is_some() => "the page is drawn in pixels, with sixel",
            None => "the page is drawn in pixels, with kitty graphics",
        }
    }

    /// Draw the page in characters in `style`, or with none in pixels again.
    fn draw_in(&mut self, style: Option<Style>) {
        if style.is_none() && self.ascii.is_some() {
            self.chrome.evaluate_everywhere(crate::term::ascii::PLAIN_TYPE);
            self.chrome.evaluate_everywhere(crate::term::ascii::SHOW_TEXT);
        }
        self.ascii = style.map(AsciiPage::new);
        // The logo and the agent's pointer are images, drawn again as
        // needed; the page starts again from a clean screen either way.
        self.splash = None;
        self.cursor = None;
        self.text_wanted = true;
        self.clear();
        self.draw(true);
    }

    /// Kitty graphics mode from the ⋮ menu, where the terminal has both
    /// kitty graphics and sixel: draw the page with kitty graphics, or in
    /// sixel again. In WezTerm it asks first, in a dialog, what may go wrong.
    fn toggle_kitty(&mut self) {
        if self.sixel.is_some() && self.wezterm {
            self.close_menu();
            self.close_help();
            self.dialog = Some(Dialog::kitty(
                "WezTerm",
                "menus show through the page, and pages draw whole each frame, which slowly takes more memory",
            ));
            return;
        }
        self.switch_graphics();
    }

    /// Draw the page with kitty graphics, or in sixel again.
    fn switch_graphics(&mut self) {
        self.sixel = match self.sixel.take() {
            Some(_) => None,
            None => Some(SixelPage::default()),
        };
        self.note(if self.sixel.is_some() { "Pages in sixel" } else { "Pages in kitty graphics" });
        // The logo isn't shown again, and the pointer is drawn again as
        // needed; the page starts again from a clean screen either way.
        self.splash = None;
        self.cursor = None;
        self.clear();
        self.draw(true);
    }

    /// about:ascii-type: in characters, set the page's type to the
    /// terminal's, a letter a cell, or back to its own.
    fn toggle_terminal_type(&mut self) {
        self.terminal_type = !self.terminal_type;
        if !self.terminal_type {
            self.chrome.evaluate_everywhere(crate::term::ascii::PLAIN_TYPE);
        }
        self.note(match (self.ascii.is_some(), self.terminal_type) {
            (true, true) => "Page type: the terminal's",
            (true, false) => "Page type: the page's own",
            (false, true) => "In ASCII mode, the page's type will be the terminal's",
            (false, false) => "In ASCII mode, the page's type will be its own",
        });
        self.text_wanted = true;
    }

    /// In characters, read the page's text again once frames have come
    /// since it was last read, or for a moment after the page was acted on
    /// (not the mouse passing over it), at most
    /// every TEXT_GAP: the script is work for the page, and meanwhile the
    /// letters follow the scroll each frame comes with. Input counts as
    /// well as frames because a scroll over plain text changes no pixels
    /// (its letters are hidden), so Chrome sends no frame for it. A
    /// request with no answer (a page gone) is given up after TEXT_WAIT.
    fn read_text(&mut self) {
        let waiting = self.text_request.is_some() && self.text_asked.elapsed() < TEXT_WAIT;
        let wanted = self.text_wanted || self.last_action.elapsed() < TEXT_AFTER_INPUT;
        if self.ascii.is_none() || !wanted || waiting || self.text_asked.elapsed() < TEXT_GAP {
            return;
        }
        self.text_wanted = false;
        self.text_asked = Instant::now();
        // Set first, so the text is read as laid out in it.
        if self.terminal_type {
            let (cell_w, cell_h) = self.cell();
            let scale = self.page_scale();
            // A viewport set with kb ctl viewport is shrunk to fit its
            // cells, each of which then holds more of the page.
            let cell = match self.fixed {
                Some(_) if self.shown.0 > 0 && self.shown.1 > 0 => {
                    (self.viewport.0 as f64 / self.shown.0 as f64, self.viewport.1 as f64 / self.shown.1 as f64)
                }
                _ => (cell_w as f64 / scale, cell_h as f64 / scale),
            };
            self.chrome.evaluate(&crate::term::ascii::terminal_type(cell));
        }
        self.text_request = Some(self.chrome.evaluate_value(crate::term::ascii::READ_TEXT));
    }

    /// In characters, draw the tip for what the mouse is over beside it,
    /// and give back the cells an old one covered. Drawn with every frame,
    /// as the page's cells under it may change.
    ///
    /// In two steps: the old tip's cells are given back before the boxes
    /// are drawn (a box closing gives back its own), and the new tip drawn
    /// after them, so that a box closing doesn't draw the page over it.
    fn render_tip(&mut self, out: &mut Vec<u8>, layout: Option<(ui::Rect, Vec<String>)>) {
        if let Some((rect, lines)) = layout.filter(|(_, lines)| !lines.is_empty()) {
            ui::render_tip(out, rect, &lines);
            self.tip_rect = Some(rect);
        }
    }

    /// Where the tip goes now, if one is to be shown.
    fn tip_layout(&self) -> Option<(ui::Rect, Vec<String>)> {
        let (col, row) = self.hover_cell;
        let shown = self.ascii.is_some() && !self.help && self.menu.is_none() && self.modal_rects.is_empty();
        let tip = self.tip.as_deref().filter(|_| shown);
        tip.map(|text| ui::tip_box(text, col, row, self.window.cols, self.window.rows))
    }

    /// Give back the cells an old tip covered, unless it is drawn there again.
    fn uncover_tip(&mut self, out: &mut Vec<u8>, layout: Option<&(ui::Rect, Vec<String>)>) {
        if let Some(old) = self.tip_rect.take() {
            if layout.map(|(rect, _)| *rect) != Some(old) {
                self.uncover(out, old);
            }
        }
    }

    /// Draw the help box, if it is open, over whatever is below the bar.
    fn render_help(&mut self, out: &mut Vec<u8>) {
        if !self.help {
            return;
        }
        let lines = self.panel.clone().unwrap_or_else(|| self.help_lines());
        if let Some(old) = self.help_rect.take() {
            self.uncover(out, old);
        }
        self.help_rect = Some(ui::render_box(out, &lines, self.window.cols, self.window.rows));
        // The box, not the address field, has the user's attention.
        out.extend_from_slice(b"\x1b[?25l");
    }

    /// Another window is shown, at `url`. Whether it is loading comes in
    /// its own events.
    fn shown(&mut self, url: String) {
        self.loading = false;
        self.went_to(url);
    }

    /// Ask before quitting, in a dialog as a page's confirm is asked.
    fn ask_quit(&mut self) {
        self.close_menu();
        self.close_help();
        self.dialog = Some(Dialog::quit());
    }

    /// Close the window shown, as a browser's tab closes; the last one is
    /// kb itself, so that asks first.
    fn close_window(&mut self) {
        if self.chrome.windows().1 > 1 {
            self.chrome.close_window();
        } else {
            self.ask_quit();
        }
    }

    fn switch_window(&mut self, step: isize) {
        if let Some(PageEvent::Shown(url)) = self.chrome.switch(step) {
            self.shown(url);
        }
    }

    /// The page shown is at `url` now.
    fn went_to(&mut self, url: String) {
        log(format_args!("url {url}"));
        self.clear_tip();
        self.committed |= url != "about:blank";
        self.history.record(&url);
        self.url = if url == "about:blank" { String::new() } else { url };
        // An empty field waiting for an address gives way to
        // a page opened some other way (by an agent, a link).
        if self.bar.focused() && self.bar.text().is_empty() && !self.url.is_empty() {
            self.bar.blur(&self.url);
        } else if !self.bar.focused() {
            self.bar.set_text(&self.url);
        }
    }

    /// Show the help box, or the panel set for it. The logo, an image,
    /// would cover it, so it is hidden meanwhile.
    fn open_help(&mut self) {
        self.help = true;
        if let Some(splash) = &mut self.splash {
            splash.again();
        }
    }

    fn close_help(&mut self) {
        self.help = false;
        if let Some(splash) = &mut self.splash {
            splash.again();
        }
        if self.panel.take().is_some() {
            self.chrome.evaluate(UNHOVER);
        }
        if let Some(rect) = self.help_rect.take() {
            let mut out = Vec::new();
            self.uncover(&mut out, rect);
            term::write(&out);
        }
        if self.sixel_wiped() {
            self.undrawn.frame = true;
        }
    }

    /// Carry out `kb ctl viewport`: lay the page out at a given size, or go
    /// back to the pane's.
    fn set_viewport(&mut self, size: &str) -> Result<Output, String> {
        let parse = |text: &str| text.parse::<u32>().ok().filter(|n| (50..=10_000).contains(n));
        self.fixed = match size.split_once(['x', 'X']) {
            _ if matches!(size, "reset" | "pane") => None,
            Some((width, height)) => match (parse(width), parse(height)) {
                (Some(width), Some(height)) => Some((width, height)),
                _ => return Err(format!("{size:?} isn't a size; give WIDTHxHEIGHT in CSS pixels, such as 1280x800")),
            },
            // A width alone: as tall as fills the pane (see layout).
            None => match parse(size) {
                Some(width) => Some((width, 0)),
                None => return Err(format!("{size:?} isn't a size; give WIDTH, WIDTHxHEIGHT, or reset")),
            },
        };
        self.layout();
        let (width, height) = self.viewport;
        let (cell_w, _) = self.cell();
        let percent = (self.shown.0 as f64 * cell_w as f64 / (width as f64 * self.page_scale()) * 100.0).round();
        Ok(Output::Text(match self.fixed {
            Some(_) if percent < 99.0 => {
                format!("the viewport is {width}x{height} CSS pixels, shown at {percent}% to fit the pane")
            }
            Some(_) => format!("the viewport is {width}x{height} CSS pixels"),
            None => format!("the viewport follows the pane again: {width}x{height} CSS pixels"),
        }))
    }

    /// Whether a frame was rendered at the size the page is laid out at now,
    /// give or take rounding.
    fn fits(&self, png: &str) -> bool {
        let Some((width, height)) = graphics::png_size(png) else { return false };
        let close = |actual: u32, css: u32| {
            // Chrome renders at its launch scale whatever the zoom: zoomed
            // in, the frame has fewer pixels than the cells and is stretched
            // to fill them; zoomed out, more, and is shrunk.
            let expected = css as f64 * self.scale;
            (actual as f64 - expected).abs() <= (expected / 100.0).max(2.0)
        };
        close(width, self.viewport.0) && close(height, self.viewport.1)
    }

    fn navigate(&mut self, url: &str) {
        self.url = url.to_owned();
        self.loading = true;
        self.bar.blur(url);
        self.chrome.navigate(url);
    }

    fn draw(&mut self, frame: bool) {
        // Synchronized update, so the terminal shows the result in one go.
        let mut out = b"\x1b[?2026h".to_vec();
        let cell = self.cell();
        let frame = frame && (self.splash.is_none() || self.committed);
        if let Some(splash) = self.splash.take_if(|_| frame) {
            splash.remove(&mut out, 2);
        }
        if let Some(png) = self.frame.as_deref().filter(|_| frame) {
            let (cols, rows) = self.shown;
            let scaled = self.fixed.is_some();
            let route = match (self.by_file, self.png_only) {
                // In WezTerm, kitty graphics only as whole frames: kb's
                // layers lay images over the page, which hangs it.
                _ if self.wezterm => Route::Png,
                (_, true) => Route::Png,
                (true, false) => Route::Files,
                (false, false) => Route::Layers,
            };
            let start = std::time::Instant::now();
            // In sixel the agent's pointer is painted into the frame.
            let opacity = self.pointer_opacity();
            let pointer_shows = opacity > 0.0 && !self.pointer_covered();
            let pointer = match &mut self.cursor {
                Some(cursor) if pointer_shows && self.sixel.is_some() => Some(cursor.paint(cell, opacity)),
                Some(cursor) => {
                    if self.sixel.is_some() {
                        cursor.unpaint();
                    }
                    None
                }
                None => None,
            };
            let drawn = match (&mut self.ascii, &mut self.sixel) {
                (Some(ascii), _) => ascii.draw(&mut out, png, cols, rows, 2, self.frame_scroll),
                (None, Some(sixel)) => {
                    // Under tmux the page is drawn around the boxes, which
                    // would delete it when drawn again over it.
                    let holes: Vec<ui::Rect> = [self.help_rect, self.menu_rect, self.tip_rect]
                        .into_iter()
                        .flatten()
                        .chain(self.modal_rects.iter().copied())
                        .collect();
                    // The image is drawn over every box; they are drawn
                    // again on it below, with nothing to give back.
                    self.help_rect = None;
                    self.menu_rect = None;
                    self.tip_rect = None;
                    self.modal_rects.clear();
                    self.uncovered.borrow_mut().clear();
                    let drawn = sixel.draw(&mut out, png, self.frames, cols, rows, cell, 2, pointer, &holes);
                    self.sixel_holes = holes;
                    drawn
                }
                (None, None) => {
                    self.page.set_budget(self.link.budget());
                    let drawn = self.page.draw(&mut out, png, route, scaled, cols, rows, cell, 2);
                    // A frame from before the steps already moved ahead of
                    // it would take the page back: moved ahead again in the
                    // same update, it doesn't.
                    let scroll = self.frame_scroll.1;
                    let scrolling = self.predicted_at.is_some_and(|at| at.elapsed() < PREDICT_CHECK);
                    let way = self.scrolled.map_or(0.0, |(_, way)| way);
                    self.predict_carry = 0.0;
                    self.predicted_to = match self.predicted_to {
                        Some(to) if scrolling && (to - scroll) * way >= 1.0 => {
                            let shift = ((to - scroll) * self.page_scale()).round() as i64;
                            self.page.predict(&mut out, shift).then(|| {
                                crate::trace::event("predicted", format_args!("scroll {to:.1}"));
                                to
                            })
                        }
                        _ => None,
                    };
                    drawn
                }
            };
            crate::trace::event("draw", format_args!("{:.1}ms\t{drawn}", start.elapsed().as_secs_f64() * 1000.0));
            log(format_args!("drew {drawn}"));
        }
        let cols = self.window.cols as usize;
        let badge = self.badge();
        let badge = (!badge.is_empty()).then_some(badge.as_str());
        match &mut self.find {
            Some(field) => {
                ui::render_bar(&mut out, field, cols, self.loading, Some("Find"), badge, self.chrome.windows())
            }
            None => ui::render_bar(&mut out, &mut self.bar, cols, self.loading, None, badge, self.chrome.windows()),
        }
        let tip = self.tip_layout();
        self.uncover_tip(&mut out, tip.as_ref());
        self.render_help(&mut out);
        self.render_menu(&mut out);
        self.render_modal(&mut out);
        self.render_tip(&mut out, tip);
        out.extend_from_slice(b"\x1b[?2026l");
        if frame {
            self.frame_bytes = out.len();
            self.last_drawn = Instant::now();
            self.sharpen_held = false;
            // The frame drawn is what shows, unless moved ahead again.
            if self.predicted_to.is_none() {
                self.predicted_at = None;
            }
        }
        if frame {
            self.ask(&mut out);
        }
        term::write(&out);
        if frame {
            crate::trace::event("written", format_args!("{} bytes\t{}", out.len(), term::mark()));
        }
        // Under the logo, in sixel, a box that closed took the logo's pixels
        // in its cells with it: the logo is drawn again, whole.
        if !self.uncovered.borrow().is_empty() {
            if let Some(splash) = &mut self.splash {
                splash.again();
            }
        }
        // A box that closed took the sixel pixels under it with it; and
        // under tmux, a box that opened or moved over the page deleted it.
        // The frame is drawn again as the main loop draws Chrome's, once the
        // terminal has taken what was written.
        if self.sixel_wiped() || self.sixel_holes_moved() {
            self.undrawn.frame = true;
        }
    }

    /// Under tmux, whether the boxes over the page aren't the ones the last
    /// sixel frame was drawn around.
    fn sixel_holes_moved(&self) -> bool {
        if self.sixel.is_none() || self.ascii.is_some() || std::env::var_os("TMUX").is_none() {
            return false;
        }
        let mut boxes: Vec<ui::Rect> = [self.help_rect, self.menu_rect, self.tip_rect]
            .into_iter()
            .flatten()
            .chain(self.modal_rects.iter().copied())
            .collect();
        let mut holes = self.sixel_holes.clone();
        let key = |r: &ui::Rect| (r.row, r.col, r.width, r.height);
        boxes.sort_by_key(key);
        holes.sort_by_key(key);
        boxes != holes && self.frame.is_some() && (self.splash.is_none() || self.committed)
    }

    /// In sixel, whether cells were blanked that no box covers now, so the
    /// frame must be drawn again to put the page back there; and whether it
    /// can be (not under the logo). Forgets the blanked cells either way.
    fn sixel_wiped(&self) -> bool {
        let uncovered = std::mem::take(&mut *self.uncovered.borrow_mut());
        let boxes: Vec<ui::Rect> = [self.help_rect, self.menu_rect, self.tip_rect]
            .into_iter()
            .flatten()
            .chain(self.modal_rects.iter().copied())
            .collect();
        let wiped = uncovered.iter().any(|rect| !boxes.iter().any(|over| covers(*over, *rect)));
        wiped && self.frame.is_some() && (self.splash.is_none() || self.committed)
    }

    /// Draw what the page asks over it: the file chooser, then a dialog on
    /// top. The cursor goes to the field being typed in, if any.
    fn render_modal(&mut self, out: &mut Vec<u8>) {
        for rect in std::mem::take(&mut self.modal_rects) {
            self.uncover(out, rect);
        }
        let (cols, rows) = (self.window.cols, self.window.rows);
        if self.picker.is_none() && self.dialog.is_none() {
            // Not kept while nothing needs it: a frame is megabytes decoded.
            self.shade = None;
            return;
        }
        self.update_shade();
        let shade = self.shade.as_ref().map(|(_, _, shade)| shade);
        let mut cursor = None;
        if let Some(picker) = &mut self.picker {
            let (rect, at) = picker.render(out, cols, rows, shade);
            self.modal_rects.push(rect);
            cursor = at;
        }
        if let Some(dialog) = &mut self.dialog {
            let (rect, at) = dialog.render(out, cols, rows, shade);
            self.modal_rects.push(rect);
            cursor = at;
        }
        if self.modal_rects.is_empty() {
            return;
        }
        match cursor {
            Some((col, row)) => out.extend_from_slice(format!("\x1b[{row};{col}H\x1b[6 q\x1b[?25h").as_bytes()),
            None => out.extend_from_slice(b"\x1b[?25l"),
        }
    }

    /// Decode the page's frame for the boxes' shadow when a box opens, and
    /// again for a newer frame at most every SHADE_AGE: a page that moves
    /// under the file chooser would otherwise be decoded on every frame, on
    /// the thread that must never wait, for a colour no one sees change.
    /// None before the first frame, and while the logo shows.
    fn update_shade(&mut self) {
        let Some(frame) = self.frame.as_deref().filter(|_| self.splash.is_none()) else {
            self.shade = None;
            return;
        };
        let page = ui::Rect { col: 1, row: 2, width: self.shown.0, height: self.shown.1 };
        match &mut self.shade {
            Some((seen, when, shade)) if *seen == self.frames || when.elapsed() < SHADE_AGE => shade.page = page,
            _ => {
                let started = Instant::now();
                let pixels = crate::base64::decode(frame).and_then(|bytes| graphics::decode_png(&bytes, Vec::new()));
                if let Some(pixels) = &pixels {
                    log(format_args!(
                        "decoded the frame for the shadow, {}x{}, in {:?}",
                        pixels.width,
                        pixels.height,
                        started.elapsed()
                    ));
                }
                self.shade = pixels.map(|pixels| (self.frames, started, crate::modal::Shade { pixels, page }));
            }
        }
    }

    /// Show what the pages ask that is new, and stop showing what they no
    /// longer ask. Returns whether anything changed.
    fn sync_questions(&mut self) -> bool {
        let mut changed = false;
        match self.devtools.dialog().cloned() {
            // kb's own question is answered first; the page's waits for it.
            Some(_) if self.dialog.as_ref().is_some_and(|dialog| dialog::is_kbs(dialog.id)) => {}
            Some(question) if self.dialog.as_ref().map(|dialog| dialog.id) != Some(question.id) => {
                if let Asking::Dialog { kind, message, default } = &question.asking {
                    self.dialog =
                        Some(Dialog::new(question.id, Kind::from_name(kind), &question.url, message, default));
                    self.close_help();
                    changed = true;
                }
            }
            Some(_) => {}
            // kb's own question isn't the page's to take away.
            None if self.dialog.as_ref().is_some_and(|dialog| dialog::is_kbs(dialog.id)) => {}
            None => changed |= self.dialog.take().is_some(),
        }
        match self.devtools.chooser().cloned() {
            Some(question) => {
                let Asking::Files { multiple, accept, .. } = &question.asking else { return changed };
                match &mut self.picker {
                    Some(picker) if picker.id == question.id => {
                        if picker.accept() != accept {
                            picker.set_accept(accept);
                            changed = true;
                        }
                    }
                    _ => {
                        let home = crate::platform::home_or_root();
                        let start = self.last_folder.clone().unwrap_or(home);
                        self.picker = Some(Picker::new(question.id, *multiple, accept, &question.url, &start));
                        self.close_help();
                        changed = true;
                    }
                }
            }
            None => changed |= self.picker.take().is_some(),
        }
        changed
    }

    /// A key while the page asks something: it goes to the dialog, or the
    /// file chooser under it.
    fn modal_key(&mut self, key: &Key) {
        if let Some(dialog) = &mut self.dialog {
            if let dialog::Outcome::Answer(ok, typed) = dialog.key(key) {
                self.answer_dialog(ok, typed);
            }
        } else if let Some(picker) = &mut self.picker {
            match picker.key(key) {
                picker::Outcome::Stay => {}
                picker::Outcome::Choose(files) => self.answer_files(&files),
                picker::Outcome::Cancel => self.answer_files(&[]),
            }
        }
    }

    /// Say in the pane that kb turned down the page's passkey request, for
    /// PASSKEY_SHOWN or until dismissed. A dialog already up, the page's or
    /// kb's, is left to be answered first; the agent's answer and the
    /// console say it anyway.
    fn passkey_refused(&mut self) {
        if self.dialog.is_none() {
            let mut dialog = Dialog::passkey(&self.url);
            dialog.closes_in = Some(PASSKEY_SHOWN.as_secs());
            self.dialog = Some(dialog);
            self.passkey_shown = Some(Instant::now());
        }
    }

    fn answer_dialog(&mut self, ok: bool, typed: Option<String>) {
        let Some(dialog) = self.dialog.take() else { return };
        if dialog.id == dialog::PASSKEY {
            return;
        }
        if dialog.id == dialog::QUIT {
            self.quit_clicked = ok;
            return;
        }
        if dialog.id == dialog::KITTY {
            if ok {
                self.switch_graphics();
            }
            return;
        }
        self.devtools.answer_dialog(dialog.id, ok, typed, &mut self.chrome);
        if dialog.kind() == Kind::BeforeUnload && !ok {
            // Staying: the page and its address are as they were.
            self.loading = false;
            self.url = self.chrome.url().to_owned();
            self.bar.blur(&self.url);
        }
    }

    fn answer_files(&mut self, files: &[std::path::PathBuf]) {
        let Some(picker) = self.picker.take() else { return };
        self.last_folder = Some(picker.folder().to_owned());
        self.devtools.answer_files(picker.id, files, &mut self.chrome);
    }

    /// The mouse while the page asks something: only the box answers it.
    fn modal_mouse(&mut self, mouse: Mouse) -> bool {
        let (cell_w, cell_h) = self.cell();
        let (col, row) = if self.pixel_mouse && !mouse.cell_coordinates {
            (mouse.x as usize / cell_w.max(1) as usize + 1, mouse.y as usize / cell_h.max(1) as usize + 1)
        } else {
            (mouse.x as usize, mouse.y as usize)
        };
        match mouse.kind {
            MouseKind::Move => {
                let over = match (&self.dialog, &self.picker) {
                    (Some(dialog), _) => dialog.over_button(col, row),
                    (None, Some(picker)) => picker.over_button(col, row),
                    _ => false,
                };
                self.set_pointer(if over { "pointer" } else { "default" });
                return false;
            }
            MouseKind::Press if mouse.button == Some(Button::Left) => {
                if let Some(dialog) = &mut self.dialog {
                    if let dialog::Outcome::Answer(ok, typed) = dialog.click(col, row) {
                        self.answer_dialog(ok, typed);
                    }
                } else if let Some(picker) = &mut self.picker {
                    match picker.click(col, row, mouse.ctrl) {
                        picker::Outcome::Stay => {}
                        picker::Outcome::Choose(files) => self.answer_files(&files),
                        picker::Outcome::Cancel => self.answer_files(&[]),
                    }
                }
            }
            MouseKind::Wheel(_, dy) if self.dialog.is_none() => {
                if let Some(picker) = &mut self.picker {
                    picker.wheel(dy as isize);
                }
            }
            _ => return false,
        }
        true
    }

    /// Open the find field in the address bar's place.
    fn open_find(&mut self) {
        let mut field = AddressBar::default();
        field.set_text(&self.find_text);
        field.focus();
        self.find = Some(field);
    }

    /// Change the find field's text and search for the result as it is
    /// typed, staying on the current match while it still matches.
    fn find_edit(&mut self, change: impl FnOnce(&mut AddressBar)) {
        let Some(field) = &mut self.find else { return };
        change(field);
        let text = field.text();
        if text != self.find_text {
            self.find_text = text;
            self.find_in_page(false, true);
        }
    }

    /// Select the next (or previous) place the page shows the find text and
    /// scroll to it. `restart` searches from the start of the current match
    /// rather than past it.
    fn find_in_page(&mut self, backwards: bool, restart: bool) {
        let text = serde_json::to_string(&self.find_text).unwrap_or_default();
        self.chrome.evaluate(&format!(
            "(() => {{ const s = getSelection(); if ({text} === '') return s.removeAllRanges(); \
             if ({restart} && s.rangeCount) s.collapseToStart(); \
             return window.find({text}, false, {backwards}, true); }})()"
        ));
    }

    fn find_key(&mut self, key: &Key) {
        let Some(field) = &mut self.find else { return };
        match (key.code, field.key(key)) {
            (KeyCode::Enter, _) => self.find_in_page(key.shift, false),
            (_, Edit::Cancel) => self.find = None,
            (_, Edit::Typed | Edit::Changed) => self.find_edit(|_| {}),
            (_, Edit::Submit) => {}
        }
    }

    /// Handle a key. Returns whether to quit.
    fn on_key(&mut self, key: Key) -> bool {
        let focused = self.bar.focused();
        if self.menu.is_some() {
            // The keys that opened it close it, and quitting still quits.
            match self.bindings.action(&key, true) {
                Some(Action::Quit) => return true,
                Some(Action::Menu) => {
                    self.close_menu();
                    return false;
                }
                _ => {}
            }
            let Some(menu) = &mut self.menu else { return false };
            match menu.key(&key) {
                menu::Outcome::Stay => {}
                menu::Outcome::Close => self.close_menu(),
                menu::Outcome::Choose(item) => self.choose(item),
                menu::Outcome::Zoom(step) => self.zoom_from_menu(step),
            }
            return false;
        }
        if self.inspecting && key.code == KeyCode::Esc {
            self.stop_inspecting();
            return false;
        }
        match self.bindings.action(&key, focused || self.find.is_some()) {
            Some(Action::Quit) => return true,
            Some(action) if self.perform(action, &key) => return false,
            _ => {}
        }
        match key.code {
            _ if self.find.is_some() => self.find_key(&key),
            // The page hears Command+A and Command+X as select all and cut;
            // other Command keys have no meaning there.
            KeyCode::Char('a' | 'x') if key.cmd && !focused => self.chrome.key(&Key { ctrl: true, cmd: false, ..key }),
            _ if key.cmd => {}
            _ if focused => match self.bar.key(&key) {
                Edit::Changed => {}
                Edit::Typed => {
                    let completion = self.history.complete(&self.bar.typed());
                    self.bar.set_completion(completion);
                }
                Edit::Cancel => self.bar.blur(&self.url),
                Edit::Submit if self.bar.text().trim() == "about:ascii" => {
                    self.bar.blur(&self.url);
                    self.toggle_ascii();
                }
                Edit::Submit if self.bar.text().trim() == "about:ascii-type" => {
                    self.bar.blur(&self.url);
                    self.toggle_terminal_type();
                }
                Edit::Submit => match ui::normalize_url(&self.bar.text()) {
                    Some(url) => self.navigate(&url),
                    None => self.bar.blur(&self.url),
                },
            },
            _ => self.chrome.key(&key),
        }
        false
    }

    /// Carry out a bound action. Returns false if it doesn't apply now, so
    /// the key goes on as if unbound.
    fn perform(&mut self, action: Action, key: &Key) -> bool {
        match action {
            Action::Address => {
                self.find = None;
                self.bar.focus();
            }
            Action::Find => self.open_find(),
            Action::FindNext | Action::FindPrevious if self.find_text.is_empty() => return false,
            Action::FindNext => self.find_in_page(false, false),
            Action::FindPrevious => self.find_in_page(true, false),
            Action::Back => self.chrome.back(),
            Action::Forward => self.chrome.forward(),
            Action::Reload => self.chrome.reload(),
            // With one window, the key goes to the page.
            Action::NextWindow | Action::PreviousWindow if self.chrome.windows().1 == 1 => return false,
            Action::NextWindow => self.switch_window(1),
            Action::PreviousWindow => self.switch_window(-1),
            Action::CloseWindow => self.close_window(),
            Action::ZoomIn => self.step_zoom(true),
            Action::ZoomOut => self.step_zoom(false),
            Action::ZoomReset => self.zoom_to_fit(),
            Action::Help => self.open_help(),
            Action::Copy => {
                // The field being edited, or the page: the page reports what
                // it copies, and kb passes it to the clipboard.
                let field = match &self.find {
                    Some(field) => Some(field.text()),
                    None => self.bar.focused().then(|| self.bar.text()),
                };
                match field {
                    Some(text) => self.copy(&text),
                    None => self.chrome.key(&Key { code: KeyCode::Char('c'), ctrl: true, cmd: false, ..*key }),
                }
            }
            Action::Menu => self.open_menu(),
            Action::Inspect if self.inspecting => self.stop_inspecting(),
            Action::Inspect => self.start_inspecting(),
            Action::Devtools => {
                if let Err(error) = self.chrome.open_devtools() {
                    self.note(&format!("{error} (Ctrl+Shift+C inspects without it)"));
                } else {
                    self.note("DevTools opened in Chrome");
                }
            }
            Action::Quit | Action::None => return false,
        }
        true
    }

    /// What the bar shows after the address: a note or the mode, the
    /// spinner, a download's progress, the zoom. Empty when there's none.
    fn badge(&self) -> String {
        let mut badge = String::new();
        if let Some((note, _)) = &self.notice {
            badge.push_str(note);
            badge.push(' ');
        } else if self.inspecting && !self.picks.is_empty() {
            badge.push_str("Pick: click the element you mean, Esc to cancel ");
        } else if self.inspecting {
            badge.push_str("Inspect: click an element, Esc to stop ");
        }
        if self.loading {
            const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
            let step = (self.started.elapsed().as_millis() / TICK.as_millis()) as usize;
            badge.push(SPINNER[step % SPINNER.len()]);
        }
        if let Some(downloading) = self.devtools.downloading() {
            if !badge.is_empty() {
                badge.push(' ');
            }
            badge.push_str(&downloading);
        }
        if (self.zoom - 1.0).abs() > 0.001 {
            if !badge.is_empty() {
                badge.push(' ');
            }
            badge.push_str(&format!("{:.0}%", self.zoom * 100.0));
        }
        badge.trim_end().to_owned()
    }

    /// Draw the ⋮ menu, if it is open, below the bar.
    fn render_menu(&mut self, out: &mut Vec<u8>) {
        if let Some(old) = self.menu_rect.take() {
            // Blank cells show the page image under them again.
            self.uncover(out, old);
        }
        let Some(menu) = &self.menu else { return };
        // The first key bound to each item's action, as Chrome shows them.
        let bindings = &self.bindings;
        let keys = |item: menu::Item| {
            item.action().and_then(|action| bindings.keys_for(action).into_iter().next()).unwrap_or_default()
        };
        self.menu_rect = Some(menu.render(out, self.window.cols, self.zoom, keys));
    }

    fn open_menu(&mut self) {
        self.close_help();
        let offer = menu::Offer {
            windows: self.chrome.windows().1,
            devtools: self.chrome.has_devtools(),
            images: self.graphics,
            in_ascii: self.ascii.is_some(),
            // In characters there are no images to draw either way.
            in_kitty: (self.support.kitty && self.support.sixel && self.ascii.is_none())
                .then_some(self.sixel.is_none()),
        };
        self.menu = Some(Menu::new(offer));
        if let Some(splash) = &mut self.splash {
            splash.again();
        }
    }

    fn close_menu(&mut self) {
        self.menu = None;
        if let Some(splash) = &mut self.splash {
            splash.again();
        }
    }

    /// Zoom from the menu's zoom row, as the keys do, leaving it open to
    /// zoom again; it shows the new zoom when next drawn.
    fn zoom_from_menu(&mut self, step: menu::Zoom) {
        match step {
            menu::Zoom::In => self.step_zoom(true),
            menu::Zoom::Out => self.step_zoom(false),
            menu::Zoom::Reset => self.zoom_to_fit(),
        }
    }

    /// Do what the menu's item is for.
    fn choose(&mut self, item: menu::Item) {
        self.close_menu();
        match item {
            menu::Item::ViewSource => {
                self.source_request = Some(self.chrome.evaluate_value(SOURCE));
            }
            menu::Item::Network => {
                self.network_request = Some(self.chrome.evaluate_value(TIMINGS));
            }
            menu::Item::Ascii => self.toggle_ascii(),
            menu::Item::Kitty => self.toggle_kitty(),
            // The key quits at once; from the menu, it asks first.
            menu::Item::Quit => self.ask_quit(),
            // A popup may have closed while the menu was open: then there
            // is only kb's own window, which this item never offered.
            menu::Item::CloseWindow if self.chrome.windows().1 == 1 => {}
            // The rest do what their keys do.
            _ => {
                if let Some(action) = item.action() {
                    let key = Key { code: KeyCode::Enter, ctrl: false, alt: false, shift: false, cmd: false };
                    self.perform(action, &key);
                }
            }
        }
    }

    /// Open `html`, the page's source, in the user's editor in this pane, as
    /// git does for a commit message: kb lends the terminal to the editor and
    /// takes it back when the editor exits (see `check_editor`). Meanwhile kb
    /// goes on working, agents' commands included; only its drawing waits.
    /// The file is kb's own and private, and stays until kb quits, as an
    /// editor that opens a window of its own and exits at once still reads
    /// it.
    fn view_source(&mut self, html: &str) {
        if self.editor.is_some() {
            return;
        }
        let folder = match crate::files::private_temp_dir("kb-source-") {
            Ok(folder) => folder,
            Err(error) => return self.note(&format!("Couldn't save the source: {error}")),
        };
        let path = folder.join(source_name(&self.url));
        let written = crate::files::write_new(&path, html.as_bytes(), 0o600);
        self.source_folders.push(folder);
        if let Err(error) = written {
            return self.note(&format!("Couldn't save the source: {error}"));
        }
        let editor = ["VISUAL", "EDITOR"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.trim().is_empty()))
            .unwrap_or_else(|| if cfg!(windows) { "notepad.exe" } else { "vi" }.to_owned());
        self.await_answers();
        INPUT_PAUSED.store(true, Ordering::SeqCst);
        term::leave();
        term::lend(true);
        // Through the shell, as $EDITOR can carry arguments (code --wait);
        // the file is passed as $1, never read as part of the command.
        #[cfg(unix)]
        let child =
            std::process::Command::new("sh").arg("-c").arg(format!("{editor} \"$1\"")).arg("sh").arg(&path).spawn();
        // Through cmd for the same reason. cmd has no $1, so the path goes in
        // the command, quoted: a Windows path can't hold a quote to end it.
        // /S takes the outer quotes off and leaves the rest as it is.
        #[cfg(windows)]
        let child = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd").raw_arg(format!("/S /C \"{editor} \"{}\"\"", path.display())).spawn()
        };
        match child {
            Ok(child) => self.editor = Some((child, editor)),
            Err(error) => {
                self.take_terminal_back();
                self.note(&format!("Couldn't start {editor}: {error}"));
            }
        }
    }

    /// Take the pane back once the editor has exited.
    fn check_editor(&mut self) {
        let Some((child, editor)) = &mut self.editor else { return };
        let status = match child.try_wait() {
            Ok(None) => return,
            Ok(Some(status)) => Ok(status),
            Err(error) => Err(error),
        };
        let editor = editor.clone();
        self.editor = None;
        self.take_terminal_back();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => self.note(&format!("{editor} ended: {status}")),
            Err(error) => self.note(&format!("Lost track of {editor}: {error}")),
        }
    }

    /// Wait a moment for the answers to status requests still to come, so
    /// that they reach kb rather than the program the terminal is lent to,
    /// as keys it didn't type.
    ///
    /// As long as the link takes to answer for what is on its way (frames
    /// are paced so that is little), within limits. Answers lost earlier
    /// are not waited for again: the count starts afresh each time.
    fn await_answers(&mut self) {
        let start = Instant::now();
        let most = self.link.drain_time().clamp(Duration::from_millis(300), Duration::from_secs(2));
        while ANSWERS.load(Ordering::SeqCst) < self.queries && start.elapsed() < most {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.queries = ANSWERS.load(Ordering::SeqCst);
        self.link.forget();
    }

    fn take_terminal_back(&mut self) {
        self.link.forget();
        term::lend(false);
        let _ = term::enter();
        INPUT_PAUSED.store(false, Ordering::SeqCst);
        self.clear();
        self.draw(true);
    }

    /// Draw the agent's cursor for this moment, or take it away: it shows
    /// while the address field is orange and fades out after, and steps
    /// aside for anything drawn over the page.
    fn move_cursor(&mut self) {
        // In characters there is no pointer to draw. In kitty graphics in
        // WezTerm, the pointer moving over the page would hang it.
        if self.ascii.is_some() || (self.wezterm && self.sixel.is_none()) {
            return;
        }
        let opacity = self.pointer_opacity();
        if opacity == 0.0 {
            self.agent_last = None;
        }
        let covered = self.pointer_covered();
        let point = self.devtools.take_agent_point().map(|point| self.to_pane(point));
        // It first appears in the middle of the page, if not where the
        // agent is acting.
        let middle = self.to_pane((self.viewport.0 as f64 / 2.0, self.viewport.1 as f64 / 2.0));
        let cell = self.cell();
        let cursor = self.cursor.get_or_insert_with(|| AgentCursor::new(point.unwrap_or(middle)));
        if let Some(point) = point {
            cursor.aim(point);
        }
        // In sixel it is painted into the frame, so the whole frame is drawn
        // again to move it: only when it has moved or faded, at most every
        // SIXEL_POINTER_GAP; and once more without it when it goes.
        if self.sixel.is_some() {
            let shows = opacity > 0.0 && !covered;
            let moved = cursor.paint_due(opacity) && cursor.due_after(SIXEL_POINTER_GAP);
            let drawable = self.frame.is_some() && (self.splash.is_none() || self.committed);
            if !drawable {
                // Nothing to paint it into; the next frame is drawn without it.
                cursor.unpaint();
            } else if ((shows && moved) || (!shows && cursor.shown())) && term::reached(self.drawn_mark) {
                // Like a frame from Chrome, only once the terminal has taken
                // the last one: over a slow link, moves would otherwise pile
                // up whole frames in the writer.
                self.draw(true);
                self.drawn_mark = term::mark();
            }
            return;
        }
        let mut out = Vec::new();
        if opacity > 0.0 && !covered {
            if cursor.due() {
                cursor.draw(&mut out, cell, opacity);
            }
        } else {
            cursor.hide(&mut out);
        }
        if !out.is_empty() {
            // Placing it moves the terminal's cursor: put that back where
            // the bar left it, in the address field if it is being typed in.
            let mut wrapped = b"\x1b7".to_vec();
            wrapped.extend_from_slice(&out);
            wrapped.extend_from_slice(b"\x1b8");
            term::write(&wrapped);
        }
    }

    /// How solid the agent's pointer is now: whole while the address field
    /// is orange, fading for a moment after, then gone.
    fn pointer_opacity(&self) -> f64 {
        match self.agent_last.map(|at| at.elapsed()) {
            Some(since) if since < DRIVEN => 1.0,
            Some(since) if since < DRIVEN + cursor::FADE => {
                1.0 - (since - DRIVEN).as_secs_f64() / cursor::FADE.as_secs_f64()
            }
            _ => 0.0,
        }
    }

    /// Whether something drawn over the page hides the agent's pointer.
    fn pointer_covered(&self) -> bool {
        self.splash.is_some()
            || self.help
            || self.menu.is_some()
            || self.dialog.is_some()
            || self.picker.is_some()
            || self.inspecting
    }

    /// A point on the page, in CSS pixels in the window, as pixels from the
    /// pane's top left.
    fn to_pane(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let (cell_w, cell_h) = self.cell();
        let (cell_w, cell_h) = (cell_w as f64, cell_h as f64);
        let across = self.shown.0 as f64 * cell_w / self.viewport.0.max(1) as f64;
        let down = self.shown.1 as f64 * cell_h / self.viewport.1.max(1) as f64;
        (x * across, cell_h + y * down)
    }

    /// What a column of the top bar holds, as it is drawn now.
    fn bar_hit(&self, col: usize) -> Hit {
        let badge = self.badge();
        ui::hit(col, self.window.cols as usize, self.chrome.windows(), (!badge.is_empty()).then_some(badge.as_str()))
    }

    /// Show a short note at the right of the bar.
    fn note(&mut self, text: &str) {
        // A note can quote the page.
        self.notice = Some((term::drawable(text), Instant::now()));
    }

    /// Put text on the system clipboard, through the terminal.
    fn copy(&mut self, text: &str) {
        log(format_args!("copy {} characters", text.chars().count()));
        if text.is_empty() {
            self.note("Nothing to copy");
            return;
        }
        term::copy(text);
        let count = text.chars().count();
        self.note(&format!("Copied {count} character{}", if count == 1 { "" } else { "s" }));
    }

    fn stop_inspecting(&mut self) {
        self.inspecting = false;
        self.inspect_for_pick = false;
        self.chrome.evaluate(UNHOVER);
        for (reply, _) in self.picks.drain(..) {
            let _ = reply.send(Err("the user stopped picking without choosing an element".to_owned()));
        }
    }

    /// Fail the picks no one answered in time, and leave inspect mode once
    /// none is waiting.
    fn expire_picks(&mut self) {
        let now = Instant::now();
        self.picks.retain(|(reply, deadline)| {
            if *deadline <= now {
                let _ = reply.send(Err(
                    "nothing was picked in time; ask the user to click the element in the pane, then pick again"
                        .to_owned(),
                ));
            }
            *deadline > now
        });
        if self.picks.is_empty() && self.inspecting && self.inspect_for_pick {
            self.stop_inspecting();
        }
    }

    fn start_inspecting(&mut self) {
        self.close_help();
        self.inspecting = true;
    }

    /// Handle Chrome's reply to a request the app made. Returns whether it
    /// was one.
    fn reply(&mut self, id: u64, message: &serde_json::Value) -> bool {
        if self.pointer_request == Some(id) {
            self.pointer_request = None;
            let value = message["result"]["result"]["value"].as_str().unwrap_or("default");
            let (shape, tip) = value.split_once('\n').map_or((value, None), |(shape, tip)| (shape, Some(tip)));
            let shape = if POINTERS.contains(&shape) { shape } else { "default" };
            self.set_pointer(shape);
            // Not an answer asked before the tip was taken away (a scroll,
            // a click), nor one for the bar the mouse has moved onto.
            // Nor one for a point the mouse has since left.
            let fresh = self.tip_cleared < self.pointer_asked && self.hover_cell.1 > 1 && self.pointer_next.is_none();
            self.tip = tip.filter(|_| self.ascii.is_some() && fresh).map(str::to_owned);
            if let Some((x, y)) = self.pointer_next.take() {
                self.ask_pointer(x, y);
            }
            return true;
        }
        if self.source_request == Some(id) {
            self.source_request = None;
            match message["result"]["result"]["value"].as_str() {
                Some(html) => {
                    let html = html.to_owned();
                    self.view_source(&html);
                }
                None => self.note("Couldn't read the page's source"),
            }
            return true;
        }
        if self.network_request == Some(id) {
            self.network_request = None;
            let lines = network_lines(&message["result"]["result"]["value"], self.devtools.failed_requests());
            self.panel = Some(lines);
            self.open_help();
            return true;
        }
        if self.describe_request == Some(id) {
            self.describe_request = None;
            let value = &message["result"]["result"]["value"];
            let mut lines: Vec<String> =
                value["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(str::to_owned)).collect();
            if lines.is_empty() {
                // Nothing was under the click: keep picking for whoever waits.
                self.inspecting = !self.picks.is_empty();
                self.inspect_for_pick = self.inspecting && self.describe_for_pick;
                return true;
            }
            if self.describe_for_pick && self.picks.is_empty() {
                // The pick ran out as the user clicked: it isn't theirs to
                // copy, nor to show.
                self.chrome.evaluate(UNHOVER);
                return true;
            }
            if self.describe_for_pick {
                // Asked for by kb ctl pick: the answer goes there, and the
                // user's clipboard is left alone.
                let answer = picked(&lines);
                for (reply, _) in self.picks.drain(..) {
                    let _ = reply.send(Ok(Output::Text(answer.clone())));
                }
                self.chrome.evaluate(UNHOVER);
                let selector = value["selector"].as_str().unwrap_or("the element");
                self.note(&format!("Picked {selector}"));
                return true;
            }
            if let Some(selector) = value["selector"].as_str() {
                term::copy(selector);
            }
            let again = self.bindings.keys_for(Action::Inspect).into_iter().next().unwrap_or_default();
            lines.push(String::new());
            lines.push(format!("\tThe selector is copied. {again} inspects another; any key closes this."));
            self.panel = Some(lines);
            self.open_help();
            return true;
        }
        false
    }

    /// Ask which pointer the page wants at a point, one question at a time.
    fn ask_pointer(&mut self, x: f64, y: f64) {
        if self.pointer_request.is_some() {
            self.pointer_next = Some((x, y));
            return;
        }
        let tips = self.ascii.is_some();
        self.pointer_asked = Instant::now();
        self.pointer_request = Some(self.chrome.evaluate_value(&format!("{POINTER}({x}, {y}, {tips})")));
    }

    /// Take the tip away, and any answer still coming for it.
    fn clear_tip(&mut self) {
        self.tip = None;
        self.tip_cleared = Instant::now();
        // Drawn away now, not with whatever is drawn next.
        if self.tip_rect.is_some() {
            self.undrawn.other = true;
        }
    }

    fn set_pointer(&mut self, shape: &str) {
        if self.pointer != shape {
            log(format_args!("pointer {shape}"));
            self.pointer = shape.to_owned();
            term::pointer(shape);
        }
    }

    /// Match the bar to the terminal, and pages' colour scheme to its
    /// background, unless one was chosen.
    fn follow_terminal_colors(&mut self) {
        let (Some(fg), Some(bg)) = (self.term_fg, self.term_bg) else { return };
        ui::use_terminal_colors(fg, bg);
        if self.dark.is_none() {
            self.chrome.color_scheme(Some(ui::is_dark(bg)));
        }
    }

    /// Carry out `kb ctl scheme`: dark, light, or auto (follow the terminal).
    fn set_scheme(&mut self, scheme: &str) -> Result<Output, String> {
        self.dark = match scheme {
            "dark" => Some(true),
            "light" => Some(false),
            "auto" => None,
            other => return Err(format!("scheme takes dark, light or auto, not {other:?}")),
        };
        let effective = self.dark.or(self.term_bg.map(ui::is_dark));
        self.chrome.color_scheme(effective);
        let said = match (self.dark, effective) {
            (Some(true), _) => "pages are told the user prefers dark".to_owned(),
            (Some(false), _) => "pages are told the user prefers light".to_owned(),
            (None, Some(dark)) => {
                format!("following the terminal: {}", if dark { "dark" } else { "light" })
            }
            (None, None) => "following the terminal, which hasn't said its colours: pages get their default".to_owned(),
        };
        Ok(Output::Text(said))
    }

    /// Send the page what the glide says it is owed.
    fn glide(&mut self) {
        if let Some(step) = self.glide.due(Instant::now()) {
            self.glided = Instant::now();
            let WheelAt { x, y, modifiers } = self.glide_at;
            crate::trace::event("send", format_args!("0\t{step:.1}"));
            self.chrome.wheel(x, y, 0.0, step, modifiers);
            self.predict(step);
        }
    }

    /// Move what shows by a glide `step` (CSS pixels) at once, without
    /// waiting for Chrome's frame, while the page is seen to scroll that
    /// way: what comes into view is blank until the frame comes, about
    /// Chrome's 20 to 50 ms later. Not when the page last stood still or
    /// went the other way (at its end, or a box that scrolls inside it).
    fn predict(&mut self, step: f64) {
        let towards = self.scrolled.is_some_and(|(at, way)| at.elapsed() < PREDICT_WITHIN && way == step.signum());
        if !towards || self.ascii.is_some() || self.sixel.is_some() || self.fixed.is_some() || self.zoom != 1.0 {
            self.predict_carry = 0.0;
            return;
        }
        self.predict_carry += step * self.page_scale();
        let shift = self.predict_carry.trunc();
        if shift == 0.0 || !self.link.ready(Instant::now()) {
            return;
        }
        let mut out = b"\x1b[?2026h".to_vec();
        if self.page.predict(&mut out, shift as i64) {
            self.predict_carry -= shift;
            out.extend_from_slice(b"\x1b[?2026l");
            term::write(&out);
            self.predicted_at = Some(Instant::now());
            let to = self.predicted_to.unwrap_or(self.frame_scroll.1) + shift / self.page_scale();
            self.predicted_to = Some(to);
            crate::trace::event("predicted", format_args!("scroll {to:.1}"));
            crate::trace::event("written", format_args!("{} bytes\t{}", out.len(), term::mark()));
        }
    }

    /// Returns whether the top bar needs redrawing.
    fn on_mouse(&mut self, mouse: Mouse) -> bool {
        // A press that went to the page before the box opened is released
        // there too, or Chrome would think the button still held.
        let held = mouse.kind == MouseKind::Release && self.buttons != 0;
        if (self.dialog.is_some() || self.picker.is_some()) && !held {
            return self.modal_mouse(mouse);
        }
        // The menu takes the mouse while it is open: an item chooses, and a
        // click anywhere else closes it.
        if let (true, Some(rect)) = (self.menu.is_some(), self.menu_rect) {
            let (cell_w, cell_h) = self.cell();
            let (col, row) = if self.pixel_mouse && !mouse.cell_coordinates {
                (mouse.x as usize / cell_w.max(1) as usize + 1, mouse.y as usize / cell_h.max(1) as usize + 1)
            } else {
                (mouse.x as usize, mouse.y as usize)
            };
            let Some(menu) = &mut self.menu else { return false };
            match mouse.kind {
                MouseKind::Move => return menu.hover(rect, col, row),
                MouseKind::Press => match menu.click(rect, col, row) {
                    menu::Outcome::Stay => {}
                    menu::Outcome::Close => self.close_menu(),
                    menu::Outcome::Choose(item) => self.choose(item),
                    menu::Outcome::Zoom(step) => self.zoom_from_menu(step),
                },
                _ => {}
            }
            return true;
        }
        // A click closes the help, and does nothing else.
        if self.help {
            if mouse.kind == MouseKind::Press {
                self.close_help();
            }
            return false;
        }
        let (cell_w, cell_h) = self.cell();
        let (cell_w, cell_h) = (cell_w as f64, cell_h as f64);
        // Position in device pixels from the pane's top left. Cell reports
        // are taken at the middle of the cell.
        let (px, py) = if self.pixel_mouse && !mouse.cell_coordinates {
            (mouse.x as f64, mouse.y as f64)
        } else {
            ((mouse.x as f64 - 0.5) * cell_w, (mouse.y as f64 - 0.5) * cell_h)
        };
        // The mouse's back and forward buttons, as in any browser.
        if mouse.kind == MouseKind::Press {
            match mouse.button {
                Some(Button::Back) => return self.perform(Action::Back, &Key::default()),
                Some(Button::Forward) => return self.perform(Action::Forward, &Key::default()),
                _ => {}
            }
        }
        if matches!(mouse.button, Some(Button::Back | Button::Forward)) {
            return false;
        }
        self.hover_cell = ((px / cell_w) as u16 + 1, (py / cell_h) as u16 + 1);
        // The tip is for where the mouse rests: a click, the wheel or the
        // bar takes it away, and the next move asks again.
        if mouse.kind != MouseKind::Move || py < cell_h {
            self.clear_tip();
        }
        // A drag that began on the page stays with the page.
        if py < cell_h && self.buttons == 0 {
            let col = (px / cell_w) as usize + 1;
            if mouse.kind == MouseKind::Move {
                let shape = match self.bar_hit(col) {
                    Hit::Address(_) => "text",
                    Hit::Back
                    | Hit::Forward
                    | Hit::Reload
                    | Hit::Menu
                    | Hit::PreviousWindow
                    | Hit::NextWindow
                    | Hit::CloseWindow => "pointer",
                    Hit::Nothing => "default",
                };
                self.set_pointer(shape);
            }
            // A Mac's terminal may report Ctrl+click as the right button:
            // on ⋮, it opens the menu as a click does.
            if mouse.kind == MouseKind::Press
                && mouse.button == Some(Button::Right)
                && self.find.is_none()
                && self.bar_hit(col) == Hit::Menu
            {
                self.open_menu();
                return true;
            }
            if mouse.kind != MouseKind::Press || mouse.button != Some(Button::Left) {
                return false;
            }
            let hit = self.bar_hit(col);
            if let Some(field) = &mut self.find {
                if let Hit::Address(offset) = hit {
                    field.click(offset);
                }
                return true;
            }
            match self.bar_hit(col) {
                Hit::Back => self.chrome.back(),
                Hit::Forward => self.chrome.forward(),
                Hit::Reload if self.loading => self.chrome.stop(),
                Hit::Reload => self.chrome.reload(),
                Hit::Address(offset) if self.bar.focused() => self.bar.click(offset),
                Hit::Address(_) => self.bar.focus(),
                Hit::PreviousWindow => self.switch_window(-1),
                Hit::NextWindow => self.switch_window(1),
                Hit::CloseWindow => self.close_window(),
                Hit::Menu => self.open_menu(),
                Hit::Nothing => {}
            }
            return true;
        }

        // The image covers `shown` cells and holds the whole viewport.
        let x = px / (self.shown.0 as f64 * cell_w) * self.viewport.0 as f64;
        let y = (py - cell_h) / (self.shown.1 as f64 * cell_h) * self.viewport.1 as f64;
        let mut modifiers = 0;
        if mouse.alt {
            modifiers |= chrome::ALT;
        }
        if mouse.ctrl {
            modifiers |= chrome::CTRL;
        }
        if mouse.shift {
            modifiers |= chrome::SHIFT;
        }
        let (name, bit) = match mouse.button {
            Some(Button::Left) => ("left", 1),
            Some(Button::Right) => ("right", 2),
            Some(Button::Middle) => ("middle", 4),
            Some(Button::Back | Button::Forward) | None => ("none", 0),
        };
        if mouse.kind != MouseKind::Move {
            log(format_args!("{:?} {name} at page {x:.0},{y:.0}", mouse.kind));
        }
        // Inspect mode: the mouse points elements out, and a click picks one
        // rather than reaching the page. The wheel still scrolls.
        if self.inspecting && !matches!(mouse.kind, MouseKind::Wheel(..)) {
            match mouse.kind {
                MouseKind::Move => {
                    self.set_pointer("crosshair");
                    self.chrome.evaluate(&format!("{HOVER}({x}, {y})"));
                }
                MouseKind::Press if mouse.button == Some(Button::Left) => {
                    self.chrome.evaluate(&format!("{HOVER}({x}, {y})"));
                    self.inspecting = false;
                    self.inspect_for_pick = false;
                    // Whose click it was is settled now, should the pick
                    // run out before the details come.
                    self.describe_for_pick = !self.picks.is_empty();
                    self.describe_request = Some(self.chrome.evaluate_value(DESCRIBE));
                }
                _ => {}
            }
            return true;
        }
        match mouse.kind {
            MouseKind::Press => {
                let now = Instant::now();
                let clicks = match self.last_press {
                    Some((at, px, py, clicks))
                        if now - at < DOUBLE_CLICK && (px - x).abs() < 4.0 && (py - y).abs() < 4.0 =>
                    {
                        clicks + 1
                    }
                    _ => 1,
                };
                self.last_press = Some((now, x, y, clicks));
                self.buttons |= bit;
                self.chrome.mouse("mousePressed", x, y, name, self.buttons, clicks, modifiers);
                if self.bar.focused() {
                    self.bar.blur(&self.url);
                    return true;
                }
            }
            MouseKind::Release => {
                self.buttons &= !bit;
                let clicks = self.last_press.map_or(1, |press| press.3);
                self.chrome.mouse("mouseReleased", x, y, name, self.buttons, clicks, modifiers);
            }
            MouseKind::Move => {
                self.chrome.mouse("mouseMoved", x, y, name, self.buttons, 0, modifiers);
                if self.buttons == 0 {
                    self.ask_pointer(x, y);
                }
            }
            MouseKind::Wheel(dx, dy) => {
                let (dx, dy) = self.rails.filter(dx, dy, Instant::now());
                let (step_x, step_y) = wheel_step(self.viewport, self.shown);
                crate::trace::event("row", format_args!("{step_y}"));
                // Across at once; down spread over time by the glide.
                if dx != 0 {
                    crate::trace::event("send", format_args!("{:.1}\t0", dx as f64 * step_x));
                    self.chrome.wheel(x, y, dx as f64 * step_x, 0.0, modifiers);
                }
                // With Ctrl held the wheel zooms, on pages that zoom (maps,
                // viewers); some zoom a step for each event, however small,
                // so it goes as the ticks came, unspread.
                if dy != 0 && modifiers & chrome::CTRL != 0 {
                    crate::trace::event("send", format_args!("0\t{:.1}", dy as f64 * step_y));
                    self.chrome.wheel(x, y, 0.0, dy as f64 * step_y, modifiers);
                } else if dy != 0 {
                    self.glide.tick(dy, step_y, Instant::now());
                    // The wheel turned somewhere else: what scrolls there
                    // may not be the page, so nothing moves ahead of Chrome
                    // until its frames show what does.
                    if (x - self.glide_at.x).abs() + (y - self.glide_at.y).abs() > MOVED_AWAY {
                        self.scrolled = None;
                        self.scrolled_after = Instant::now() + IN_FLIGHT_FRAMES;
                    }
                    self.glide_at = WheelAt { x, y, modifiers };
                    self.glide();
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn force_and_sixel_skip_the_question_and_no_answer_means_kitty() {
        let both = Support { kitty: true, sixel: true };
        let never = || -> Option<Support> { panic!("asked") };
        assert_eq!(choose_support(true, true, never), Support { kitty: true, sixel: false });
        assert_eq!(choose_support(false, true, never), Support { kitty: false, sixel: true });
        assert_eq!(choose_support(false, false, || Some(both)), both);
        assert_eq!(choose_support(false, false, || None), Support { kitty: true, sixel: false });
    }

    #[test]
    fn ascii_on_keeps_the_style_and_off_needs_a_terminal_that_draws_images() {
        let fine = Style::Blocks { sextants: true };
        let coarse = Style::Blocks { sextants: false };
        assert_eq!(ascii_wanted("on", None, true), Ok(Some(fine)));
        assert_eq!(ascii_wanted("on", None, false), Ok(Some(coarse)));
        assert_eq!(ascii_wanted("on", Some(Style::Letters), true), Ok(Some(Style::Letters)));
        assert_eq!(ascii_wanted("blocks", Some(Style::Letters), true), Ok(Some(fine)));
        // KB_ASCII=sextants in a terminal without images keeps its sextants.
        assert_eq!(ascii_wanted("blocks", Some(fine), false), Ok(Some(fine)));
        assert_eq!(ascii_wanted("letters", None, true), Ok(Some(Style::Letters)));
        assert_eq!(ascii_wanted("off", Some(fine), true), Ok(None));
        assert!(ascii_wanted("off", Some(coarse), false).unwrap_err().contains("can't draw images"));
        assert!(ascii_wanted("ON", None, true).unwrap_err().contains("on, off, blocks or letters"));
    }

    #[test]
    fn a_box_drawn_again_covers_what_it_blanked_and_a_smaller_one_doesnt() {
        let rect = |col, row, width, height| ui::Rect { col, row, width, height };
        let menu = rect(50, 2, 30, 12);
        assert!(covers(menu, menu));
        assert!(covers(rect(1, 1, 80, 24), menu));
        assert!(!covers(rect(50, 2, 30, 10), menu));
        assert!(!covers(rect(51, 2, 30, 12), menu));
    }

    #[test]
    fn the_network_box_puts_the_slowest_first() {
        let timings = serde_json::json!({
            "first_byte": 120.0, "ready": 800.0, "load": 0.0, "bytes": 20_000,
            "resources": [
                {"url": "https://cdn.test/app.js", "kind": "script", "ms": 840.0, "bytes": 240_000},
                {"url": "https://other.test/font.woff2", "kind": "css", "ms": 95.5, "bytes": 0},
                {"url": "https://site.test/logo.png", "kind": "img", "ms": 300.0, "bytes": 12_000},
            ],
        });
        let lines = network_lines(&timings, 2);
        assert_eq!(lines[0], format!("{}Network performance", ui::TITLE_LINE));
        assert_eq!(lines[1], "first byte 0.12 s · DOM ready 0.80 s · loaded not yet");
        assert_eq!(lines[2], "4 requests · 272 KB over the network · 2 failed");
        assert_eq!(lines[5], " 0.84 s    240 KB  script  cdn.test/app.js");
        assert_eq!(lines[6], " 0.30 s     12 KB  img     site.test/logo.png");
        // Cached, or another site's that hides its size.
        assert_eq!(lines[7], " 0.10 s         –  css     other.test/font.woff2");
        // A page with no timings yet still gets a box.
        let empty = network_lines(&serde_json::Value::Null, 0);
        assert_eq!(empty[2], "1 requests · 0 bytes over the network");
    }

    #[test]
    fn source_is_named_for_its_site() {
        assert_eq!(source_name("https://www.example.com/a/b?c"), "www.example.com.html");
        assert_eq!(source_name("http://localhost:3000/"), "localhost_3000.html");
        assert_eq!(source_name("file:///tmp/a.html"), "page.html");
        assert_eq!(source_name("https://../../etc/"), "page.html");
    }

    #[test]
    fn pick_waits_at_most_a_minute_and_answers_with_the_details() {
        assert_eq!(pick_timeout(None).unwrap(), Duration::from_secs(60));
        assert_eq!(pick_timeout(Some("5")).unwrap(), Duration::from_secs(5));
        assert_eq!(pick_timeout(Some("600")).unwrap(), Duration::from_secs(60));
        assert!(pick_timeout(Some("0")).is_err() && pick_timeout(Some("soon")).is_err());
        let lines = ["\u{2}button#signup.primary", "selector  #signup", "text      Sign up"].map(str::to_owned);
        assert_eq!(picked(&lines), "picked button#signup.primary\nselector  #signup\ntext      Sign up");
    }

    #[test]
    fn a_wheel_tick_scrolls_the_page_one_row_of_the_pane() {
        // A Retina pane of 100x40 cells of 16x34 pixels, at 2 pixels per
        // CSS pixel: a row is 17 CSS pixels tall and a column 8 wide.
        assert_eq!(wheel_step((800, 680), (100, 40)), (8.0, 17.0));
        // Zoomed to 200%, the same pane holds half as much page, so a row
        // moves the page half as far and keeps up with the fingers.
        assert_eq!(wheel_step((400, 340), (100, 40)), (4.0, 8.5));
    }
}
