//! A smoke test of kb itself, with a real browser: start a headless kb,
//! drive it with kb ctl, and check that quitting leaves nothing running.
//! It needs Chrome (or Chromium, Edge or Brave), so it runs only when asked:
//!
//! ```sh
//! KB_SMOKE=1 cargo test --test smoke -- --nocapture
//! ```
//!
//! CI runs it on macOS, Linux and Windows. It uses kbs of its own, named
//! for this test run, and removes their profiles after.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const KB: &str = env!("CARGO_BIN_EXE_kb");

/// How long one kb command may take before the test gives up on it: more
/// than kb gives Chrome to start (`STARTUP`), so that a slow start is
/// reported by kb, saying why.
const COMMAND_LIMIT: Duration = Duration::from_secs(90);

/// How long a kb that was told to quit, or killed, may take to be gone,
/// its browser too.
const GONE_LIMIT: Duration = Duration::from_secs(15);

/// What a kb command printed, and whether it succeeded.
struct Run {
    ok: bool,
    out: String,
    err: String,
}

/// Run kb with `args`, giving up after `COMMAND_LIMIT`.
fn kb(args: &[&str]) -> Run {
    static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir();
    let id = format!("{}-{}", std::process::id(), RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let (out_path, err_path) = (dir.join(format!("kb-smoke-out-{id}")), dir.join(format!("kb-smoke-err-{id}")));
    // Files, not pipes: a headless kb's browser can hold a pipe open after
    // the command that started it has finished.
    let out = std::fs::File::create(&out_path).unwrap();
    let err = std::fs::File::create(&err_path).unwrap();
    let mut child = Command::new(KB).args(args).stdin(Stdio::null()).stdout(out).stderr(err).spawn().unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > COMMAND_LIMIT {
            let _ = child.kill();
            panic!("kb {} took more than {} s", args.join(" "), COMMAND_LIMIT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let read = |path: &Path| {
        let text = String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned();
        let _ = std::fs::remove_file(path);
        text
    };
    let run = Run { ok: status.success(), out: read(&out_path), err: read(&err_path) };
    println!("kb {}: {}\n{}{}", args.join(" "), if run.ok { "ok" } else { "failed" }, run.out, run.err);
    run
}

/// Run kb with `args` and return what it printed, failing the test if it
/// failed.
fn kb_ok(args: &[&str]) -> String {
    let run = kb(args);
    assert!(run.ok, "kb {} failed: {}{}", args.join(" "), run.out, run.err);
    run.out
}

/// The processes whose command line has `word` in it, as (pid, command
/// line): a headless kb named `word`, and the browser it started, whose
/// profile folder is named for it.
fn processes_with(word: &str) -> Vec<(u32, String)> {
    #[cfg(unix)]
    let output = Command::new("ps").args(["-e", "-ww", "-o", "pid=,args="]).output();
    #[cfg(windows)]
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }",
        ])
        .output();
    let output = output.expect("listing processes");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim().split_once(' ')?;
            Some((pid.parse().ok()?, command.to_owned()))
        })
        .filter(|(pid, command)| *pid != std::process::id() && command.contains(word))
        .collect()
}

/// Wait until no process has `word` in its command line.
fn wait_until_gone(word: &str) {
    let start = Instant::now();
    loop {
        let left = processes_with(word);
        if left.is_empty() {
            return;
        }
        if start.elapsed() > GONE_LIMIT {
            panic!("still running after {} s: {left:?}", GONE_LIMIT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Kill a process outright, as a crash would.
fn kill(pid: u32) {
    #[cfg(unix)]
    let status = Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    #[cfg(windows)]
    let status = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).stdout(Stdio::null()).status();
    assert!(status.is_ok_and(|status| status.success()), "couldn't kill {pid}");
}

/// kb's data folder, where its profiles are, as `data_dir` in main.rs
/// finds it.
fn data_dir() -> PathBuf {
    #[cfg(unix)]
    let dir = PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".kittybrowser");
    #[cfg(windows)]
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA")).join("KittyBrowser");
    dir
}

/// The kbs this test started, quit and their profiles removed however it
/// ends.
struct Cleanup {
    names: Vec<String>,
    folder: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for name in &self.names {
            if !processes_with(name).is_empty() {
                let _ = kb(&["ctl", "-i", name, "quit"]);
                let start = Instant::now();
                while !processes_with(name).is_empty() && start.elapsed() < GONE_LIMIT {
                    std::thread::sleep(Duration::from_millis(200));
                }
                for (pid, _) in processes_with(name) {
                    kill(pid);
                }
            }
            let _ = std::fs::remove_dir_all(data_dir().join("profiles").join(name));
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8">
<title>kb smoke test</title>
<h1>Smoke test</h1>
<input id="field">
<button id="button" onclick="document.querySelector('h1').textContent = 'Clicked'">Click</button>
"#;

#[test]
fn a_headless_kb_opens_reads_shoots_and_quits() {
    if std::env::var_os("KB_SMOKE").is_none_or(|value| value != "1") {
        println!("skipped: set KB_SMOKE=1 to start a browser");
        return;
    }
    let pid = std::process::id();
    // Neither name is in the other, so each finds only its own processes.
    let name = format!("smoke-{pid}-first");
    let second = format!("smoke-{pid}-second");
    let folder = std::env::temp_dir().join(format!("kb-smoke-{pid}"));
    std::fs::create_dir_all(&folder).unwrap();
    let mut cleanup = Cleanup { names: Vec::new(), folder: folder.clone() };

    // A name with a space and a #, which a file URL has to escape.
    let page = folder.join("page # with spaces.html");
    std::fs::write(&page, PAGE).unwrap();
    let page = page.to_str().unwrap();

    cleanup.names.push(name.clone());
    let started = kb_ok(&["--headless", "--name", &name, page]);
    assert!(started.contains(&format!("kb {name}, headless")), "{started}");
    let ctl = |args: &[&str]| kb_ok(&[&["ctl", "-i", &name][..], args].concat());
    let ctl_fails = |args: &[&str]| kb(&[&["ctl", "-i", &name][..], args].concat());

    let status = ctl(&["status"]);
    assert!(status.contains("title: kb smoke test"), "{status}");
    assert!(status.contains("%20%23%20"), "the address escapes the space and #: {status}");
    ctl(&["check"]);
    assert_eq!(ctl(&["text", "h1"]).trim(), "Smoke test");

    // Typing beyond ASCII, and a click that lands.
    let typed = "caf\u{e9} \u{1f43e}";
    ctl(&["type", "#field", typed, "--clear"]);
    assert_eq!(ctl(&["text", "#field"]).trim(), typed);
    ctl(&["click", "#button"]);
    assert_eq!(ctl(&["text", "h1"]).trim(), "Clicked");
    // Opening the file again, by its path, loads it afresh.
    ctl(&["open", page]);
    assert_eq!(ctl(&["text", "h1"]).trim(), "Smoke test");

    // A screenshot at a viewport's size: a PNG 375 pixels wide.
    ctl(&["viewport", "375x800"]);
    let shot = folder.join("shot.png");
    ctl(&["screenshot", "--out", shot.to_str().unwrap()]);
    let png = std::fs::read(&shot).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "the screenshot isn't a PNG");
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 375, "the screenshot's width");

    // Failing loudly: an element that isn't there.
    let missing = ctl_fails(&["click", "#missing"]);
    assert!(!missing.ok, "a click on a missing element succeeded: {}", missing.out);

    // A second kb beside it, listed with it.
    cleanup.names.push(second.clone());
    kb_ok(&["--headless", "--name", &second, "about:blank"]);
    let listed = kb_ok(&["list"]);
    assert!(listed.contains(&name) && listed.contains(&second), "{listed}");

    // Killed, as by a crash, the second kb takes its browser with it, and
    // its name can be used again.
    let headless: Vec<_> = processes_with(&second)
        .into_iter()
        // The browser is headless too, but has no --name.
        .filter(|(_, command)| command.contains("--name"))
        .collect();
    assert_eq!(headless.len(), 1, "one headless kb named {second}: {headless:?}");
    assert!(processes_with(&second).len() > 1, "no browser for {second}");
    kill(headless[0].0);
    wait_until_gone(&second);
    kb_ok(&["--headless", "--name", &second, "about:blank"]);

    // Quit, each kb is gone, its browser too, and it is no longer listed.
    for kb_name in [&name, &second] {
        kb_ok(&["ctl", "-i", kb_name, "quit"]);
        wait_until_gone(kb_name);
        let status = kb(&["ctl", "-i", kb_name, "status"]);
        assert!(!status.ok, "{kb_name} still answers after quitting: {}", status.out);
    }
    let listed = kb(&["list"]);
    assert!(!listed.out.contains(&name), "{}", listed.out);
}
