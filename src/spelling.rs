//! Suggestions for a misspelled word, for the menu of a right-click on it.
//!
//! The browser underlines misspelled words, but works out its suggestions
//! in its own menu, which a headless one doesn't have, and DevTools doesn't
//! give them. So on macOS kb asks the system's spell checker, through
//! `osascript`, which every Mac has; the word doesn't leave the computer.
//! Its idea of a mistake isn't always the browser's. Elsewhere kb has no
//! checker to ask, and offers none.

/// The most suggestions offered, as in Chrome's menu.
#[cfg(any(target_os = "macos", test))]
const MOST: usize = 5;

/// Whether there is a spell checker to ask.
pub const AVAILABLE: bool = cfg!(target_os = "macos");

/// Prints the suggestions for its argument, one a line: what the system
/// would correct it to, then its guesses. The correction is asked for too
/// because the checker lets some words pass that the system corrects as
/// they are typed (teh). A word that is neither has none, though the
/// checker would guess at words like it.
#[cfg(target_os = "macos")]
const SCRIPT: &str = "ObjC.import('AppKit');
function run([word]) {
  const checker = $.NSSpellChecker.sharedSpellChecker, text = $(word), all = $.NSMakeRange(0, text.length);
  const wrong = checker.checkSpellingOfStringStartingAt(text, 0).length > 0;
  const fix = checker.correctionForWordRangeInStringLanguageInSpellDocumentWithTag(all, text, checker.language, 0);
  if (!wrong && fix.isNil()) return '';
  const guesses = checker.guessesForWordRangeInStringLanguageInSpellDocumentWithTag(all, text, checker.language, 0);
  return [fix.isNil() ? '' : ObjC.unwrap(fix), ...(ObjC.deepUnwrap(guesses) || [])].join('\\n');
}";

/// What `word` may have been meant to be, likeliest first; none if it is
/// spelled right, or the checker doesn't answer within a second. It takes a
/// tenth of a second or more, so not on the app thread.
#[cfg(target_os = "macos")]
pub fn suggestions(word: &str) -> Vec<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let child = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", SCRIPT, word])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return Vec::new() };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(1) => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
        }
    }
    let mut said = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut said);
    }
    listed(&said, word)
}

#[cfg(not(target_os = "macos"))]
pub fn suggestions(_word: &str) -> Vec<String> {
    Vec::new()
}

/// The suggestions in what the script printed: each once, not the word
/// itself, and no more than fit a menu.
#[cfg(any(target_os = "macos", test))]
fn listed(said: &str, word: &str) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for line in said.lines().map(str::trim) {
        if !line.is_empty() && line != word && !list.iter().any(|had| had == line) {
            list.push(line.to_owned());
        }
    }
    list.truncate(MOST);
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_are_listed_once_and_few() {
        assert_eq!(listed("receive\nreceive\nrelieve\n", "recieve"), ["receive", "relieve"]);
        assert_eq!(listed("\nthe\nteh\nten\n", "teh"), ["the", "ten"]);
        assert_eq!(listed("a\nb\nc\nd\ne\nf\n", "x").len(), MOST);
        assert!(listed("\n", "fine").is_empty());
    }

    /// Asks the Mac's own checker, whose dictionaries are the user's, so it
    /// is run only by hand: `cargo test -- --ignored spell`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn the_system_spell_checker_answers() {
        assert_eq!(suggestions("recieve").first().map(String::as_str), Some("receive"));
        assert_eq!(suggestions("teh").first().map(String::as_str), Some("the"));
        assert!(suggestions("hello").is_empty());
    }
}
