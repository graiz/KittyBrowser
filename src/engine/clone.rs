//! On macOS, the copy of the browser's app that kb runs.
//!
//! macOS knows a running app by where its bundle is. kb's Chrome, started
//! from /Applications/Microsoft Edge.app, counts as Edge running, so a click
//! on Edge in the Dock brings that headless copy forward, which has no
//! windows, instead of starting the user's own Edge. So kb runs the browser
//! from a clone of its app in kb's data folder. On APFS a clone takes no
//! space and is made at once, and being the same bytes it keeps the app's
//! signature, which the browser's helper processes check: a bundle of links
//! to the app fails that check, and so does one with its own bundle id.
//!
//! A clone is named for the app and a hash of its Info.plist, so a browser
//! that updates itself gets a new clone the next time kb starts. Old clones
//! are deleted once no process runs from them.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

/// Where the clones are, in kb's data folder.
const FOLDER: &str = "browsers";

const LSREGISTER: &str =
    "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

/// The program to start for `binary`: the same program in kb's clone of its
/// app, or `binary` itself where it isn't in an app, `KB_CLONE=0` says not
/// to, or the app can't be cloned (a disk that isn't APFS, say).
pub fn runnable(binary: &Path) -> PathBuf {
    if std::env::var_os("KB_CLONE").is_some_and(|value| value == "0") {
        return binary.to_owned();
    }
    let Some((app, inside)) = split(binary) else {
        return binary.to_owned();
    };
    let folder = match crate::data_dir() {
        Ok(dir) => dir.join(FOLDER),
        Err(_) => return binary.to_owned(),
    };
    if app.starts_with(&folder) {
        return binary.to_owned();
    }
    match clone(&app, &folder) {
        Ok(copy) => copy.join(inside),
        Err(why) => {
            log(&format!("running {} itself, not a clone: {why}", app.display()));
            binary.to_owned()
        }
    }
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
/// version of the app; older clones of it are deleted while kb starts.
fn clone(app: &Path, folder: &Path) -> Result<PathBuf, String> {
    let app = app.canonicalize().map_err(|e| format!("finding {}: {e}", app.display()))?;
    let name = app.file_name().ok_or("the app has no name")?.to_owned();
    let plist_path = app.join("Contents/Info.plist");
    let plist = std::fs::read(&plist_path).map_err(|e| format!("reading its Info.plist: {e}"))?;
    let stem = Path::new(&name).file_stem().unwrap_or(&name).to_string_lossy().into_owned();
    // Named for where the app is and for its version, so that a kb running
    // another copy of the same browser (in ~/Applications, say) never takes
    // this one for an old version of its own.
    let place = format!("{stem}-{:016x}-", fnv(&[app.as_os_str().as_bytes()]));
    let key = format!("{place}{:016x}", fnv(&[&plist]));
    crate::files::private_dir(folder)?;
    let done = folder.join(&key);
    let copy = done.join(&name);
    if !copy.join("Contents/Info.plist").is_file() {
        // Made under another name and renamed when whole, so a kb that
        // stops half way, or another starting at the same time, never
        // leaves a clone that looks finished and isn't.
        let making = folder.join(format!(".{key}.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&making);
        std::fs::create_dir(&making).map_err(|e| format!("creating {}: {e}", making.display()))?;
        let result = clonefile(&app, &making.join(&name))
            .and_then(|()| {
                // An app updated while it was cloned could be part old and
                // part new, under the old version's name.
                match std::fs::read(&plist_path) {
                    Ok(now) if now == plist => Ok(()),
                    _ => Err("the app changed while kb cloned it".to_owned()),
                }
            })
            .and_then(|()| {
                // What's left of a clone whose deleting was cut short.
                if done.exists() && !copy.join("Contents/Info.plist").is_file() {
                    let _ = std::fs::remove_dir_all(&done);
                }
                match std::fs::rename(&making, &done) {
                    Ok(()) => Ok(()),
                    // Another kb finished the same clone first.
                    Err(_) if copy.join("Contents/Info.plist").is_file() => Ok(()),
                    Err(e) => Err(format!("renaming the clone: {e}")),
                }
            });
        if result.is_err() || making.exists() {
            let _ = std::fs::remove_dir_all(&making);
        }
        result?;
    }
    // Marked as just used, so that another kb sweeping in the moment before
    // this one starts the browser from it leaves it alone.
    if let Ok(dir) = std::fs::File::open(&done) {
        let _ = dir.set_modified(SystemTime::now());
    }
    let folder = folder.to_owned();
    std::thread::spawn(move || sweep(&folder, &place, &key));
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

/// Delete the clones of the same app (their names start with `place`) other
/// than `keep`, and clones left half made, unless a process runs from them
/// or a kb has just chosen them. Without the list of processes, nothing.
fn sweep(folder: &Path, place: &str, keep: &str) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let Some(running) = running_programs() else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !stale(&name, place, keep, alive) {
            continue;
        }
        // A real folder, not a link to something kb should never delete.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        let recent = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|when| when.elapsed().map_or(true, |age| age < RECENT));
        let Ok(real) = path.canonicalize() else {
            continue;
        };
        if recent || running.iter().any(|program| program.starts_with(&real)) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

/// How long a clone a kb has chosen is kept whatever runs from it: long
/// enough for that kb to start the browser.
const RECENT: Duration = Duration::from_secs(120);

/// Whether the entry `name` in the clones' folder is one to delete: a clone
/// of the app at `place` that isn't `keep`, or a half-made one whose kb has
/// gone.
fn stale(name: &str, place: &str, keep: &str, alive: impl Fn(i32) -> bool) -> bool {
    if let Some(making) = name.strip_prefix('.') {
        return making
            .rsplit_once('.')
            .and_then(|(_, pid)| pid.parse::<i32>().ok())
            .is_some_and(|pid| pid > 0 && pid != std::process::id() as i32 && !alive(pid));
    }
    name != keep
        && name.strip_prefix(place).is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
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
    fn old_clones_and_abandoned_ones_are_stale() {
        let dead = |_| false;
        let place = "Microsoft Edge-1111111111111111-";
        let keep = "Microsoft Edge-1111111111111111-0123456789abcdef";
        assert!(!stale(keep, place, keep, dead));
        assert!(stale("Microsoft Edge-1111111111111111-fedcba9876543210", place, keep, dead));
        // The same browser elsewhere, another browser, or not a clone.
        assert!(!stale("Microsoft Edge-2222222222222222-fedcba9876543210", place, keep, dead));
        assert!(!stale("Google Chrome-1111111111111111-fedcba9876543210", place, keep, dead));
        assert!(!stale("Microsoft Edge-1111111111111111-notahash", place, keep, dead));
        // Half made: deleted once its kb has gone.
        assert!(stale(".Microsoft Edge-1111111111111111-fedcba9876543210.99999", place, keep, dead));
        assert!(!stale(".Microsoft Edge-1111111111111111-fedcba9876543210.99999", place, keep, |_| true));
        assert!(!stale(".Microsoft Edge-1111111111111111-fedcba9876543210.0", place, keep, dead));
        assert!(!stale(".DS_Store", place, keep, dead));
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
