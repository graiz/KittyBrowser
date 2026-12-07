use super::input::{Button, Event, Mouse, MouseKind, Parser};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::Threading::*;

static ORIGINAL: Mutex<Option<(u32, u32)>> = Mutex::new(None);

fn raw_input_mode(input: u32) -> u32 {
    // PSReadLine can leave mouse input disabled when it starts a command.
    (input | ENABLE_MOUSE_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_EXTENDED_FLAGS)
        & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_QUICK_EDIT_MODE)
}

pub fn enter_raw() -> io::Result<()> {
    let (mut input, mut output) = (0, 0);
    unsafe {
        let stdin = GetStdHandle(STD_INPUT_HANDLE);
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        if GetConsoleMode(stdin, &mut input) == 0 || GetConsoleMode(stdout, &mut output) == 0 {
            return Err(io::Error::other("needs to run in a Windows terminal"));
        }
        let mut saved = ORIGINAL.lock().unwrap_or_else(|e| e.into_inner());
        saved.get_or_insert((input, output));
        SetConsoleCtrlHandler(Some(closing), 1);
        let raw = raw_input_mode(input);
        if SetConsoleMode(stdout, output | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING) == 0 {
            return Err(io::Error::last_os_error());
        }
        if SetConsoleMode(stdin, raw) == 0 {
            let error = io::Error::last_os_error();
            SetConsoleMode(stdout, output);
            return Err(error);
        }
    }
    Ok(())
}

/// Set once the console is closing, the user is logging off or Ctrl+Break
/// was pressed: `read_events` then says the terminal has gone, and kb quits
/// as it does when a Unix terminal closes.
static CLOSING: AtomicBool = AtomicBool::new(false);

/// How long kb is given to quit once the console is closing. Windows ends
/// the process five seconds after it tells it, whatever kb is doing.
const CLOSING_WAIT: Duration = Duration::from_secs(4);

/// The console's control handler. Windows ends the process when this
/// returns, so it waits while kb quits by itself: without that the job
/// object would kill Chrome before it wrote its cookies down, the control
/// pipe's file would be left, and after Ctrl+Break the shell would be left
/// in kb's console modes. Ctrl+C is not handled here: in raw mode it comes
/// as a key.
unsafe extern "system" fn closing(event: u32) -> windows_sys::core::BOOL {
    if matches!(event, CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
        CLOSING.store(true, Ordering::SeqCst);
        // kb exiting ends this thread too. If it hasn't by then, the
        // default handler ends it.
        std::thread::sleep(CLOSING_WAIT);
    }
    0
}

/// Drop what the console has sent and kb hasn't read.
pub fn discard_input() {
    unsafe { FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE)) };
}

pub fn restore() {
    if let Some((input, output)) = *ORIGINAL.lock().unwrap_or_else(|e| e.into_inner()) {
        unsafe {
            SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), input);
            SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), output);
        }
    }
}

thread_local! {
    static SURROGATE: std::cell::Cell<Option<u16>> = const { std::cell::Cell::new(None) };
    static MOUSE: std::cell::RefCell<MouseState> = const { std::cell::RefCell::new(MouseState {
        buttons: 0, wheel_x: 0, wheel_y: 0,
    }) };
}

/// Wait up to `timeout` for console input and read what has come, up to 64
/// records. `None` when nothing came, or when `wanted` says, once something
/// has, that it isn't to be read after all.
fn read_records(timeout: Duration, wanted: impl Fn() -> bool) -> io::Result<Option<Vec<INPUT_RECORD>>> {
    // Before the mode is put right below: once an editor has the console,
    // its mode is the editor's.
    if !wanted() {
        return Ok(None);
    }
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    // Console modes are shared with the hosting shell and other attached clients.
    let mut mode = 0;
    if unsafe { GetConsoleMode(input, &mut mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let raw = raw_input_mode(mode);
    if raw != mode && unsafe { SetConsoleMode(input, raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ready = unsafe { WaitForSingleObject(input, timeout.as_millis().min(u32::MAX as u128 - 1) as u32) };
    if ready == WAIT_TIMEOUT {
        return Ok(None);
    }
    if ready != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    if !wanted() {
        return Ok(None);
    }
    let mut records: [INPUT_RECORD; 64] = unsafe { std::mem::zeroed() };
    let mut count = 0;
    if unsafe { ReadConsoleInputW(input, records.as_mut_ptr(), records.len() as u32, &mut count) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(records[..count as usize].to_vec()))
}

fn append_key(key: KEY_EVENT_RECORD, bytes: &mut Vec<u8>) {
    if key.bKeyDown == 0 {
        return;
    }
    let unit = unsafe { key.uChar.UnicodeChar };
    if unit == 0 {
        return;
    }
    for _ in 0..key.wRepeatCount {
        SURROGATE.with(|saved| {
            if (0xd800..=0xdbff).contains(&unit) {
                saved.set(Some(unit));
                return;
            }
            let code = match saved.take() {
                Some(high) if (0xdc00..=0xdfff).contains(&unit) => {
                    0x10000 + ((high as u32 - 0xd800) << 10) + unit as u32 - 0xdc00
                }
                _ => unit as u32,
            };
            let character = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
            bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
        });
    }
}

/// How long a lone Esc at the end of what was read waits for the rest of a
/// sequence. The console hands VT input over as one record per character,
/// at most 64 to a read, so a sequence can be cut just after its Esc, which
/// the parser would take for the key.
const ESC_WAIT: Duration = Duration::from_millis(10);

/// Read what the console has, waiting up to 50 ms, as events, and how many
/// bytes of terminal input they came from. `None` when nothing came, or
/// when `paused` is set by the time it did: the keys are then left for
/// whoever has the console (an editor). As the Unix `read_events`.
pub fn read_events(parser: &mut Parser, paused: &AtomicBool) -> io::Result<Option<(Vec<Event>, usize)>> {
    if CLOSING.load(Ordering::SeqCst) {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the terminal closed"));
    }
    let wanted = || !paused.load(Ordering::SeqCst);
    let Some(mut records) = read_records(Duration::from_millis(50), wanted)? else { return Ok(None) };
    let (mut bytes, mut events, mut read) = (Vec::new(), Vec::new(), 0);
    loop {
        for record in records {
            match record.EventType as u32 {
                KEY_EVENT => append_key(unsafe { record.Event.KeyEvent }, &mut bytes),
                MOUSE_EVENT => {
                    read += bytes.len();
                    events.extend(parser.feed(&bytes));
                    bytes.clear();
                    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
                    if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    MOUSE.with(|state| {
                        events.extend(state.borrow_mut().feed(unsafe { record.Event.MouseEvent }, info.srWindow));
                    });
                }
                _ => {}
            }
        }
        // The rest of a sequence cut after its Esc comes straight after; a
        // lone Esc that nothing follows is the key.
        if bytes.last() != Some(&0x1b) {
            break;
        }
        match read_records(ESC_WAIT, wanted)? {
            Some(more) => records = more,
            None => break,
        }
    }
    read += bytes.len();
    events.extend(parser.feed(&bytes));
    Ok(Some((events, read)))
}

#[derive(Default)]
struct MouseState {
    buttons: u32,
    wheel_x: i32,
    wheel_y: i32,
}

impl MouseState {
    fn feed(&mut self, record: MOUSE_EVENT_RECORD, viewport: SMALL_RECT) -> Vec<Event> {
        let buttons = record.dwButtonState & 31;
        let base = Mouse {
            kind: MouseKind::Move,
            button: None,
            x: (i32::from(record.dwMousePosition.X) - i32::from(viewport.Left) + 1).max(1) as u32,
            y: (i32::from(record.dwMousePosition.Y) - i32::from(viewport.Top) + 1).max(1) as u32,
            cell_coordinates: true,
            ctrl: record.dwControlKeyState & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0,
            alt: record.dwControlKeyState & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0,
            shift: record.dwControlKeyState & SHIFT_PRESSED != 0,
        };
        let mut events = Vec::new();
        for (bit, button) in [
            (FROM_LEFT_1ST_BUTTON_PRESSED, Button::Left),
            (FROM_LEFT_2ND_BUTTON_PRESSED, Button::Middle),
            (RIGHTMOST_BUTTON_PRESSED, Button::Right),
            (FROM_LEFT_3RD_BUTTON_PRESSED, Button::Back),
            (FROM_LEFT_4TH_BUTTON_PRESSED, Button::Forward),
        ] {
            if (buttons ^ self.buttons) & bit != 0 {
                let kind = if buttons & bit != 0 { MouseKind::Press } else { MouseKind::Release };
                events.push(Event::Mouse(Mouse { kind, button: Some(button), ..base }));
            }
        }
        self.buttons = buttons;
        if record.dwEventFlags & MOUSE_MOVED != 0 {
            let button = match buttons {
                b if b & FROM_LEFT_1ST_BUTTON_PRESSED != 0 => Some(Button::Left),
                b if b & FROM_LEFT_2ND_BUTTON_PRESSED != 0 => Some(Button::Middle),
                b if b & RIGHTMOST_BUTTON_PRESSED != 0 => Some(Button::Right),
                _ => None,
            };
            events.push(Event::Mouse(Mouse { button, ..base }));
        }
        let delta = (record.dwButtonState >> 16) as i16 as i32;
        let wheel = if record.dwEventFlags & MOUSE_WHEELED != 0 {
            self.wheel_y += delta;
            let ticks = self.wheel_y / 120;
            self.wheel_y %= 120;
            Some((0, -ticks))
        } else if record.dwEventFlags & MOUSE_HWHEELED != 0 {
            self.wheel_x += delta;
            let ticks = self.wheel_x / 120;
            self.wheel_x %= 120;
            Some((ticks, 0))
        } else {
            None
        };
        if let Some((x, y)) = wheel.filter(|ticks| *ticks != (0, 0)) {
            events.push(Event::Mouse(Mouse { kind: MouseKind::Wheel(x, y), ..base }));
        }
        events
    }
}

/// Ask the console `query` with input in raw mode, as `super::ask` does on
/// Unix, and read its replies until `graphics_answer` can tell what they
/// say, or `limit` passes. `None` when kb isn't in a console.
pub fn ask(query: &[u8], limit: Duration) -> Option<Vec<u8>> {
    enter_raw().ok()?;
    super::write(query);
    let mut answer = Vec::new();
    let deadline = Instant::now() + limit;
    while super::graphics_answer(&answer).is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match read_records(left, || true) {
            Ok(Some(records)) => {
                for record in records {
                    if record.EventType as u32 == KEY_EVENT {
                        append_key(unsafe { record.Event.KeyEvent }, &mut answer);
                    }
                }
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
    restore();
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::wide;

    #[test]
    fn reader_repairs_console_modes_changed_by_another_client() {
        use std::os::windows::process::CommandExt;
        const CHILD: &str = "KB_CONSOLE_MODE_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "term::windows::tests::reader_repairs_console_modes_changed_by_another_client",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use windows_sys::Win32::Storage::FileSystem::*;
        // CREATE_NO_WINDOW gives this child a private console without touching the user's pane.
        unsafe {
            let handle = CreateFileW(
                wide("CONIN$").as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            assert_ne!(handle, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
            let original = GetStdHandle(STD_INPUT_HANDLE);
            assert_ne!(SetStdHandle(STD_INPUT_HANDLE, handle), 0);
            let mut mode = 0;
            assert_ne!(GetConsoleMode(handle, &mut mode), 0);
            let cooked =
                (mode | ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_EXTENDED_FLAGS)
                    & !ENABLE_MOUSE_INPUT;
            assert_ne!(SetConsoleMode(handle, cooked), 0);
            read_records(Duration::ZERO, || true).unwrap();
            assert_ne!(GetConsoleMode(handle, &mut mode), 0);
            assert_eq!(mode, raw_input_mode(cooked));
            assert_ne!(SetStdHandle(STD_INPUT_HANDLE, original), 0);
            assert_ne!(CloseHandle(handle), 0);
        }
    }

    fn mouse_record(buttons: u32, flags: u32) -> MOUSE_EVENT_RECORD {
        MOUSE_EVENT_RECORD {
            dwMousePosition: COORD { X: 10, Y: 55 },
            dwButtonState: buttons,
            dwControlKeyState: LEFT_CTRL_PRESSED | LEFT_ALT_PRESSED | SHIFT_PRESSED,
            dwEventFlags: flags,
        }
    }

    #[test]
    fn native_clicks_and_drags_use_pane_cells_and_preserve_modifiers() {
        let viewport = SMALL_RECT { Left: 4, Top: 50, Right: 80, Bottom: 70 };
        let mut state = MouseState::default();
        let down = state.feed(mouse_record(FROM_LEFT_1ST_BUTTON_PRESSED, 0), viewport);
        let Event::Mouse(mouse) = down[0] else { panic!("expected a mouse event") };
        assert_eq!(down.len(), 1);
        assert_eq!((mouse.x, mouse.y), (7, 6));
        assert!(mouse.cell_coordinates && mouse.ctrl && mouse.alt && mouse.shift);
        assert_eq!(mouse.kind, MouseKind::Press);
        assert_eq!(mouse.button, Some(Button::Left));
        assert_eq!(
            state.feed(mouse_record(FROM_LEFT_1ST_BUTTON_PRESSED, MOUSE_MOVED), viewport),
            [Event::Mouse(Mouse { kind: MouseKind::Move, ..mouse })]
        );
        assert_eq!(
            state.feed(mouse_record(0, 0), viewport),
            [Event::Mouse(Mouse { kind: MouseKind::Release, ..mouse })]
        );
        assert_eq!(
            state.feed(mouse_record(FROM_LEFT_1ST_BUTTON_PRESSED, DOUBLE_CLICK), viewport),
            [Event::Mouse(mouse)]
        );
    }

    #[test]
    fn native_wheels_accumulate_partial_ticks_with_the_right_direction() {
        let viewport = SMALL_RECT { Left: 0, Top: 0, Right: 80, Bottom: 70 };
        let mut state = MouseState::default();
        assert!(state.feed(mouse_record(60 << 16, MOUSE_WHEELED), viewport).is_empty());
        let Event::Mouse(up) = state.feed(mouse_record(60 << 16, MOUSE_WHEELED), viewport)[0] else {
            panic!("expected a wheel event")
        };
        assert_eq!(up.kind, MouseKind::Wheel(0, -1));
        let Event::Mouse(down) = state.feed(mouse_record((-120_i16 as u16 as u32) << 16, MOUSE_WHEELED), viewport)[0]
        else {
            panic!("expected a wheel event")
        };
        assert_eq!(down.kind, MouseKind::Wheel(0, 1));
        let Event::Mouse(right) = state.feed(mouse_record(120 << 16, MOUSE_HWHEELED), viewport)[0] else {
            panic!("expected a wheel event")
        };
        assert_eq!(right.kind, MouseKind::Wheel(1, 0));
    }

    #[test]
    fn raw_mode_enables_mouse_input_after_an_interactive_shell() {
        use super::*;
        let shell = ENABLE_ECHO_INPUT | ENABLE_QUICK_EDIT_MODE | ENABLE_INSERT_MODE | ENABLE_EXTENDED_FLAGS;
        let raw = raw_input_mode(shell);
        assert_ne!(raw & ENABLE_MOUSE_INPUT, 0);
        assert_ne!(raw & ENABLE_VIRTUAL_TERMINAL_INPUT, 0);
        assert_ne!(raw & ENABLE_EXTENDED_FLAGS, 0);
        assert_eq!(raw & (ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_QUICK_EDIT_MODE), 0);
        assert_ne!(raw & ENABLE_INSERT_MODE, 0);
        assert_eq!(raw_input_mode(shell | ENABLE_MOUSE_INPUT), raw);
    }
}
