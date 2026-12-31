//! Headless Chrome: start it, attach to its page, and translate between the
//! app and the DevTools protocol.
//!
//! Frames come from `Page.startScreencast` as base64 PNG. Chrome only renders
//! them at device resolution when the scale factor is set at launch, so the
//! scale is fixed for the life of the process.

use super::cdp::{Receiver, Sender};
use crate::term::input::{Key, KeyCode};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::File;
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Child;
use std::process::{Command, Stdio};
#[cfg(windows)]
#[path = "windows.rs"]
pub(crate) mod windows;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows::{pipe, Process as Child};

/// Turns off macOS's rubber band, the stretch and spring back of a page
/// pulled past its end. Chrome takes each step of kb's glide as a whole
/// gesture of its own, so at the top of a page every step pulled it down
/// and let it spring back, and it shook until the scroll ran out. Chrome
/// has no flag for this; it reads the user default, which macOS lets a
/// command line set as a name and then a value. Chrome also takes that
/// value for a page to open, and headless Chrome won't start with two, so
/// the value is the `about:blank` that follows: not a yes, so a no.
#[cfg(target_os = "macos")]
const NO_RUBBER_BAND: &[&str] = &["-NSScrollViewRubberbanding"];
#[cfg(not(target_os = "macos"))]
const NO_RUBBER_BAND: &[&str] = &[];

/// How long Chrome gets to start and answer kb before kb gives up on it.
/// Generous: a cold start on a slow machine (a CI runner, a first run with
/// Windows Defender scanning the new profile) took more than 20 s, and the
/// limit is only there so that one stuck for good (on macOS, waiting for
/// the keychain) is reported rather than waited on forever.
const STARTUP: Duration = Duration::from_secs(60);

/// What the app needs to hear about from the page.
pub enum PageEvent {
    /// A new frame, as a base64 PNG.
    Frame(String),
    Url(String),
    Loading(bool),
    /// The page copied this text (the selection, or a copy button's).
    Copy(String),
    /// Another window is shown now, at this URL: one a page opened, or the
    /// one under a window that closed.
    Shown(String),
    /// A page asked for a passkey, which kb turned down.
    Passkey,
    /// A right-click the page left to the browser, and what is under it, as
    /// `MENU_HOOK` reports it.
    ContextMenu(Value),
}

/// Run in every page before its own scripts: report what the page copies
/// through the `__kbCopy` binding, so kb can put it on the terminal's
/// clipboard. Headless Chrome's own clipboard goes nowhere.
const COPY_HOOK: &str = r#"(() => {
  if (window.__kbCopyHooked) return;
  window.__kbCopyHooked = true;
  const send = text => { try { if (typeof text === 'string' && text) __kbCopy(text); } catch (e) {} };
  const selected = () => {
    const el = document.activeElement;
    const field = el && (el.localName === 'textarea' ||
      (el.localName === 'input' && /^(text|search|url|tel|email|number|)$/.test(el.type)));
    if (field && el.selectionStart !== el.selectionEnd) return el.value.slice(el.selectionStart, el.selectionEnd);
    return String(getSelection());
  };
  // A page that sets the clipboard's text in its copy handler wins over the selection.
  let pending = null;
  const setData = DataTransfer.prototype.setData;
  DataTransfer.prototype.setData = function (type, value) {
    if (pending && /^text(\/plain)?$/i.test(type)) pending.text = String(value);
    return setData.call(this, type, value);
  };
  for (const type of ['copy', 'cut']) {
    addEventListener(type, () => {
      const mine = pending = {text: null, selection: selected()};
      setTimeout(() => { if (pending === mine) pending = null; send(mine.text ?? mine.selection); });
    }, true);
  }
  // Copy buttons write with the Clipboard API, which headless Chrome may refuse.
  if (navigator.clipboard) {
    const write = navigator.clipboard.writeText.bind(navigator.clipboard);
    navigator.clipboard.writeText = text => { send(String(text)); return write(text).catch(() => {}); };
  }
})()"#;

/// Run in every page before its own scripts: turn down passkeys and
/// security keys at once. Chrome is headless, so its passkey sheet has
/// nowhere to show; the request would wait unanswered, and while it waits
/// the page gets no mouse events, so even a "Try another way" link under
/// it can't be clicked. Refused, as when the user cancels the sheet, a
/// site offers its other ways to sign in. Saying no platform passkey is
/// available keeps most sites from asking at all. Conditional requests
/// (passkeys offered in a login field's autofill) wait without blocking
/// anything, so they are left alone. Each refusal is reported through the
/// `__kbPasskey` binding, so kb can say why sign-in went another way.
const PASSKEY_HOOK: &str = r#"(() => {
  if (window.__kbPasskeyHooked || !navigator.credentials) return;
  window.__kbPasskeyHooked = true;
  const refuse = () => {
    try { __kbPasskey(''); } catch (e) {}
    return Promise.reject(new DOMException('kb cannot show passkey prompts', 'NotAllowedError'));
  };
  for (const name of ['get', 'create']) {
    const original = navigator.credentials[name];
    if (typeof original !== 'function') continue;
    navigator.credentials[name] = function (options) {
      if (options && options.publicKey && options.mediation !== 'conditional') return refuse();
      return original.apply(this, arguments);
    };
  }
  if (window.PublicKeyCredential) {
    PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable = () => Promise.resolve(false);
  }
})()"#;

/// Run in every page, in an isolated world (as an extension's scripts are:
/// the page's own can't see it, nor it them): report a right-click the page
/// didn't handle, through the `__kbMenu` binding, so kb can show its menu.
/// Headless Chrome has none, and DevTools has no event for it. The page's
/// handlers have all run by the timeout; one that prevented the menu shows
/// its own. With Alt held the page isn't told, so kb's menu always shows.
///
/// In a text field it reports the word clicked too, unless the field is a
/// password's or turns spell checking off, and keeps `__kbSelectWord` to
/// select that word for a suggestion to replace, if it is still there.
const MENU_HOOK: &str = r#"addEventListener('contextmenu', e => {
  if (!e.isTrusted) return;
  if (e.altKey) e.stopImmediatePropagation();
  const path = e.composedPath().filter(n => n.nodeType === 1);
  const link = path.find(n => n.matches('a[href], area[href]') && typeof n.href === 'string');
  const image = path[0] && path[0].localName === 'img' ? path[0] : null;
  const field = path[0] && path[0].matches('input, textarea') ? path[0] : null;
  const editable = !!path[0] && (path[0].isContentEditable || (!!field && !field.readOnly && !field.disabled &&
    (field.selectionStart !== null || /^(email|number)$/.test(field.type))));
  const secret = !!field && field.type === 'password';
  const wordAt = () => {
    if (!editable || secret || !path[0].spellcheck) return null;
    const chosen = getSelection(), node = field || chosen.anchorNode;
    if (!node || (!field && (node.nodeType !== 3 || node !== chosen.focusNode))) return null;
    const text = field ? field.value : node.data;
    let start = field ? field.selectionStart : Math.min(chosen.anchorOffset, chosen.focusOffset);
    let end = field ? field.selectionEnd : Math.max(chosen.anchorOffset, chosen.focusOffset);
    if (start === null) return null;
    const letter = /[\p{L}\p{M}'’]/u;
    while (start > 0 && letter.test(text[start - 1])) start--;
    while (end < text.length && letter.test(text[end])) end++;
    while (start < end && /['’]/.test(text[start])) start++;
    while (end > start && /['’]/.test(text[end - 1])) end--;
    const word = text.slice(start, end);
    return word.length < 60 && /^[\p{L}\p{M}'’]+$/u.test(word) ? {node, start, end, word} : null;
  };
  setTimeout(() => {
    if (e.defaultPrevented) return;
    const at = wordAt();
    globalThis.__kbSelectWord = () => {
      if (!at || !at.node.isConnected) return false;
      if ((field ? field.value : at.node.data).slice(at.start, at.end) !== at.word) return false;
      if (field) { field.focus(); field.setSelectionRange(at.start, at.end); }
      else getSelection().setBaseAndExtent(at.node, at.start, at.node, at.end);
      return true;
    };
    __kbMenu(JSON.stringify({
      link: link ? link.href : '',
      linkText: link ? (link.innerText || '').replace(/\s+/g, ' ').trim() : '',
      image: image ? image.currentSrc || image.src : '',
      alt: image ? image.alt : '',
      selection: secret ? '' : String(getSelection()),
      editable,
      word: at ? at.word : '',
      framed: window !== top,
    }));
  });
}, true)"#;

/// The isolated world `MENU_HOOK` runs in.
const WORLD: &str = "kb";

/// Modifier bits as the DevTools protocol defines them.
pub const ALT: u32 = 1;
pub const CTRL: u32 = 2;
pub const SHIFT: u32 = 8;

/// A window kb can show: the first one, or one a page opened (a link to a
/// new tab, a sign-in popup). One is shown and gets input;
/// the others wait, as tabs behind a browser's do.
struct Tab {
    session: String,
    target: String,
    main_frame: String,
    url: String,
    window: Option<Window>,
    /// Whether the HTTP cache is switched off, as it is on local pages.
    cache_off: bool,
}

pub struct Chrome {
    child: Child,
    tx: Sender,
    /// The windows open, in the order they opened in, and which is shown.
    tabs: Vec<Tab>,
    shown: usize,
    /// Windows a page opened that kb is attaching to.
    opening: HashSet<String>,
    /// What every window is told when kb attaches to it, in order: the
    /// domains kb listens to, how the browser presents itself, and the
    /// viewport and colour scheme, as last set.
    settings: Vec<(&'static str, Value)>,
    /// The ids of the replies saying which window holds a page just
    /// attached to, and where the shown one can go back to.
    window_request: Option<(u64, String)>,
    /// Where the next blank window goes, one kb asked for (`open_window`).
    wanted: Option<String>,
    history_request: Option<u64>,
    /// Whether frames wait for `ack` rather than being acknowledged as they
    /// arrive, and the acknowledgements waiting, oldest first. Chrome sends
    /// a second frame before the first is acknowledged, and counts: one
    /// never acknowledged would stop the frames for good.
    hold_acks: bool,
    unacked: std::collections::VecDeque<Value>,
    binary: PathBuf,
    profile: PathBuf,
    /// Whether Chrome also listens on a local port for DevTools.
    devtools: bool,
    /// The viewport asked for, in CSS pixels.
    viewport: Option<(u32, u32)>,
    /// How the screencast was started, while it runs, and the id of the
    /// reply to the last change to the window, after which it is started
    /// again: on a Mac, frames stop when the window changes, until then.
    screencast: Option<Value>,
    window_reply: Option<u64>,
    /// How far the page was scrolled in the last frame, in CSS pixels.
    frame_scroll: (f64, f64),
}

/// Chrome's headless window. Frames are usually the size of the viewport
/// set by `resize`, but on a Mac Chrome makes them the size of this window
/// less a margin instead,
/// whatever the viewport. So the window is kept at the viewport plus that
/// margin, as frames show it. That also gives pages a window as big as
/// they are: headless, it is 500x256 whatever the viewport, smaller than
/// the page, which sites take for a robot's.
struct Window {
    id: u64,
    /// Its size as last set, or as Chrome started it, in CSS pixels.
    size: (i64, i64),
    /// How much bigger than its frames the window is: what headless Chrome
    /// on a Mac keeps for the browser's frame at first, then what frames of
    /// another size than the viewport show.
    margin: Option<(i64, i64)>,
    /// Viewports asked for before the current one, and sizes the window had
    /// before, newest last: frames made then can still be arriving.
    earlier_viewports: Vec<(i64, i64)>,
    earlier_windows: Vec<(i64, i64)>,
}

/// The browser's frame around the page in a headless window, in CSS
/// pixels, as measured on a Mac: room for tabs and a toolbar.
const MARGIN: (i64, i64) = (0, 143);

/// How many earlier sizes to remember: more than can change between two
/// frames.
const EARLIER: usize = 8;

fn remember(list: &mut Vec<(i64, i64)>, size: (i64, i64)) {
    list.push(size);
    if list.len() > EARLIER {
        list.remove(0);
    }
}

impl Window {
    fn new(id: u64, size: (i64, i64)) -> Window {
        Window { id, size, margin: Some(MARGIN), earlier_viewports: Vec::new(), earlier_windows: Vec::new() }
    }

    /// The viewport changed from `old` to `new`: the size to make the
    /// window, if it needs another.
    fn resized(&mut self, old: Option<(i64, i64)>, new: (i64, i64)) -> Option<(i64, i64)> {
        if let Some(old) = old.filter(|&old| old != new) {
            remember(&mut self.earlier_viewports, old);
        }
        self.fit(new)
    }

    /// A frame of size `frame` came while the viewport was `viewport`: the
    /// size to make the window, if the frame shows it needs another. A
    /// frame that could have been made before the last change shows
    /// nothing; any other was made in the window as it is, which gives the
    /// margin. The margin is learnt again whenever a frame disagrees with
    /// it, and the window set to an absolute size, so a wrong guess is put
    /// right by the next frame rather than added to.
    fn frame(&mut self, viewport: (i64, i64), frame: (i64, i64)) -> Option<(i64, i64)> {
        if frame == viewport || self.late(frame) {
            return None;
        }
        // Never less than nothing: a window the system won't make as small
        // as asked (a Mac's are at least 500 wide) isn't a bigger margin.
        self.margin = Some(((self.size.0 - frame.0).max(0), (self.size.1 - frame.1).max(0)));
        self.fit(viewport)
    }

    /// Whether a frame of this size could have been made before the last
    /// change, at an earlier viewport or in an earlier window.
    fn late(&self, frame: (i64, i64)) -> bool {
        let made_in = |size: &(i64, i64)| match self.margin {
            Some(margin) => (size.0 - margin.0, size.1 - margin.1) == frame,
            None => false,
        };
        self.earlier_viewports.contains(&frame) || self.earlier_windows.iter().any(made_in)
    }

    /// Whether a frame of size `frame` holds the page at `viewport` in its
    /// top left corner, with more around it, to be cut out: frames come the
    /// size of the window, and a Mac won't make one narrower than 500 for a
    /// narrower viewport. A frame at an earlier viewport is no such thing.
    /// (One from an earlier window can't be told from it when the Mac
    /// widened both to 500, so it is cut too, and the next frame, a moment
    /// later, puts it right.)
    fn crop(&self, viewport: (i64, i64), frame: (i64, i64)) -> bool {
        let bigger = frame.0 >= viewport.0 && frame.1 >= viewport.1 && frame != viewport;
        bigger && !self.earlier_viewports.contains(&frame)
    }

    fn fit(&mut self, viewport: (i64, i64)) -> Option<(i64, i64)> {
        let (width, height) = self.margin?;
        let size = (viewport.0 + width, viewport.1 + height);
        if size == self.size {
            return None;
        }
        remember(&mut self.earlier_windows, std::mem::replace(&mut self.size, size));
        Some(size)
    }
}

/// How a base64 PNG starts.
const PNG: &str = "iVBORw0KGgo";

/// The top left part of a base64 PNG, `part` of its width and height, as a
/// base64 PNG.
fn crop_png(data: &str, part: (f64, f64)) -> Option<String> {
    let pixels = crate::term::graphics::decode_png(&crate::base64::decode(data)?, Vec::new())?;
    let width = ((pixels.width as f64 * part.0).round() as u32).clamp(1, pixels.width);
    let height = ((pixels.height as f64 * part.1).round() as u32).clamp(1, pixels.height);
    let depth = if pixels.alpha { 4 } else { 3 };
    let row = (pixels.width * depth) as usize;
    let mut cut = Vec::with_capacity((width * height * depth) as usize);
    for line in pixels.data.chunks_exact(row).take(height as usize) {
        cut.extend_from_slice(&line[..(width * depth) as usize]);
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(if pixels.alpha { png::ColorType::Rgba } else { png::ColorType::Rgb });
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&cut).ok()?;
    writer.finish().ok()?;
    Some(crate::base64::encode(&png))
}

/// Whether `url` is a file or a server on this machine or network: a page
/// under development, where a cached copy of a file just edited is a trap.
fn is_local(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    if scheme == "file" {
        return true;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    if host.starts_with("[::1]") {
        return true;
    }
    let name = host.rsplit_once(':').map_or(host, |(name, _port)| name);
    match name.parse::<std::net::Ipv4Addr>() {
        Ok(address) => address.is_loopback() || address.is_private(),
        Err(_) => {
            name == "localhost" || [".localhost", ".local", ".test", ".vibe"].iter().any(|end| name.ends_with(end))
        }
    }
}

/// Whether KB_EXTENSIONS lets extensions load: set, and not empty or 0.
fn extensions_allowed(value: Option<&str>) -> bool {
    value.is_some_and(|value| !matches!(value.trim(), "" | "0"))
}

/// The flags that keep extensions out of kb's browser, unless the user
/// asked for them (KB_EXTENSIONS). A profile signed in to the user's
/// account (Edge signs in by itself) gets their extensions by sync, and
/// they open pages of their own, which kb shows as windows: Raycast's,
/// Superhuman's, a password manager's.
fn extension_args(allowed: bool) -> &'static [&'static str] {
    if allowed {
        &[]
    } else {
        &["--disable-extensions"]
    }
}

/// The browser kb starts: KB_CHROME if set, else the first Chromium-based
/// browser installed in the usual places. When there is none, the error
/// says what to do.
pub fn find_binary() -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    if let Some(chrome) = std::env::var_os("KB_CHROME") {
        return named(Path::new(&chrome), &path).ok_or_else(|| {
            format!("KB_CHROME is {}, which isn't a program kb can find", Path::new(&chrome).display())
        });
    }
    #[cfg(windows)]
    {
        for root in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(root) {
                for app in [
                    r"Microsoft\Edge\Application\msedge.exe",
                    r"Google\Chrome\Application\chrome.exe",
                    r"BraveSoftware\Brave-Browser\Application\brave.exe",
                    r"Chromium\Application\chrome.exe",
                ] {
                    let binary = PathBuf::from(&root).join(app);
                    if binary.is_file() {
                        return Ok(binary);
                    }
                }
            }
        }
        search(&path, &["msedge.exe", "chrome.exe", "chromium.exe", "brave.exe"]).ok_or_else(|| {
            "no Edge, Chrome, Chromium or Brave found; install one or set KB_CHROME to its executable".to_owned()
        })
    }
    #[cfg(unix)]
    {
        const APPS: &[&str] = &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ];
        const NAMES: &[&str] = &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "brave-browser",
        ];
        APPS.iter().map(PathBuf::from).find(|path| path.is_file()).or_else(|| search(&path, NAMES)).ok_or_else(|| {
            "no Chrome, Chromium, Edge or Brave found; install one, or set KB_CHROME=/path/to/browser".to_owned()
        })
    }
}

/// The browser KB_CHROME names: a path, or a bare name looked up on PATH as
/// a shell would.
fn named(chrome: &Path, path: &std::ffi::OsStr) -> Option<PathBuf> {
    if chrome.components().count() > 1 {
        return chrome.is_file().then(|| chrome.to_owned());
    }
    search(path, &[chrome])
}

/// The first of `names` found in the directories of `path`, a PATH value.
fn search(path: &std::ffi::OsStr, names: &[impl AsRef<Path>]) -> Option<PathBuf> {
    std::env::split_paths(path).flat_map(|dir| names.iter().map(move |name| dir.join(name))).find(|path| path.is_file())
}

/// Turn off the password manager and autofill in the profile before Chrome
/// The client hints a browser like `binary` sends, for `product` (as
/// Browser.getVersion has it, "HeadlessChrome/157.0.8103.78"): its brand
/// beside Chromium's and a made-up one, as Chrome sends, and the platform.
fn agent_metadata(product: &str, binary: &Path) -> Value {
    let full = product.rsplit('/').next().unwrap_or("");
    let major = full.split('.').next().unwrap_or("");
    let name = binary.to_string_lossy().to_lowercase();
    let brand = if name.contains("edge") {
        Some("Microsoft Edge")
    } else if name.contains("brave") {
        Some("Brave")
    } else if name.contains("chromium") {
        None
    } else {
        Some("Google Chrome")
    };
    let mut brands = vec![("Not.A/Brand", "99", "99.0.0.0"), ("Chromium", major, full)];
    brands.extend(brand.map(|brand| (brand, major, full)));
    let short: Vec<Value> = brands.iter().map(|b| json!({"brand": b.0, "version": b.1})).collect();
    let long: Vec<Value> = brands.iter().map(|b| json!({"brand": b.0, "version": b.2})).collect();
    let (platform, architecture) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => ("macOS", "arm"),
        // The machine's, not kb's: Chrome runs natively even when kb doesn't.
        ("macos", _) if translated() => ("macOS", "arm"),
        ("macos", _) => ("macOS", "x86"),
        ("windows", "aarch64") => ("Windows", "arm"),
        ("windows", _) => ("Windows", "x86"),
        (_, "aarch64") => ("Linux", "arm"),
        _ => ("Linux", "x86"),
    };
    json!({
        "brands": short,
        "fullVersionList": long,
        "fullVersion": full,
        "platform": platform,
        "platformVersion": platform_version(),
        "architecture": architecture,
        "bitness": "64",
        "model": "",
        "mobile": false,
    })
}

/// Whether kb is an Intel build running under Rosetta on Apple Silicon. A
/// program it starts would run under Rosetta too, and Chrome's JavaScript
/// would be compiled for Intel and then translated: many times slower, so
/// much that pages that work hard in script never finish loading.
#[cfg(target_os = "macos")]
pub fn translated() -> bool {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    let name = c"sysctl.proc_translated";
    let got = unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &mut len, std::ptr::null_mut(), 0) };
    got == 0 && value == 1
}

#[cfg(not(target_os = "macos"))]
pub fn translated() -> bool {
    false
}

/// The system's version, as Chrome reports it: macOS's ("26.0.1").
#[cfg(target_os = "macos")]
fn platform_version() -> String {
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    let name = c"kern.osproductversion";
    let got = unsafe { libc::sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
    match got {
        0 => String::from_utf8_lossy(&buf[..len]).trim_end_matches('\0').to_owned(),
        _ => String::new(),
    }
}

/// The system's version, as Chrome reports it: the kernel's release,
/// without what follows the numbers ("6.8.0" of "6.8.0-45-generic").
#[cfg(all(unix, not(target_os = "macos")))]
fn platform_version() -> String {
    let mut system: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut system) } != 0 {
        return String::new();
    }
    let release: String = system.release.iter().take_while(|&&c| c != 0).map(|&c| c as u8 as char).collect();
    release.split(|c: char| !(c.is_ascii_digit() || c == '.')).next().unwrap_or("").to_owned()
}

#[cfg(windows)]
fn platform_version() -> String {
    // Windows 11's UA client-hint platform version starts at 13.
    "13.0.0".to_owned()
}

/// starts. After a login form is submitted, Chrome offers to save the
/// password; headless, the offer has nowhere to show, and while it is
/// pending the page can stop receiving mouse and key events.
fn quiet_profile(profile: &Path) {
    let path = profile.join("Default").join("Preferences");
    let mut prefs: Value = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    prefs["credentials_enable_service"] = json!(false);
    if !prefs["profile"].is_object() {
        prefs["profile"] = json!({});
    }
    prefs["profile"]["password_manager_enabled"] = json!(false);
    if !prefs["autofill"].is_object() {
        prefs["autofill"] = json!({});
    }
    prefs["autofill"]["profile_enabled"] = json!(false);
    prefs["autofill"]["credit_card_enabled"] = json!(false);
    if let Some(folder) = path.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    if let Ok(bytes) = serde_json::to_vec(&prefs) {
        let _ = std::fs::write(&path, bytes);
    }
}

/// Move `fd` clear of 3 and 4, which Chrome's pipe will occupy in the child,
/// and mark it close-on-exec.
#[cfg(unix)]
fn lift(fd: RawFd) -> io::Result<OwnedFd> {
    let high = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) };
    let result = if high < 0 { Err(io::Error::last_os_error()) } else { Ok(high) };
    unsafe { libc::close(fd) };
    result.map(|high| unsafe { OwnedFd::from_raw_fd(high) })
}

/// A pipe as (read end, write end).
#[cfg(unix)]
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let read = lift(fds[0]);
    let write = lift(fds[1]);
    Ok((read?, write?))
}

/// Send a command and wait for its reply, dropping any events in between.
/// Only for startup, before the reader thread owns the receiver.
fn call(
    tx: &mut Sender,
    rx: &mut Receiver,
    method: &str,
    params: Value,
    session: Option<&str>,
) -> Result<Value, String> {
    let closed = "Chrome exited during startup (is another kb already running?)";
    let id = tx.send(method, params, session).map_err(|_| closed)?;
    loop {
        let mut message = rx.recv().map_err(|e| format!("reading from Chrome: {e}"))?.ok_or(closed)?;
        if message["id"].as_u64() != Some(id) {
            continue;
        }
        if let Some(error) = message.get("error") {
            return Err(format!("{method}: {}", error["message"]));
        }
        return Ok(message["result"].take());
    }
}

/// Chrome's first page, once kb has attached to it and set it up.
struct Attached {
    target: String,
    session: String,
    window: Option<Window>,
    /// What every window is told: see `Chrome::settings`.
    settings: Vec<(&'static str, Value)>,
    main_frame: String,
}

impl Chrome {
    /// Start Chrome on `profile` and attach to its page. The receiver is
    /// returned separately so a thread can block on it.
    /// Start Chrome. With `devtools`, it also serves DevTools on a port of
    /// 127.0.0.1, which any program on this machine can reach.
    pub fn launch(profile: &Path, scale: f64, devtools: bool) -> Result<(Chrome, Receiver), String> {
        let binary = find_binary()?;
        // On macOS, a clone of the app, so the Dock still opens the user's own
        // browser while kb's runs. `binary` stays the app itself, for DevTools.
        #[cfg(target_os = "macos")]
        let super::clone::Runnable { program, switch } = super::clone::runnable(&binary);
        #[cfg(not(target_os = "macos"))]
        let (program, switch) = (binary.clone(), None::<&str>);
        let pipe_error = |e| format!("creating a pipe: {e}");
        let (child_in, to_chrome) = pipe().map_err(pipe_error)?;
        let (from_chrome, child_out) = pipe().map_err(pipe_error)?;
        #[cfg(unix)]
        let (in_fd, out_fd) = (child_in.as_raw_fd(), child_out.as_raw_fd());

        quiet_profile(profile);
        // Under Rosetta, ask for Chrome's Apple Silicon half, or its Intel
        // one if it has no other.
        let mut command = match translated() {
            true => {
                let mut arch = Command::new("/usr/bin/arch");
                arch.args(["-arm64", "-x86_64"]).arg(&program);
                arch
            }
            false => Command::new(&program),
        };
        command
            .arg("--headless=new")
            .arg("--remote-debugging-pipe")
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--force-device-scale-factor={scale}"))
            .args(["--hide-scrollbars", "--no-first-run", "--no-default-browser-check"])
            .arg("--disable-features=PasswordManagerOnboarding,AutofillServerCommunication")
            // Otherwise navigator.webdriver is true, which some sites take
            // as a robot and answer with a captcha.
            .arg("--disable-blink-features=AutomationControlled")
            // Keys scroll in one step, not an animation of many frames:
            // over a slow link a held arrow key queued up seconds of them.
            // The wheel is smoothed by kb (see `scroll`).
            .arg("--disable-smooth-scrolling")
            .args(switch)
            .args(extension_args(extensions_allowed(std::env::var("KB_EXTENSIONS").ok().as_deref())))
            .args(if devtools {
                &["--remote-debugging-port=0", "--remote-debugging-address=127.0.0.1"][..]
            } else {
                &[]
            })
            // Extra flags to try, separated by spaces.
            .args(std::env::var("KB_CHROME_ARGS").unwrap_or_default().split_whitespace())
            // On macOS this setting takes the page after it as its value, so
            // nothing may come between them: see `NO_RUBBER_BAND`.
            .args(NO_RUBBER_BAND)
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Chrome reads commands on fd 3 and writes replies on fd 4.
        #[cfg(unix)]
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(in_fd, 3) < 0 || libc::dup2(out_fd, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        #[cfg(unix)]
        let child = command.spawn().map_err(|e| format!("starting {}: {e}", program.display()))?;
        #[cfg(windows)]
        let child = {
            command.arg(format!(
                "--remote-debugging-io-pipes={},{}",
                child_in.as_raw_handle() as usize as u32,
                child_out.as_raw_handle() as usize as u32
            ));
            windows::spawn(&command, [&child_in, &child_out])
                .map_err(|e| format!("starting {}: {e}", program.display()))?
        };
        drop((child_in, child_out));
        let mut tx = Sender::new(File::from(to_chrome));
        let mut rx = Receiver::new(File::from(from_chrome));

        // Chrome can hang before it answers at all, as when it waits on the
        // macOS keychain; kb would then wait for ever without saying why.
        // Stopping Chrome closes the pipe, which ends the wait below.
        let started = Arc::new(AtomicBool::new(false));
        let stalled = Arc::new(AtomicBool::new(false));
        {
            let (started, stalled) = (started.clone(), stalled.clone());
            #[cfg(unix)]
            let pid = child.id() as libc::pid_t;
            #[cfg(windows)]
            let process = child.handle().map_err(|e| format!("watching Chrome startup: {e}"))?;
            std::thread::spawn(move || {
                let deadline = Instant::now() + STARTUP;
                while Instant::now() < deadline {
                    if started.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                if !started.load(Ordering::SeqCst) {
                    stalled.store(true, Ordering::SeqCst);
                    #[cfg(unix)]
                    unsafe {
                        libc::kill(pid, libc::SIGKILL)
                    };
                    #[cfg(windows)]
                    unsafe {
                        windows_sys::Win32::System::Threading::TerminateProcess(process.as_raw_handle(), 1)
                    };
                }
            });
        }
        let attached = Self::attach(&mut tx, &mut rx, &binary);
        started.store(true, Ordering::SeqCst);
        #[cfg(target_os = "macos")]
        {
            super::clone::unlist(&program);
            if attached.is_err() {
                super::clone::discard(&program);
            }
        }
        let Attached { target, session, window, settings, main_frame } =
            attached.map_err(|error| match stalled.load(Ordering::SeqCst) {
                true => format!(
                    "Chrome didn't answer within {} s of starting, so kb stopped it. On macOS it can be waiting \
                     for the keychain, as when HOME isn't the user's own; see docs/TROUBLESHOOTING.md in kb's repository",
                    STARTUP.as_secs()
                ),
                false => error,
            })?;

        let chrome = Chrome {
            child,
            tx,
            tabs: vec![Tab { session, target, main_frame, url: String::new(), window, cache_off: false }],
            shown: 0,
            opening: HashSet::new(),
            settings,
            window_request: None,
            wanted: None,
            history_request: None,
            hold_acks: false,
            unacked: Default::default(),
            binary,
            profile: profile.to_owned(),
            devtools,
            viewport: None,
            screencast: None,
            frame_scroll: (0.0, 0.0),
            window_reply: None,
        };
        Ok((chrome, rx))
    }

    /// Attach to Chrome's page and set it up.
    fn attach(tx: &mut Sender, rx: &mut Receiver, binary: &Path) -> Result<Attached, String> {
        let targets = call(tx, rx, "Target.getTargets", json!({}), None)?;
        let page = targets["targetInfos"]
            .as_array()
            .and_then(|infos| infos.iter().find(|info| info["type"] == "page"))
            .and_then(|info| info["targetId"].as_str().map(str::to_owned));
        let target = match page {
            Some(target) => target,
            None => {
                let created = call(tx, rx, "Target.createTarget", json!({"url": "about:blank"}), None)?;
                created["targetId"].as_str().ok_or("Chrome gave no page")?.to_owned()
            }
        };
        let attached = call(tx, rx, "Target.attachToTarget", json!({"targetId": target, "flatten": true}), None)?;
        let session = attached["sessionId"].as_str().ok_or("Chrome gave no session")?.to_owned();
        let s = Some(session.as_str());
        // The window holding the page, and its size, for `check_frame_size`.
        let window =
            call(tx, rx, "Browser.getWindowForTarget", json!({"targetId": target}), None).ok().and_then(|reply| {
                let bounds = &reply["bounds"];
                Some(Window::new(reply["windowId"].as_u64()?, (bounds["width"].as_i64()?, bounds["height"].as_i64()?)))
            });

        // Console, log and network events feed `kb ctl console` and `network`.
        let mut settings: Vec<(&'static str, Value)> =
            ["Page.enable", "Runtime.enable", "Log.enable", "Network.enable"].map(|domain| (domain, json!({}))).into();
        // Some sites turn away anything that calls itself headless. The
        // client hints go with the name: overriding it alone leaves them
        // empty, which is a robot's mark too.
        let version = call(tx, rx, "Browser.getVersion", json!({}), None)?;
        if let (Some(agent), Some(product)) = (version["userAgent"].as_str(), version["product"].as_str()) {
            let agent = agent.replace("HeadlessChrome", "Chrome");
            let metadata = agent_metadata(product, binary);
            settings
                .push(("Emulation.setUserAgentOverride", json!({"userAgent": agent, "userAgentMetadata": metadata})));
        }
        // Without this the page believes it is in the background: no caret, no focus styles.
        settings.push(("Emulation.setFocusEmulationEnabled", json!({"enabled": true})));
        settings.push(("Runtime.addBinding", json!({"name": "__kbCopy"})));
        settings.push(("Runtime.addBinding", json!({"name": "__kbPasskey"})));
        settings.push(("Runtime.addBinding", json!({"name": "__kbMenu", "executionContextName": WORLD})));
        // Chrome is headless, so a file chooser has nowhere to show: kb
        // answers it for `upload`, or says that one opened.
        settings.push(("Page.setInterceptFileChooserDialog", json!({"enabled": true})));
        settings.push(("Page.addScriptToEvaluateOnNewDocument", json!({"source": COPY_HOOK})));
        settings.push(("Page.addScriptToEvaluateOnNewDocument", json!({"source": PASSKEY_HOOK})));
        // At once too, for a window a page opened, already at its page.
        settings.push((
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": MENU_HOOK, "worldName": WORLD, "runImmediately": true}),
        ));
        for (method, params) in &settings {
            call(tx, rx, method, params.clone(), s)?;
        }
        // Downloads go where Chrome would put them for the user, numbered
        // when a name repeats; this only asks it to say where. ("allow" with
        // a folder would overwrite a file of the same name.) A browser that
        // refuses still downloads; kb just can't say where.
        let _ =
            call(tx, rx, "Browser.setDownloadBehavior", json!({"behavior": "default", "eventsEnabled": true}), None);
        let tree = call(tx, rx, "Page.getFrameTree", json!({}), s)?;
        let main_frame = tree["frameTree"]["frame"]["id"].as_str().unwrap_or(&target).to_owned();
        call(tx, rx, "Target.setDiscoverTargets", json!({"discover": true}), None)?;
        Ok(Attached { target, session, window, settings, main_frame })
    }

    // Send failures mean Chrome is gone; the reader thread reports that.
    fn send(&mut self, method: &str, params: Value) {
        let _ = self.tx.send(method, params, Some(&self.tabs[self.shown].session));
    }

    /// Send a command whose reply the caller wants: returns the id the reply
    /// will carry.
    pub fn request(&mut self, method: &str, params: Value) -> u64 {
        self.tx.send(method, params, Some(&self.tabs[self.shown].session)).unwrap_or(0)
    }

    /// Send a command to one window's session, shown or not: the answer
    /// to a dialog goes to the page that opened it.
    pub fn request_in(&mut self, session: &str, method: &str, params: Value) -> u64 {
        self.tx.send(method, params, Some(session)).unwrap_or(0)
    }

    /// Tell every window, and those opened later, the same thing.
    fn send_to_all(&mut self, method: &'static str, params: Value) {
        self.settings.retain(|(sent, _)| *sent != method);
        self.settings.push((method, params.clone()));
        for tab in &self.tabs {
            let _ = self.tx.send(method, params.clone(), Some(&tab.session));
        }
    }

    pub fn main_frame(&self) -> &str {
        &self.tabs[self.shown].main_frame
    }

    /// The shown window's session, which commands go to.
    pub fn session(&self) -> &str {
        &self.tabs[self.shown].session
    }

    /// Where the shown window is.
    pub fn url(&self) -> &str {
        &self.tabs[self.shown].url
    }

    /// Which window is shown, counting from 1, and how many are open.
    pub fn windows(&self) -> (usize, usize) {
        (self.shown + 1, self.tabs.len())
    }

    /// Where each open window is, in the order they opened in.
    pub fn window_urls(&self) -> Vec<&str> {
        self.tabs.iter().map(|tab| tab.url.as_str()).collect()
    }

    /// Each open window's session, in the same order.
    pub fn window_sessions(&self) -> Vec<&str> {
        self.tabs.iter().map(|tab| tab.session.as_str()).collect()
    }

    /// Show window `n`, counting from 1, if there is one.
    pub fn show_window(&mut self, n: usize) -> Option<PageEvent> {
        (1..=self.tabs.len()).contains(&n).then(|| self.show(n - 1)).flatten()
    }

    /// Whether the app should look at this message: replies, the browser's
    /// own events, and events from the window shown, not from the others.
    pub fn shown(&self, message: &Value) -> bool {
        message.get("id").is_some()
            || message["sessionId"].as_str().is_none_or(|session| session == self.tabs[self.shown].session)
    }

    /// Switch the HTTP cache off if `url` is local, on if not. Call before
    /// going there.
    pub fn cache_for(&mut self, url: &str) {
        let off = is_local(url);
        if off != self.tabs[self.shown].cache_off {
            self.tabs[self.shown].cache_off = off;
            self.send("Network.setCacheDisabled", json!({"cacheDisabled": off}));
        }
    }

    fn send_browser(&mut self, method: &str, params: Value) {
        let _ = self.tx.send(method, params, None);
    }

    /// Digest one message from Chrome, answering what needs an answer, and
    /// return what the app should react to.
    pub fn handle(&mut self, mut message: Value) -> Option<PageEvent> {
        if message["id"].as_u64().is_some_and(|id| self.window_reply == Some(id)) {
            self.window_reply = None;
            if let Some(params) = self.screencast.clone() {
                // Frames from before need no acknowledging once it stops.
                self.unacked.clear();
                self.send("Page.stopScreencast", json!({}));
                self.send("Page.startScreencast", params);
            }
            return None;
        }
        if let Some(id) = message["id"].as_u64() {
            if self.history_request == Some(id) {
                self.history_request = None;
                self.back_from(&message["result"]);
            } else if self.window_request.as_ref().is_some_and(|(asked, _)| *asked == id) {
                let (_, target) = self.window_request.take()?;
                self.found_window(&target, &message["result"]);
            }
            return None;
        }
        let method = message["method"].as_str()?.to_owned();
        let params = &mut message["params"];
        match method.as_str() {
            "Runtime.bindingCalled" if params["name"] == "__kbCopy" => {
                Some(PageEvent::Copy(params["payload"].as_str()?.to_owned()))
            }
            "Runtime.bindingCalled" if params["name"] == "__kbPasskey" => Some(PageEvent::Passkey),
            "Runtime.bindingCalled" if params["name"] == "__kbMenu" => {
                let mut said: Value = serde_json::from_str(params["payload"].as_str()?).ok()?;
                // Where the script is, to ask it to select the word.
                said["context"] = params["executionContextId"].take();
                Some(PageEvent::ContextMenu(said))
            }
            "Page.screencastFrame" => {
                // Chrome stops sending frames until each one is acknowledged.
                let metadata = &params["metadata"];
                self.check_frame_size(metadata);
                crate::trace::event(
                    "frame",
                    format_args!(
                        "scroll {}\tcaptured {:.1}",
                        metadata["scrollOffsetY"],
                        metadata["timestamp"].as_f64().unwrap_or(0.0) * 1000.0
                    ),
                );
                self.frame_scroll = (
                    metadata["scrollOffsetX"].as_f64().unwrap_or(0.0),
                    metadata["scrollOffsetY"].as_f64().unwrap_or(0.0),
                );
                let ack = json!({"sessionId": params["sessionId"]});
                let data = match params["data"].take() {
                    Value::String(data) => self.crop_frame(data, &params["metadata"]),
                    _ => None,
                };
                if self.hold_acks {
                    self.unacked.push_back(ack);
                } else {
                    self.send("Page.screencastFrameAck", ack);
                }
                data.map(PageEvent::Frame)
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                if frame.get("parentId").is_some() {
                    return None;
                }
                self.tabs[self.shown].main_frame = frame["id"].as_str()?.to_owned();
                let mut url = frame["url"].as_str()?.to_owned();
                url.push_str(frame["urlFragment"].as_str().unwrap_or(""));
                // For what loads next: links followed from here aren't seen in advance.
                self.cache_for(&url);
                self.tabs[self.shown].url.clone_from(&url);
                Some(PageEvent::Url(url))
            }
            "Page.navigatedWithinDocument" if params["frameId"] == self.tabs[self.shown].main_frame.as_str() => {
                self.tabs[self.shown].url = params["url"].as_str()?.to_owned();
                Some(PageEvent::Url(self.tabs[self.shown].url.clone()))
            }
            "Page.frameStartedLoading" if params["frameId"] == self.tabs[self.shown].main_frame.as_str() => {
                Some(PageEvent::Loading(true))
            }
            "Page.frameStoppedLoading" if params["frameId"] == self.tabs[self.shown].main_frame.as_str() => {
                Some(PageEvent::Loading(false))
            }
            "Target.targetCreated" => {
                let info = &params["targetInfo"];
                let id = info["targetId"].as_str()?;
                // A window a page opened. (A prerendered page isn't one yet.)
                let known = self.tabs.iter().any(|tab| tab.target == id) || self.opening.contains(id);
                if info["type"] == "page" && info.get("subtype").is_none() && info["attached"] != true && !known {
                    self.opening.insert(id.to_owned());
                    self.send_browser("Target.attachToTarget", json!({"targetId": id, "flatten": true}));
                }
                None
            }
            "Target.attachedToTarget" => {
                let info = &params["targetInfo"];
                let target = info["targetId"].as_str()?;
                if !self.opening.remove(target) {
                    return None;
                }
                let session = params["sessionId"].as_str()?.to_owned();
                self.open(session, target.to_owned(), info["url"].as_str().unwrap_or("").to_owned())
            }
            "Target.targetInfoChanged" => {
                // Pages under the one shown can move on too, such as the one
                // a sign-in popup signs in; and a window can have loaded its
                // page before kb attached to it, unseen by its events.
                let info = &params["targetInfo"];
                let id = info["targetId"].as_str()?;
                let url = info["url"].as_str()?;
                let at = self.tabs.iter().position(|tab| tab.target == id)?;
                if self.tabs[at].url == url {
                    return None;
                }
                self.tabs[at].url = url.to_owned();
                (at == self.shown).then(|| PageEvent::Url(url.to_owned()))
            }
            "Target.targetDestroyed" | "Target.detachedFromTarget" => {
                let id = params["targetId"].as_str()?;
                self.opening.remove(id);
                self.closed(id)
            }
            _ => None,
        }
    }

    /// Show a window a page opened, next to the one it opened it from.
    fn open(&mut self, session: String, target: String, url: String) -> Option<PageEvent> {
        for (method, params) in &self.settings {
            let _ = self.tx.send(method, params.clone(), Some(&session));
        }
        let asked = self.tx.send("Browser.getWindowForTarget", json!({"targetId": target}), None);
        self.window_request = asked.ok().map(|id| (id, target.clone()));
        let main_frame = target.clone();
        let tab = Tab { session, target, main_frame, url: url.clone(), window: None, cache_off: false };
        self.tabs.insert(self.shown + 1, tab);
        let event = self.show(self.shown + 1);
        self.cache_for(&url);
        if url.is_empty() || url == "about:blank" {
            if let Some(wanted) = self.wanted.take() {
                self.navigate(&wanted);
            }
        }
        event
    }

    /// Show the window at `at` in place of the one shown. The others keep
    /// their screencasts stopped until shown again; frames from them need
    /// no acknowledging.
    fn show(&mut self, at: usize) -> Option<PageEvent> {
        if self.screencast.is_some() && at != self.shown && self.shown < self.tabs.len() {
            self.send("Page.stopScreencast", json!({}));
        }
        self.unacked.clear();
        self.shown = at;
        if let Some(params) = self.screencast.clone() {
            self.send("Page.startScreencast", params);
        }
        Some(PageEvent::Shown(self.tabs[at].url.clone()))
    }

    /// Show the next window, or with a negative `step` an earlier one,
    /// going round.
    pub fn switch(&mut self, step: isize) -> Option<PageEvent> {
        let count = self.tabs.len() as isize;
        if count < 2 {
            return None;
        }
        let at = (self.shown as isize + step).rem_euclid(count) as usize;
        self.show(at)
    }

    /// The window holding a page just shown: fit it to the viewport, as the
    /// first one is, so its frames are the viewport's size.
    fn found_window(&mut self, target: &str, reply: &Value) {
        let bounds = &reply["bounds"];
        let (Some(id), Some(width), Some(height)) =
            (reply["windowId"].as_u64(), bounds["width"].as_i64(), bounds["height"].as_i64())
        else {
            return;
        };
        let Some(at) = self.tabs.iter().position(|tab| tab.target == target) else { return };
        let mut window = Window::new(id, (width, height));
        let fit = self.viewport.and_then(|(width, height)| window.resized(None, (width as i64, height as i64)));
        self.tabs[at].window = Some(window);
        if at == self.shown {
            self.set_window(fit);
        } else if let Some((width, height)) = fit {
            let bounds = json!({"windowId": id, "bounds": {"width": width, "height": height}});
            let _ = self.tx.send("Browser.setWindowBounds", bounds, None);
        }
    }

    /// A window closed: forget it, and if it was shown, show the one before
    /// it, usually the page that opened it.
    fn closed(&mut self, target: &str) -> Option<PageEvent> {
        let at = self.tabs.iter().position(|tab| tab.target == target)?;
        if self.tabs.len() == 1 {
            return None;
        }
        self.tabs.remove(at);
        if at < self.shown {
            self.shown -= 1;
            None
        } else if at == self.shown {
            // Its screencast went with it.
            self.shown = usize::MAX;
            self.show(at.saturating_sub(1))
        } else {
            None
        }
    }

    /// Go back in the shown window, or, in a window a page opened that has
    /// nowhere to go back to, close it, showing the one it came from.
    fn back_from(&mut self, history: &Value) {
        let index = history["currentIndex"].as_u64().unwrap_or(0) as usize;
        match index.checked_sub(1).and_then(|before| history["entries"][before]["id"].as_u64()) {
            Some(entry) => self.send("Page.navigateToHistoryEntry", json!({"entryId": entry})),
            None => {
                self.close_window();
            }
        }
    }

    /// Close the window shown, a page's popup or new tab, and return where
    /// the one shown next, once it has closed, is.
    pub fn close_window(&mut self) -> String {
        let target = self.tabs[self.shown].target.clone();
        self.send_browser("Target.closeTarget", json!({"targetId": target}));
        self.tabs[self.shown.saturating_sub(1)].url.clone()
    }

    /// Open `url` in a window of its own, shown once Chrome has made it. The
    /// window starts blank and goes there when it has kb's settings, so that
    /// even its first request is sent with them.
    pub fn open_window(&mut self, url: &str) {
        self.wanted = Some(url.to_owned());
        self.send_browser("Target.createTarget", json!({"url": "about:blank"}));
    }

    pub fn navigate(&mut self, url: &str) {
        self.cache_for(url);
        self.send("Page.navigate", json!({"url": url}));
    }

    /// Reload from the network, not the cache: what was just edited is what shows.
    pub fn reload(&mut self) {
        self.send("Page.reload", json!({"ignoreCache": true}));
    }

    pub fn stop(&mut self) {
        self.send("Page.stopLoading", json!({}));
    }

    pub fn back(&mut self) {
        if self.tabs.len() == 1 {
            self.send("Runtime.evaluate", json!({"expression": "history.back()"}));
        } else {
            self.history_request = Some(self.request("Page.getNavigationHistory", json!({})));
        }
    }

    pub fn forward(&mut self) {
        self.send("Runtime.evaluate", json!({"expression": "history.forward()"}));
    }

    /// Set the viewport, in CSS pixels. Frames come at this size times the
    /// launch scale, whatever scale is asked for here, so `scale` should be
    /// the launch scale.
    pub fn resize(&mut self, width: u32, height: u32, scale: f64) {
        self.send_to_all(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": scale,
                "mobile": false,
                // Headless, the screen is 400x300, smaller than the page on
                // it: a robot's mark. A laptop's screen, or the page's size if
                // larger.
                "screenWidth": width.max(1512),
                "screenHeight": height.max(982),
            }),
        );
        let size = |(width, height): (u32, u32)| (width as i64, height as i64);
        let old = self.viewport.replace((width, height)).map(size);
        let shown = self.tabs[self.shown].target.clone();
        // The other windows are fitted now too, ready to be shown.
        for tab in self.tabs.iter_mut().filter(|tab| tab.target != shown) {
            let Some(window) = &mut tab.window else { continue };
            if let Some((width, height)) = window.resized(old, size((width, height))) {
                let bounds = json!({"windowId": window.id, "bounds": {"width": width, "height": height}});
                let _ = self.tx.send("Browser.setWindowBounds", bounds, None);
            }
        }
        let fit = self.tabs[self.shown].window.as_mut().and_then(|window| window.resized(old, size((width, height))));
        self.set_window(fit);
    }

    fn set_window(&mut self, size: Option<(i64, i64)>) {
        let (Some(window), Some((width, height))) = (&self.tabs[self.shown].window, size) else { return };
        let bounds = json!({"windowId": window.id, "bounds": {"width": width, "height": height}});
        self.window_reply = self.tx.send("Browser.setWindowBounds", bounds, None).ok();
    }

    /// The frame, cut to the viewport if it holds more (see `Window::crop`).
    fn crop_frame(&self, data: String, metadata: &Value) -> Option<String> {
        let (Some(window), Some((width, height)), Some(css_width), Some(css_height)) = (
            &self.tabs[self.shown].window,
            self.viewport,
            metadata["deviceWidth"].as_f64(),
            metadata["deviceHeight"].as_f64(),
        ) else {
            return Some(data);
        };
        let viewport = (width as i64, height as i64);
        if !window.crop(viewport, (css_width.round() as i64, css_height.round() as i64)) || !data.starts_with(PNG) {
            return Some(data);
        }
        crop_png(&data, (width as f64 / css_width, height as f64 / css_height)).or(Some(data))
    }

    /// Fit the window to the viewport if this frame shows it cropping them.
    fn check_frame_size(&mut self, metadata: &Value) {
        let (Some(window), Some((width, height)), Some(got_width), Some(got_height)) = (
            &mut self.tabs[self.shown].window,
            self.viewport,
            metadata["deviceWidth"].as_f64(),
            metadata["deviceHeight"].as_f64(),
        ) else {
            return;
        };
        let fit = window.frame((width as i64, height as i64), (got_width.round() as i64, got_height.round() as i64));
        self.set_window(fit);
    }

    /// Evaluate JavaScript in the page and have its value in the reply to
    /// the id returned.
    /// Tell pages the user prefers a dark or light colour scheme, or with
    /// `None`, nothing (Chrome's default, light).
    pub fn color_scheme(&mut self, dark: Option<bool>) {
        let value = match dark {
            Some(true) => "dark",
            Some(false) => "light",
            None => "",
        };
        self.send_to_all(
            "Emulation.setEmulatedMedia",
            json!({"features": [{"name": "prefers-color-scheme", "value": value}]}),
        );
    }

    /// Whether kb was started with `--devtools`, so `open_devtools` can work.
    pub fn has_devtools(&self) -> bool {
        self.devtools
    }

    /// Open Chrome DevTools for this page in the desktop browser. Needs kb
    /// started with `--devtools`.
    pub fn open_devtools(&self) -> Result<(), String> {
        if !self.devtools {
            return Err("DevTools needs kb started with --devtools".to_owned());
        }
        let ports = std::fs::read_to_string(self.profile.join("DevToolsActivePort"))
            .map_err(|_| "Chrome hasn't opened its DevTools port yet".to_owned())?;
        let port = ports.lines().next().unwrap_or("").trim();
        let url = format!(
            "http://127.0.0.1:{port}/devtools/inspector.html?ws=127.0.0.1:{port}/devtools/page/{}",
            self.tabs[self.shown].target
        );
        // The same browser kb runs, as a desktop app: DevTools is Chrome's.
        let bundle = self.binary.ancestors().find(|path| path.extension().is_some_and(|e| e == "app"));
        let mut command = match bundle {
            Some(app) => {
                let mut open = Command::new("open");
                open.arg("-a").arg(app).arg(&url);
                open
            }
            None => {
                let mut browser = Command::new(&self.binary);
                browser.arg("--new-window").arg(&url);
                browser
            }
        };
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("opening DevTools: {e}"))?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    pub fn evaluate_value(&mut self, expression: &str) -> u64 {
        self.request("Runtime.evaluate", json!({"expression": expression, "returnByValue": true}))
    }

    /// Have `MENU_HOOK`, in the context it reported from, select the word
    /// last right-clicked. The answer is whether it could.
    pub fn select_word(&mut self, context: u64) -> u64 {
        self.request(
            "Runtime.evaluate",
            json!({"expression": "__kbSelectWord()", "contextId": context, "returnByValue": true}),
        )
    }

    /// How far the page was scrolled in the last frame, in CSS pixels.
    pub fn frame_scroll(&self) -> (f64, f64) {
        self.frame_scroll
    }

    pub fn start_screencast(&mut self) {
        self.screencast_with(json!({"format": "png", "everyNthFrame": 1}));
    }

    fn screencast_with(&mut self, params: Value) {
        self.screencast = Some(params.clone());
        self.send("Page.startScreencast", params);
    }

    /// Leave each frame unacknowledged until `ack` is called. Chrome sends
    /// no more than a frame or two while any are waiting, so this sets the
    /// pace.
    pub fn hold_acks(&mut self) {
        self.hold_acks = true;
    }

    /// Whether a frame is waiting to be acknowledged.
    pub fn ack_pending(&self) -> bool {
        !self.unacked.is_empty()
    }

    /// Acknowledge the frame that has waited longest, letting Chrome send
    /// another.
    pub fn ack(&mut self) {
        if let Some(ack) = self.unacked.pop_front() {
            crate::trace::event("ack", format_args!(""));
            self.send("Page.screencastFrameAck", ack);
        }
    }

    pub fn stop_screencast(&mut self) {
        self.screencast = None;
        self.send("Page.stopScreencast", json!({}));
    }

    /// Run JavaScript in the page, ignoring the result.
    pub fn evaluate(&mut self, expression: &str) {
        self.send("Runtime.evaluate", json!({"expression": expression}));
    }

    /// Run `expression` once in every open window, the ones not shown too:
    /// to undo what was done in each while it was shown.
    pub fn evaluate_everywhere(&mut self, expression: &str) {
        for tab in &self.tabs {
            let _ = self.tx.send("Runtime.evaluate", json!({"expression": expression}), Some(&tab.session));
        }
    }

    /// `kind` is mousePressed, mouseReleased or mouseMoved; `button` is the
    /// one that changed (or "none"); `buttons` is the mask of those held.
    #[allow(clippy::too_many_arguments)]
    pub fn mouse(&mut self, kind: &str, x: f64, y: f64, button: &str, buttons: u32, clicks: u32, modifiers: u32) {
        self.send(
            "Input.dispatchMouseEvent",
            json!({
                "type": kind, "x": x, "y": y, "button": button, "buttons": buttons,
                "clickCount": clicks, "modifiers": modifiers,
            }),
        );
    }

    pub fn wheel(&mut self, x: f64, y: f64, dx: f64, dy: f64, modifiers: u32) {
        self.send(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": modifiers}),
        );
    }

    pub fn insert_text(&mut self, text: &str) {
        self.send("Input.insertText", json!({"text": text}));
    }

    /// Press and release a key on the page.
    pub fn key(&mut self, key: &Key) {
        let mut modifiers = 0;
        if key.alt {
            modifiers |= ALT;
        }
        if key.ctrl {
            modifiers |= CTRL;
        }
        if key.shift {
            modifiers |= SHIFT;
        }
        // (key, code, Windows virtual key code, text typed)
        let (name, code, vk, text): (String, String, u32, Option<String>) = match key.code {
            KeyCode::Char(c) => {
                if !c.is_ascii() {
                    return self.insert_text(&c.to_string());
                }
                if c.is_ascii_uppercase() {
                    modifiers |= SHIFT;
                }
                let (code, vk) = match c {
                    'a'..='z' | 'A'..='Z' => (format!("Key{}", c.to_ascii_uppercase()), c.to_ascii_uppercase() as u32),
                    '0'..='9' => (format!("Digit{c}"), c as u32),
                    ' ' => ("Space".to_owned(), 32),
                    _ => (String::new(), 0),
                };
                let text = (!key.ctrl && !key.alt).then(|| c.to_string());
                (c.to_string(), code, vk, text)
            }
            KeyCode::Enter => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
            KeyCode::Tab => ("Tab".into(), "Tab".into(), 9, None),
            KeyCode::BackTab => {
                modifiers |= SHIFT;
                ("Tab".into(), "Tab".into(), 9, None)
            }
            KeyCode::Backspace => ("Backspace".into(), "Backspace".into(), 8, None),
            KeyCode::Delete => ("Delete".into(), "Delete".into(), 46, None),
            KeyCode::Esc => ("Escape".into(), "Escape".into(), 27, None),
            KeyCode::Left => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
            KeyCode::Up => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
            KeyCode::Right => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
            KeyCode::Down => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
            KeyCode::Home => ("Home".into(), "Home".into(), 36, None),
            KeyCode::End => ("End".into(), "End".into(), 35, None),
            KeyCode::PageUp => ("PageUp".into(), "PageUp".into(), 33, None),
            KeyCode::PageDown => ("PageDown".into(), "PageDown".into(), 34, None),
            KeyCode::F(n) => (format!("F{n}"), format!("F{n}"), 111 + n as u32, None),
        };
        let mut down = json!({
            "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
            "modifiers": modifiers, "key": name, "code": code, "windowsVirtualKeyCode": vk,
        });
        if let Some(text) = text {
            down["text"] = json!(text);
            down["unmodifiedText"] = json!(text);
        }
        // Editing keys need their command named, as a browser's menu would.
        let command = match key.code {
            KeyCode::Char('a') if key.ctrl => Some("selectAll"),
            KeyCode::Char('c') if key.ctrl => Some("copy"),
            KeyCode::Char('x') if key.ctrl => Some("cut"),
            _ => None,
        };
        if let Some(command) = command {
            down["commands"] = json!([command]);
        }
        self.send("Input.dispatchKeyEvent", down);
        self.send(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp", "modifiers": modifiers, "key": name, "code": code,
                "windowsVirtualKeyCode": vk,
            }),
        );
    }

    /// Stop a download; Chrome deletes the part it had saved.
    pub fn cancel_download(&mut self, guid: &str) {
        self.send_browser("Browser.cancelDownload", json!({"guid": guid}));
    }

    /// Ask Chrome to exit, so it writes cookies to the profile, and wait
    /// briefly before forcing it.
    pub fn close(mut self) {
        self.send_browser("Browser.close", json!({}));
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn extensions_are_off_unless_asked_for() {
        assert_eq!(super::extension_args(false), ["--disable-extensions"]);
        assert!(super::extension_args(true).is_empty());
        assert!(super::extensions_allowed(Some("1")) && super::extensions_allowed(Some("yes")));
        assert!(!super::extensions_allowed(None));
        assert!(!super::extensions_allowed(Some("0")) && !super::extensions_allowed(Some("")));
    }
    #[test]
    fn client_hints_name_the_browser() {
        let hints = super::agent_metadata(
            "HeadlessChrome/157.0.8103.78",
            std::path::Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
        );
        let brands: Vec<&str> =
            hints["brands"].as_array().unwrap().iter().map(|b| b["brand"].as_str().unwrap()).collect();
        assert_eq!(brands, ["Not.A/Brand", "Chromium", "Google Chrome"]);
        assert_eq!(hints["brands"][2]["version"], "157");
        assert_eq!(hints["fullVersionList"][2]["version"], "157.0.8103.78");
        let chromium = super::agent_metadata("HeadlessChrome/157.0.1.2", std::path::Path::new("/usr/bin/chromium"));
        assert_eq!(chromium["brands"].as_array().unwrap().len(), 2);
        let edge = super::agent_metadata("HeadlessChrome/157.0.1.2", std::path::Path::new("/usr/bin/microsoft-edge"));
        assert_eq!(edge["brands"][2]["brand"], "Microsoft Edge");
        assert!(super::platform_version().starts_with(|c: char| c.is_ascii_digit()));
    }

    use super::*;

    #[cfg(unix)]
    #[test]
    fn browsers_named_by_the_user() {
        let path = std::ffi::OsString::from("/no/such/dir:/bin");
        assert_eq!(named(Path::new("sh"), &path), Some(PathBuf::from("/bin/sh")));
        assert_eq!(named(Path::new("/bin/sh"), &path), Some(PathBuf::from("/bin/sh")));
        assert_eq!(named(Path::new("/no/such/browser"), &path), None);
        assert_eq!(named(Path::new("no-such-browser-kb"), &path), None);
        assert_eq!(named(Path::new(""), &path), None);
        assert_eq!(search(&path, &["no-such-browser-kb", "sh"]), Some(PathBuf::from("/bin/sh")));
    }

    #[test]
    fn local_addresses() {
        for url in [
            "file:///tmp/index.html",
            "http://localhost:8000/",
            "http://127.0.0.1:49844/index.html",
            "http://192.168.1.20/",
            "http://[::1]:3000/",
            "https://myapp.vibe/",
            "http://user@dev.local:8080/x",
        ] {
            assert!(is_local(url), "{url}");
        }
        for url in ["https://example.com/", "https://localhost.example.com/", "about:blank", "http://8.8.8.8/"] {
            assert!(!is_local(url), "{url}");
        }
    }

    /// A Chrome whose frames are its window less `margin`, as one's were on
    /// a Mac whose display was asleep (a margin of 0x143, and windows no
    /// narrower than 500), or with a margin of `None`, the viewport.
    struct Model {
        window: (i64, i64),
        margin: Option<(i64, i64)>,
        /// How many times kb set the window.
        sets: usize,
    }

    impl Model {
        fn new(margin: Option<(i64, i64)>) -> Model {
            Model { window: (1368, 300), margin, sets: 0 }
        }

        /// The size of a frame made now at this viewport.
        fn frame(&self, viewport: (i64, i64)) -> (i64, i64) {
            match self.margin {
                Some(margin) => (self.window.0 - margin.0, self.window.1 - margin.1),
                None => viewport,
            }
        }

        fn set(&mut self, size: Option<(i64, i64)>) {
            if let Some((width, height)) = size {
                self.window = (width.max(500), height);
                self.sets += 1;
            }
        }
    }

    /// Resize through `viewports`, with each frame arriving `lag` resizes
    /// after it was made, then let the frames catch up. The first frame can
    /// be `odd` by some pixels, as one was: 500x128 from a 500x256 window
    /// whose frames after were 143 short.
    fn run(margin: Option<(i64, i64)>, odd: (i64, i64), lag: usize, viewports: &[(i64, i64)]) -> (Window, Model) {
        let mut window = Window::new(1, (1368, 300));
        let mut chrome = Model::new(margin);
        let mut in_flight = std::collections::VecDeque::new();
        let mut viewport = None;
        for &size in viewports {
            chrome.set(window.resized(viewport, size));
            let mut frame = chrome.frame(size);
            if viewport.is_none() {
                frame = (frame.0 + odd.0, frame.1 + odd.1);
            }
            viewport = Some(size);
            in_flight.push_back(frame);
            if in_flight.len() > lag {
                chrome.set(window.frame(size, in_flight.pop_front().unwrap()));
            }
        }
        let size = viewport.unwrap();
        for frame in in_flight {
            chrome.set(window.frame(size, frame));
        }
        for _ in 0..3 {
            chrome.set(window.frame(size, chrome.frame(size)));
        }
        (window, chrome)
    }

    const ZOOM: [(i64, i64); 9] = [
        (1280, 799),
        (1164, 726),
        (1067, 666),
        (1164, 726),
        (1280, 799),
        (1422, 888),
        (1600, 999),
        (1422, 888),
        (1280, 799),
    ];
    const DRAG: [(i64, i64); 6] = [(1300, 1000), (1400, 900), (1200, 700), (900, 500), (1500, 950), (1200, 700)];

    #[test]
    fn frames_that_fit_keep_the_window_a_browser_bigger() {
        // Frames the size of the viewport, however late: one command per
        // resize, and the window ends a browser's frame taller than the page.
        for lag in 0..4 {
            for viewports in [&ZOOM[..], &DRAG[..], &[(300, 100), (320, 110)][..]] {
                let (_, chrome) = run(None, (0, 0), lag, viewports);
                assert_eq!(chrome.sets, viewports.len(), "lag {lag}, {viewports:?}");
                let last = *viewports.last().unwrap();
                // A Mac makes no window narrower than 500.
                assert_eq!(chrome.window, (last.0.max(500), last.1 + 143), "lag {lag}, {viewports:?}");
            }
        }
    }

    #[test]
    fn frames_that_follow_the_window_end_whole() {
        // Two or three resizes before a frame from the first arrives, as
        // with Ctrl+= twice or a drag: the window used to be moved by C-A
        // and then by C-B, ending at 3C-A-B.
        for lag in 0..4 {
            for odd in [(0, 0), (0, 15)] {
                for viewports in [&ZOOM[..], &DRAG[..]] {
                    let (_, chrome) = run(Some((0, 143)), odd, lag, viewports);
                    let last = *viewports.last().unwrap();
                    assert_eq!(chrome.frame(last), last, "lag {lag}, odd {odd:?}, {viewports:?}");
                    assert_eq!(chrome.window, (last.0, last.1 + 143));
                }
            }
        }
    }

    #[test]
    fn the_first_frame_of_another_size_fits_the_window() {
        // As seen: a 1368x300 window, frames of 1368x157.
        let mut window = Window::new(1, (1368, 300));
        assert_eq!(window.frame((1280, 799), (1368, 157)), Some((1280, 942)));
        assert_eq!(window.frame((1280, 799), (1280, 799)), None);
        // Late, from the window before.
        assert_eq!(window.frame((1280, 799), (1368, 157)), None);
        // As seen too: a 500x256 window whose first frame was 500x128 and
        // the next ones 143 short. The margin is learnt again.
        let mut window = Window::new(1, (500, 256));
        assert_eq!(window.frame((1368, 833), (500, 128)), Some((1368, 961)));
        assert_eq!(window.frame((1368, 833), (1368, 818)), Some((1368, 976)));
        assert_eq!(window.frame((1368, 833), (1368, 833)), None);
    }

    #[test]
    fn a_viewport_narrower_than_a_window_can_be() {
        // The window is asked for once; that the Mac keeps it 500 wide
        // doesn't start a loop of asking again.
        let (mut window, chrome) = run(Some((0, 143)), (0, 0), 0, &[(300, 100)]);
        assert_eq!((chrome.window, chrome.sets), ((500, 243), 1));
        assert_eq!(window.frame((300, 100), chrome.frame((300, 100))), None);
        assert_eq!(window.resized(Some((300, 100)), (320, 110)), Some((320, 253)));
    }

    #[test]
    fn frames_bigger_than_the_viewport_are_cut() {
        let mut window = Window::new(1, (1368, 300));
        window.resized(None, (854, 406));
        window.resized(Some((854, 406)), (413, 406));
        // The Mac's narrowest window around a narrower viewport.
        assert!(window.crop((413, 406), (500, 406)));
        // Whole, or from before the resize, or not holding all of it.
        assert!(!window.crop((413, 406), (413, 406)));
        assert!(!window.crop((413, 406), (854, 406)));
        assert!(!window.crop((413, 406), (500, 300)));
        // Where frames follow the viewport, they never are.
        let mut window = Window::new(1, (500, 256));
        let mut viewport = None;
        for size in [(1280, 799), (413, 406), (300, 100), (854, 406)] {
            window.resized(viewport, size);
            assert!(!window.crop(size, size));
            viewport = Some(size);
        }
    }

    #[test]
    fn cutting_a_png_keeps_its_top_left() {
        use crate::term::graphics::decode_png;
        use crate::term::layers::tests::{encode, frame};
        let png = encode(&frame(1000, 812, |x, y| ((x / 10 + y) % 251) as u8));
        let cut = crop_png(&png, (413.0 / 500.0, 1.0)).unwrap();
        let cut = decode_png(&crate::base64::decode(&cut).unwrap(), Vec::new()).unwrap();
        assert_eq!((cut.width, cut.height), (826, 812));
        let at = |x: u32, y: u32| cut.data[((y * 826 + x) * 3) as usize];
        for (x, y) in [(0, 0), (825, 0), (0, 811), (825, 811), (400, 300)] {
            assert_eq!(at(x, y), ((x / 10 + y) % 251) as u8);
        }
    }
}
