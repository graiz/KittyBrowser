//! `kb doctor`: check that this machine and this terminal can run kb, and
//! say what to fix when they can't.
//!
//! Most first runs that go wrong go wrong the same few ways: a terminal
//! without the kitty graphics protocol, tmux, or no Chrome. kb itself can
//! only show a blank pane or stray escape codes then, so this names the
//! cause before the user has to guess.

use crate::term::Graphics;
use std::time::Duration;

/// The terminals kb is known to draw in, and where to get them.
pub const TERMINALS: &[(&str, &str)] = &[
    ("Ghostty", "https://ghostty.org"),
    ("kitty", "https://sw.kovidgoyal.net/kitty"),
    ("WezTerm", "https://wezterm.org"),
    ("Rex", "https://www.superlogical.com"),
    ("Windows Terminal", "https://aka.ms/terminal"),
];

/// How long kb waits for the terminal to say whether it draws kitty
/// graphics before going ahead anyway. kb doctor isn't in a hurry, so it
/// waits longer, which gets an answer over slower links.
pub const ASK_KB: Duration = Duration::from_millis(1500);
const ASK_DOCTOR: Duration = Duration::from_secs(5);

/// The multiplexer kb is running inside, if any: these sit between kb and
/// the terminal and don't pass its images on, whatever the terminal outside
/// them supports. TMUX and ZELLIJ are set inside them; reached over ssh,
/// only TERM is left, and tmux names itself screen there by default.
fn multiplexer(tmux: bool, zellij: bool, term: &str) -> Option<&'static str> {
    if tmux || term.starts_with("tmux") {
        Some("tmux")
    } else if zellij {
        Some("Zellij")
    } else if term.starts_with("screen") {
        Some("tmux or screen")
    } else {
        None
    }
}

fn multiplexer_here() -> Option<&'static str> {
    multiplexer(
        std::env::var_os("TMUX").is_some(),
        std::env::var_os("ZELLIJ").is_some(),
        &std::env::var("TERM").unwrap_or_default(),
    )
}

/// The terminal's name, to show; what it can do is asked of it directly.
/// It comes from variables that multiplexers and ssh pass on, so it can
/// name the terminal outside them.
fn terminal_name(program: Option<&str>, term: &str, rex: bool) -> Option<String> {
    Some(match program {
        Some("Apple_Terminal") => "Terminal".to_owned(),
        Some("iTerm.app") => "iTerm2".to_owned(),
        Some("vscode") => "VS Code's terminal".to_owned(),
        Some("ghostty") => "Ghostty".to_owned(),
        Some("rex") => "Rex".to_owned(),
        Some(name) if !name.is_empty() => name.to_owned(),
        _ if term == "xterm-kitty" => "kitty".to_owned(),
        _ if term == "xterm-ghostty" => "Ghostty".to_owned(),
        _ if rex => "Rex".to_owned(),
        _ => return None,
    })
}

fn terminal_name_here() -> Option<String> {
    if std::env::var_os("WT_SESSION").is_some() {
        return Some("Windows Terminal".to_owned());
    }
    terminal_name(
        std::env::var("TERM_PROGRAM").ok().as_deref(),
        &std::env::var("TERM").unwrap_or_default(),
        std::env::var_os("REX_SESSION").is_some(),
    )
}

/// "Ghostty, kitty, WezTerm or Rex".
fn terminal_list() -> String {
    list(TERMINALS.iter().map(|(name, _)| *name).collect())
}

/// The terminals kb draws kitty graphics in: not WezTerm, where it draws
/// sixel, nor Windows Terminal, which has only sixel.
fn kitty_terminal_list() -> String {
    list(
        TERMINALS
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| !["WezTerm", "Windows Terminal"].contains(name))
            .collect(),
    )
}

/// Names as a sentence lists them: "a, b or c".
fn list(names: Vec<&str>) -> String {
    match names.split_last() {
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// Why the terminal can't draw. A name from `TERMINALS` was passed on
/// through something kb didn't recognise, so that terminal isn't blamed.
fn why_no_graphics(multiplexer: Option<&str>, terminal: Option<&str>) -> String {
    if let Some(name) = multiplexer {
        return format!(
            "kb is running inside {name}, which doesn't pass the kitty graphics\n\
             protocol or sixel on to your terminal. Run kb outside {name}, in one of these:"
        );
    }
    let this = terminal.filter(|name| !TERMINALS.iter().any(|(known, _)| known == name)).unwrap_or("this terminal");
    format!(
        "kb draws real web pages in your terminal, pixel for pixel, using the\n\
         kitty graphics protocol (or sixel, more slowly), and {this} supports neither.\n\
         Run kb in a terminal that does:"
    )
}

/// Why kb can't run here, for a terminal that answered without kitty
/// graphics: the banner from the help, what's missing, and where kb runs.
pub fn no_graphics() -> String {
    let why = why_no_graphics(multiplexer_here(), terminal_name_here().as_deref());
    let mut text = String::from("\n");
    for line in crate::ui::ART {
        text.push_str(&format!("  \x1b[38;5;141m{line}\x1b[0m\n"));
    }
    text.push_str(&format!("\n{why}\n\n"));
    for (name, url) in TERMINALS {
        text.push_str(&format!("    {name:<9} {url}\n"));
    }
    text.push_str(
        "\nkb doctor checks your setup. If you're sure the terminal can draw\n\
         kitty graphics, KB_FORCE=1 kb starts it anyway; KB_SIXEL=1 kb, sixel.\n\n\
         Here kb can still draw pages in characters (ASCII mode): text as text,\n\
         pictures in coloured blocks.\n\n",
    );
    text
}

/// Say why the terminal can't draw kitty graphics, and ask whether to
/// draw pages in characters instead. Enter means yes; anything but a yes,
/// or no answer, means no.
pub fn ask_for_ascii() -> bool {
    use std::io::Write;
    eprint!("{}Neither kitty graphics nor sixel is available here. Fall back to ASCII mode? [Y/n] ", no_graphics());
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    match std::io::stdin().read_line(&mut answer) {
        Ok(n) if n > 0 => yes(&answer),
        _ => false,
    }
}

/// Whether an answer to a [Y/n] question is yes; an empty one is.
fn yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes")
}

struct Report {
    problems: usize,
}

impl Report {
    fn ok(&self, what: &str, detail: &str) {
        println!("  ok    {what}: {detail}");
    }
    fn note(&self, what: &str, detail: &str) {
        println!("  note  {what}: {detail}");
    }
    fn fail(&mut self, what: &str, detail: &str) {
        self.problems += 1;
        println!("  FAIL  {what}: {detail}");
    }
}

/// Run `kb doctor`. Returns the exit status: 1 when something would stop kb
/// from working.
pub fn run() -> i32 {
    let mut report = Report { problems: 0 };
    println!("kb {} on {}\n", env!("CARGO_PKG_VERSION"), std::env::consts::OS);

    // The name is only to show: whether it can draw is asked of it next.
    let name = terminal_name_here().unwrap_or_else(|| "not one kb knows by name".to_owned());
    match multiplexer_here() {
        Some(multiplexer) => report.note("terminal", &format!("{name}, through {multiplexer}")),
        None => report.note("terminal", &name),
    }
    let terminal = {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
    };
    let draws = crate::term::graphics(ASK_DOCTOR);
    let wezterm = crate::term::in_wezterm();
    match (draws.map(|support| (support, support.best(wezterm))), multiplexer_here()) {
        (Some((_, Graphics::Kitty)), _) => report.ok("graphics", "the terminal draws kitty graphics"),
        (Some((support, Graphics::Sixel)), _) if support.kitty => report.ok(
            "graphics",
            "WezTerm draws kitty graphics and sixel: kb draws pages in sixel, as WezTerm draws kitty images \
             laid over each other wrong; Kitty graphics mode in the ⋮ menu tries them anyway",
        ),
        (Some((_, Graphics::Sixel)), Some(name)) => report.ok(
            "graphics",
            &format!(
                "{name} passes sixel on but not kitty graphics, so kb draws pages in sixel, whole each frame, \
                 which is slower; for kitty graphics, run kb outside {name}"
            ),
        ),
        (Some((_, Graphics::Sixel)), None) => report.ok(
            "graphics",
            &format!(
                "the terminal draws sixel, not kitty graphics: kb draws pages in sixel, whole each frame, \
                 which is slower; {} draw kitty graphics",
                kitty_terminal_list()
            ),
        ),
        (Some((_, Graphics::Text)), Some(name)) => report.note(
            "graphics",
            &format!(
                "{name} doesn't pass kitty graphics or sixel on, so kb draws pages in characters; run kb outside it"
            ),
        ),
        (Some((_, Graphics::Text)), None) => report.note(
            "graphics",
            &format!(
                "the terminal draws neither kitty graphics nor sixel, so kb draws pages in characters; {} draw pixels",
                terminal_list()
            ),
        ),
        (None, _) if !terminal => {
            report.note("graphics", "not asked: this isn't a terminal; run kb doctor in the pane kb will use")
        }
        (None, _) => report
            .note("graphics", &format!("the terminal didn't answer in {} s (a very slow link?)", ASK_DOCTOR.as_secs())),
    }

    match crate::engine::chrome::find_binary() {
        Ok(path) => report.ok("browser", &path.display().to_string()),
        Err(why) => report.fail("browser", &why),
    }
    if crate::engine::chrome::translated() {
        report.note(
            "rosetta",
            "this kb is an Intel build running under Rosetta; it starts Chrome natively, but for kb itself \
             reinstall it for Apple Silicon: rustup target add aarch64-apple-darwin, then cargo install --path . \
             --target aarch64-apple-darwin",
        );
    }

    match crate::data_dir() {
        Ok(dir) => {
            let probe = dir.join(".doctor");
            match std::fs::write(&probe, "") {
                Ok(()) => {
                    #[cfg(unix)]
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::remove_file(&probe);
                    #[cfg(unix)]
                    {
                        let mode = std::fs::metadata(&dir).map_or(0o700, |file| file.permissions().mode() & 0o777);
                        if mode & 0o077 == 0 {
                            report.ok("data", &dir.display().to_string());
                        } else {
                            report.note(
                                "data",
                                &format!(
                                    "{} is mode {mode:o}, and this filesystem won't let kb make it private: other \
                                 users may reach your sign-ins and kb's socket, which runs script in your pages",
                                    dir.display()
                                ),
                            );
                        }
                    }
                    #[cfg(windows)]
                    report.ok("data", &format!("{} (current-user ACL)", dir.display()));
                }
                Err(error) => report.fail("data", &format!("can't write in {}: {error}", dir.display())),
            }
        }
        Err(error) => report.fail("data", &error),
    }

    report.note("agent skill", &crate::skill::status().unwrap_or_else(|error| error));
    report.note(
        "mcp",
        if crate::mcp::enabled() { "on (kb mcp off turns it off)" } else { "off (kb mcp on turns it on)" },
    );

    println!();
    if report.problems == 0 && draws.is_none() {
        println!("Nothing is missing, but the terminal couldn't be asked about graphics.");
        0
    } else if report.problems == 0 {
        println!("Everything kb needs is here. Try: kb example.com");
        0
    } else {
        println!(
            "{} problem{} to fix before kb will work.",
            report.problems,
            if report.problems == 1 { "" } else { "s" }
        );
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiplexers() {
        assert_eq!(multiplexer(true, false, "xterm-kitty"), Some("tmux"));
        assert_eq!(multiplexer(false, false, "tmux-256color"), Some("tmux"));
        assert_eq!(multiplexer(false, true, "xterm-ghostty"), Some("Zellij"));
        assert_eq!(multiplexer(false, false, "screen-256color"), Some("tmux or screen"));
        assert_eq!(multiplexer(false, false, "xterm-ghostty"), None);
    }

    #[test]
    fn terminal_names() {
        assert_eq!(terminal_name(Some("Apple_Terminal"), "xterm-256color", false).as_deref(), Some("Terminal"));
        assert_eq!(terminal_name(Some("ghostty"), "xterm-ghostty", false).as_deref(), Some("Ghostty"));
        assert_eq!(terminal_name(None, "xterm-ghostty", true).as_deref(), Some("Ghostty"));
        assert_eq!(terminal_name(None, "xterm-256color", true).as_deref(), Some("Rex"));
        assert_eq!(terminal_name(None, "xterm-256color", false), None);
    }

    #[test]
    fn says_why_without_blaming_a_terminal_that_works() {
        assert!(why_no_graphics(None, Some("Terminal")).contains("and Terminal supports neither"));
        assert!(why_no_graphics(None, None).contains("and this terminal supports neither"));
        // Ghostty's name, passed on through something kb didn't recognise.
        assert!(why_no_graphics(None, Some("Ghostty")).contains("and this terminal supports neither"));
        assert!(why_no_graphics(Some("Zellij"), Some("Ghostty")).contains("inside Zellij,"));
        assert_eq!(terminal_list(), "Ghostty, kitty, WezTerm, Rex or Windows Terminal");
        assert_eq!(kitty_terminal_list(), "Ghostty, kitty or Rex");
    }

    #[test]
    fn enter_or_yes_falls_back_to_ascii() {
        assert!(yes("\n") && yes("y\n") && yes("Yes\n") && yes(" Y "));
        assert!(!yes("n\n") && !yes("no\n") && !yes("q\n"));
    }
}
