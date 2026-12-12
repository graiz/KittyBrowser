//! Pane size in cells and pixels.
//!
//! A new Rex pane reports 80x24 for a moment before
//! it is laid out, so the app polls `window` rather than trusting the first
//! reading.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Window {
    pub cols: u16,
    pub rows: u16,
    /// Zero when the terminal doesn't fill in the pixel fields.
    pub width_px: u16,
    pub height_px: u16,
}

/// Device pixels per CSS pixel for a terminal whose cells are `window`'s:
/// cells 24 pixels tall or more are a high-density screen's (or a large
/// font's, which the page then matches). None if the terminal doesn't say
/// its size in pixels.
pub fn scale_for(window: &Window) -> Option<f64> {
    if window.width_px == 0 || window.height_px == 0 || window.rows == 0 {
        return None;
    }
    Some(if window.height_px / window.rows >= 24 { 2.0 } else { 1.0 })
}

/// `scale_for` the pane. A new pane may not have its size yet (Rex's are
/// 80x24 with no pixels for a moment): that one is waited for, briefly.
/// A terminal that says no pixel size at all (Windows' console, some
/// multiplexers) isn't.
pub fn settled_scale() -> Option<f64> {
    if cfg!(windows) {
        return None;
    }
    settle(window, std::time::Duration::from_millis(300))
}

fn settle(read: impl Fn() -> Option<Window>, limit: std::time::Duration) -> Option<f64> {
    let start = std::time::Instant::now();
    loop {
        let window = read()?;
        if let Some(scale) = scale_for(&window) {
            return Some(scale);
        }
        let placeholder = (window.cols, window.rows) == (80, 24);
        if !placeholder || start.elapsed() > limit {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

pub fn window() -> Option<Window> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::*;
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } == 0 {
            return None;
        }
        Some(Window {
            cols: (info.srWindow.Right - info.srWindow.Left + 1) as u16,
            rows: (info.srWindow.Bottom - info.srWindow.Top + 1) as u16,
            width_px: 0,
            height_px: 0,
        })
    }
    #[cfg(unix)]
    {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut size) } < 0 || size.ws_col == 0 || size.ws_row == 0 {
            return None;
        }
        Some(Window { cols: size.ws_col, rows: size.ws_row, width_px: size.ws_xpixel, height_px: size.ws_ypixel })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_follows_the_cells() {
        let window = |rows, height_px| Window { cols: 100, rows, width_px: 800, height_px };
        // A 1x screen's 14 or 16 pixel cells, and a Retina screen's 34.
        assert_eq!(scale_for(&window(48, 672)), Some(1.0));
        assert_eq!(scale_for(&window(45, 720)), Some(1.0));
        assert_eq!(scale_for(&window(50, 1700)), Some(2.0));
        assert_eq!(scale_for(&window(50, 0)), None);
    }

    #[test]
    fn waits_only_for_a_new_pane() {
        let quick = std::time::Duration::from_secs(5);
        let start = std::time::Instant::now();
        // No pixels and not a new pane's 80x24: no waiting.
        let none = || Some(Window { cols: 120, rows: 40, width_px: 0, height_px: 0 });
        assert_eq!(settle(none, quick), None);
        assert!(start.elapsed() < std::time::Duration::from_millis(100));
        // A new pane gets its pixels after a moment.
        let calls = std::cell::Cell::new(0);
        let later = || {
            calls.set(calls.get() + 1);
            Some(match calls.get() {
                1 | 2 => Window { cols: 80, rows: 24, width_px: 0, height_px: 0 },
                _ => Window { cols: 100, rows: 50, width_px: 1400, height_px: 1400 },
            })
        };
        assert_eq!(settle(later, quick), Some(2.0));
        assert_eq!(settle(|| None, quick), None);
    }
}
