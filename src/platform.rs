//! Operating-system services shared by the browser and its tools.

use std::path::{Path, PathBuf};

#[cfg(windows)]
pub mod windows;

/// The user's home folder: HOME on Unix, the profile folder on Windows.
pub fn home() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        std::env::home_dir()
    }
}

/// Where the file chooser starts when it knows no better: the home folder,
/// or without one the root, which is always there to list.
pub fn home_or_root() -> PathBuf {
    home().unwrap_or_else(|| PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" }))
}

pub fn file_url(path: &Path) -> Result<String, String> {
    let path = path.canonicalize().map_err(|e| format!("opening {}: {e}", path.display()))?;
    let text = path.to_str().ok_or("the file path isn't valid Unicode")?;
    #[cfg(windows)]
    let text = text
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!("//{rest}"))
        .unwrap_or_else(|| text.strip_prefix(r"\\?\").unwrap_or(text).to_owned())
        .replace('\\', "/");
    let mut encoded = String::new();
    for byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(*byte as char)
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    #[cfg(windows)]
    if let Some(unc) = encoded.strip_prefix("//") {
        return Ok(format!("file://{unc}"));
    }
    Ok(format!("file://{}{}", if encoded.starts_with('/') { "" } else { "/" }, encoded))
}

/// Whether the user's usual browser can be opened from here: not over ssh,
/// where it would open on the other computer.
pub fn has_browser() -> bool {
    std::env::var_os("SSH_CONNECTION").is_none()
}

/// Open a web address in the user's usual browser. The address is passed as
/// an argument, never through a shell.
pub fn open_in_browser(url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    let mut child = command.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    // Waited for elsewhere, so that it leaves no zombie and kb doesn't stop.
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_file_urls_escape_names() {
        let folder = crate::files::private_temp_dir("kb-url-test-").unwrap();
        let path = folder.join("a #%.html");
        std::fs::write(&path, b"").unwrap();
        let url = super::file_url(&path).unwrap();
        assert!(url.starts_with("file:///"), "{url}");
        assert!(url.ends_with("a%20%23%25.html"), "{url}");
        assert!(!url.contains('\\'));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
