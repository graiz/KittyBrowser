//! On macOS, the copy of the browser's app that kb runs.
//!
//! macOS takes a program for a running app by the file it was started from.
//! kb's browser, started from /Applications/Microsoft Edge.app, counts as
//! Edge running, so a click on Edge in the Dock is sent to that headless
//! copy, which has no windows, and the user's own Edge never starts. Links,
//! hard links and other spellings of the path are the same file, so kb runs
//! the browser from a clone of its app in kb's data folder. On APFS a clone
//! is made at once and shares the app's blocks until the app is updated.
//! Being the same bytes it keeps the app's signature, which the browser's
//! helper processes check: a bundle of links to the app fails that check,
//! and one with a bundle id of its own loses its helpers.
//!
//! A browser also tells its updater where it is, and the last one started
//! wins: from a clone, the updater would look after the clone and leave the
//! user's own browser to go out of date. So kb clones only browsers it knows
//! how to keep from doing that (`updater_switch`).
//!
//! A clone is named for the app and a hash of its path and Info.plist, so a
//! browser that is updated gets a new clone the next time kb starts, which
//! is also when clones nothing runs from are deleted.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

/// Where the clones are, in kb's data folder.
const FOLDER: &str = "browsers";

const LSREGISTER: &str =
    "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

/// What to start for a browser: the program, and a switch it needs.
pub struct Runnable {
    pub program: PathBuf,
    pub switch: Option<&'static str>,
}

/// What to start for `binary`: the same program in kb's clone of its app,
/// or `binary` itself where it isn't in an app kb knows how to clone,
/// `KB_CLONE=0` says not to, or cloning fails (a disk that isn't APFS, say).
pub fn runnable(binary: &Path) -> Runnable {
    match cloned(binary) {
        Ok(runnable) => runnable,
        Err(why) => {
            log(&format!("running {} itself, not a clone: {why}", binary.display()));
            // With no clone to keep, those made before are only taking space.
            if let Ok(dir) = crate::data_dir() {
                std::thread::spawn(move || sweep(&dir.join(FOLDER), ""));
            }
            Runnable { program: binary.to_owned(), switch: None }
        }
    }
}

fn cloned(binary: &Path) -> Result<Runnable, String> {
    if std::env::var_os("KB_CLONE").is_some_and(|value| value == "0") {
        return Err("KB_CLONE is 0".to_owned());
    }
    let (app, inside) = split(binary).ok_or("it isn't in an app")?;
    let app = app.canonicalize().map_err(|e| format!("finding {}: {e}", app.display()))?;
    let plist = read_plist(&app)?;
    let id = bundle_id(&plist).ok_or("its Info.plist has no bundle id kb can read")?;
    let switch = updater_switch(&id).ok_or_else(|| format!("kb can't keep {id} from its updater"))?;
    let copy = clone(&app, &plist, &crate::data_dir()?.join(FOLDER))?;
    Ok(Runnable { program: copy.join(inside), switch: Some(switch) })
}

/// The switch that keeps the browser with this bundle id from registering
/// itself with its updater; `None` for one kb doesn't know. Edge ignores
/// Chromium's switch for this and has one of its own.
fn updater_switch(id: &str) -> Option<&'static str> {
    let is =
        |browser: &str| id.strip_prefix(browser).is_some_and(|channel| channel.is_empty() || channel.starts_with('.'));
    if is("com.microsoft.edgemac") {
        Some("--disable-edgeupdater")
    } else if is("com.google.Chrome") || is("org.chromium.Chromium") {
        Some("--disable-updater-scheduler")
    } else {
        None
    }
}

fn read_plist(app: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(app.join("Contents/Info.plist")).map_err(|e| format!("reading its Info.plist: {e}"))
}

/// The bundle id in an Info.plist in XML, as browsers have.
fn bundle_id(plist: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(plist).ok()?;
    let after = text.split_once("<key>CFBundleIdentifier</key>")?.1.trim_start();
    Some(after.strip_prefix("<string>")?.split_once("</string>")?.0.trim().to_owned())
}

/// Take the clone at `program` out of LaunchServices' list of apps, where
/// starting it put it: left there, it would be a second Edge or Chrome in
/// Open With menus and the default browser setting. Only for a program
/// `runnable` gave; it doesn't wait for lsregister.
pub fn unlist(program: &Path) {
    let Some((app, _)) = split(program) else {
        return;
    };
    let Ok(folder) = crate::data_dir().map(|dir| dir.join(FOLDER)) else {
        return;
    };
    if !app.starts_with(&folder) {
        return;
    }
    let mut apps = vec![app.clone()];
    bundles_inside(&app, 0, &mut apps);
    let child = Command::new(LSREGISTER)
        .arg("-u")
        .args(&apps)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        std::thread::spawn(move || child.wait());
    }
}

/// Delete the clone at `program`, which the browser didn't start from, so
/// that the next start makes a new one: were the clone itself at fault, it
/// would fail every time. One another kb runs from is sound, and kept.
pub fn discard(program: &Path) {
    let Some((app, _)) = split(program) else {
        return;
    };
    let (Some(clone), Ok(dir)) = (app.parent(), crate::data_dir()) else {
        return;
    };
    let folder = dir.join(FOLDER);
    if clone.parent() != Some(folder.as_path()) {
        return;
    }
    let (Some(running), Ok(real)) = (running_programs(), clone.canonicalize()) else {
        return;
    };
    if !running.iter().any(|program| program.starts_with(&real)) {
        delete(&folder, clone);
    }
}

/// The app bundle `binary` is in, and its path inside it:
/// ("/Applications/Microsoft Edge.app", "Contents/MacOS/Microsoft Edge").
fn split(binary: &Path) -> Option<(PathBuf, PathBuf)> {
    let app = binary.ancestors().skip(1).find(|path| path.extension().is_some_and(|e| e == "app"))?;
    let inside = binary.strip_prefix(app).ok()?.to_owned();
    Some((app.to_owned(), inside))
}

/// The apps and app extensions inside `dir` (the browser's helpers), for
/// `unlist`: not inside those, and no deeper than a framework's helpers.
fn bundles_inside(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if path.extension().is_some_and(|e| e == "app" || e == "appex") {
            found.push(path);
        } else {
            bundles_inside(&path, depth + 1, found);
        }
    }
}

/// kb's clone of `app` in `folder`, made now if there isn't one for this
/// version of the app; clones no longer used are deleted while kb starts.
fn clone(app: &Path, plist: &[u8], folder: &Path) -> Result<PathBuf, String> {
    let name = app.file_name().ok_or("the app has no name")?;
    let stem = Path::new(name).file_stem().unwrap_or(name).to_string_lossy();
    let key = format!("{stem}-{:016x}", fnv(&[app.as_os_str().as_bytes(), plist]));
    crate::files::private_dir(folder)?;
    let done = folder.join(&key);
    let copy = done.join(name);
    let whole = || copy.join("Contents/Info.plist").is_file();
    // Marked as just used before looking whether it's there, so that another
    // kb deleting old clones leaves it alone until the browser has started.
    if let Ok(dir) = std::fs::File::open(&done) {
        let _ = dir.set_modified(SystemTime::now());
    }
    if !whole() {
        // Made under another name and renamed when whole, so a kb that
        // stops half way, or another starting at the same time, never
        // leaves a clone that looks finished and isn't.
        let making = folder.join(format!(".{key}.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&making);
        std::fs::create_dir(&making).map_err(|e| format!("creating {}: {e}", making.display()))?;
        let result = clonefile(app, &making.join(name)).and_then(|()| {
            // An app updated while it was cloned could be part old and part
            // new, under the old version's name.
            if read_plist(app)? != plist {
                return Err("the app changed while kb cloned it".to_owned());
            }
            match std::fs::rename(&making, &done) {
                Ok(()) => Ok(()),
                // Another kb finished the same clone first.
                Err(_) if whole() => Ok(()),
                Err(e) => Err(format!("renaming the clone: {e}")),
            }
        });
        if making.exists() {
            let _ = std::fs::remove_dir_all(&making);
        }
        result?;
    }
    let folder = folder.to_owned();
    std::thread::spawn(move || sweep(&folder, &key));
    Ok(copy)
}

fn clonefile(from: &Path, to: &Path) -> Result<(), String> {
    let c = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(|_| "a path with a NUL in it".to_owned());
    let (from_c, to_c) = (c(from)?, c(to)?);
    match unsafe { libc::clonefile(from_c.as_ptr(), to_c.as_ptr(), 0) } {
        0 => Ok(()),
        _ => Err(format!("cloning {}: {}", from.display(), std::io::Error::last_os_error())),
    }
}

/// Delete every clone but `keep`, whole or half made, unless a process runs
/// from it or a kb has just chosen it. Without the list of processes, none.
fn sweep(folder: &Path, keep: &str) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let Some(running) = running_programs() else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // A real folder, not a link to something kb should never delete.
        if name == keep || !is_clone(&name) || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        let Ok(real) = path.canonicalize() else {
            continue;
        };
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|when| when.elapsed().is_ok_and(|age| age > RECENT));
        if !old || running.iter().any(|program| program.starts_with(&real)) {
            continue;
        }
        delete(folder, &path);
    }
}

/// Delete the clone at `path` in `folder`. It is renamed first, so that a kb
/// never finds a clone half deleted.
fn delete(folder: &Path, path: &Path) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let going = match name.starts_with('.') {
        true => path.to_owned(),
        false => folder.join(format!(".{name}.{}", std::process::id())),
    };
    if going == path || std::fs::rename(path, &going).is_ok() {
        if let Err(why) = std::fs::remove_dir_all(&going) {
            log(&format!("deleting {}: {why}", going.display()));
        }
    }
}

/// How long a clone is kept after a kb chose it, or began to make it,
/// whatever runs from it: long enough for that kb to start the browser.
const RECENT: Duration = Duration::from_secs(120);

/// Whether `name` is one kb gives a clone ("Microsoft Edge-" and 16 hex
/// digits), or one being made or deleted (that between a dot and a pid).
fn is_clone(name: &str) -> bool {
    let whole = match name.strip_prefix('.') {
        Some(rest) => match rest.rsplit_once('.') {
            Some((whole, pid)) if pid.parse::<u32>().is_ok() => whole,
            _ => return false,
        },
        None => name,
    };
    whole
        .rsplit_once('-')
        .is_some_and(|(app, hash)| !app.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The programs of every process running, by their paths; `None` if the
/// list can't be had, which must not read as nothing running.
fn running_programs() -> Option<Vec<PathBuf>> {
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return None;
    }
    // Room for processes started since.
    let mut pids = vec![0 as libc::pid_t; count as usize + 64];
    let size = (pids.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    if count <= 0 {
        return None;
    }
    pids.truncate(count as usize);
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let programs: Vec<PathBuf> = pids
        .iter()
        .filter_map(|&pid| {
            let len = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
            (len > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&buffer[..len as usize])))
        })
        .collect();
    // kb itself is one, so an empty list means the paths couldn't be read.
    (!programs.is_empty()).then_some(programs)
}

fn fnv(parts: &[&[u8]]) -> u64 {
    parts
        .iter()
        .flat_map(|part| part.iter().chain([&0u8]))
        .fold(0xcbf2_9ce4_8422_2325, |hash, &byte| (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3))
}

fn log(line: &str) {
    if let Some(path) = std::env::var_os("KB_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "clone: {line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_and_the_path_inside_it() {
        let (app, inside) = split(Path::new("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge")).unwrap();
        assert_eq!(app, Path::new("/Applications/Microsoft Edge.app"));
        assert_eq!(inside, Path::new("Contents/MacOS/Microsoft Edge"));
        assert_eq!(split(Path::new("/usr/bin/chromium")), None);
        assert_eq!(split(Path::new("/Applications/Thing.app")), None);
    }

    #[test]
    fn only_clones_are_deleted() {
        assert!(is_clone("Microsoft Edge-fedcba9876543210"));
        assert!(is_clone("Google Chrome-0123456789abcdef"));
        assert!(is_clone(".Microsoft Edge-fedcba9876543210.99999"));
        for other in [".DS_Store", "Microsoft Edge", "Microsoft Edge-notahash", "-fedcba9876543210", ".x.1", "", "."] {
            assert!(!is_clone(other), "{other}");
        }
    }

    #[test]
    fn a_sweep_leaves_what_is_kept_recent_or_not_a_clone() {
        let folder = crate::files::private_temp_dir("kb-sweep-").unwrap();
        let (keep, old, new) = ("A-0000000000000000", "A-1111111111111111", "B-2222222222222222");
        let abandoned = ".B-3333333333333333.1";
        for name in [keep, old, new, abandoned, "notes"] {
            let dir = folder.join(name);
            std::fs::create_dir_all(dir.join("x.app/Contents")).unwrap();
            if name != new {
                let hours = Duration::from_secs(3 * 3600);
                std::fs::File::open(&dir).unwrap().set_modified(SystemTime::now() - hours).unwrap();
            }
        }
        sweep(&folder, keep);
        let mut left: Vec<_> =
            std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, [keep, new, "notes"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_browser_is_cloned_only_with_a_switch_for_its_updater() {
        assert_eq!(updater_switch("com.microsoft.edgemac"), Some("--disable-edgeupdater"));
        assert_eq!(updater_switch("com.microsoft.edgemac.Beta"), Some("--disable-edgeupdater"));
        assert_eq!(updater_switch("com.google.Chrome"), Some("--disable-updater-scheduler"));
        assert_eq!(updater_switch("com.google.Chrome.canary"), Some("--disable-updater-scheduler"));
        assert_eq!(updater_switch("com.brave.Browser"), None);
        assert_eq!(updater_switch("com.google.ChromeOther"), None);
    }

    #[test]
    fn reads_the_bundle_id() {
        let plist = b"<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>com.google.Chrome</string>\n</dict>";
        assert_eq!(bundle_id(plist).as_deref(), Some("com.google.Chrome"));
        assert_eq!(bundle_id(b"bplist00\xff"), None);
        assert_eq!(bundle_id(b"<dict></dict>"), None);
    }

    #[test]
    fn running_programs_include_this_one() {
        let me = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(running_programs().unwrap().contains(&me));
    }

    #[test]
    fn a_new_version_is_a_new_clone() {
        assert_ne!(fnv(&[b"<string>159</string>"]), fnv(&[b"<string>160</string>"]));
        assert_ne!(fnv(&[b"ab", b"c"]), fnv(&[b"a", b"bc"]));
    }
}
