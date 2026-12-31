//! The ⋮ menu, as Chrome's at the right of its toolbar: a short list that
//! drops from the bar, for what has no button of its own. Grouped as
//! Chrome's is: the page first, then tools for developers, then help and
//! quitting. An item that can't do anything at the moment (closing the
//! only window, DevTools without `--devtools`) isn't shown, so the menu
//! stays short. Zoom is a row of its own, as in Chrome's: − and + step it
//! with the menu left open, to step again, and the percentage between
//! them resets it, as Ctrl+0 does. Terminals often keep Ctrl+= and Ctrl+-
//! for their own font size, so the menu may be the only way to zoom.
//! ASCII mode, the page drawn in characters, is among the tools, after
//! Select element; once on, the same item leaves it. A terminal that can't
//! draw images has no other mode, so there the item isn't shown.
//!
//! A right-click on the page opens another such menu where the mouse is,
//! for what is under it: the page, a link, an image, or a link's image.

use crate::keys::Action;
use crate::term::drawable;
use crate::term::input::{Key, KeyCode};
use crate::ui::{self, Rect};
use serde_json::Value;
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Item {
    /// Find text on the page.
    Find,
    /// Close the window shown, when a page has opened others.
    CloseWindow,
    /// The zoom row: − and + step the zoom, and its percentage resets it.
    Zoom,
    /// The page in characters, or (as "Exit ASCII mode") in pixels again.
    Ascii,
    /// Where kb draws in sixel though the terminal also has kitty graphics
    /// (WezTerm), kitty graphics, or (as "Exit kitty graphics mode") sixel
    /// again.
    Kitty,
    /// Inspect mode: point at an element for its details.
    SelectElement,
    /// The page's HTML, as it is now, in the user's editor.
    ViewSource,
    /// The page's requests, slowest first, and how long it took to load.
    Network,
    /// Chrome's DevTools, when kb was started with `--devtools`.
    Devtools,
    /// The keys, in the help box.
    Shortcuts,
    /// Quit kb, once it has asked.
    Quit,
    // The rest are only in the menu of a right-click.
    /// Put this one of the suggestions in place of the word clicked.
    Suggestion(usize),
    Back,
    Forward,
    Reload,
    /// Copy the text selected.
    CopySelection,
    /// Search the web for the text selected, in a window of its own.
    SearchSelection,
    CopyPage,
    /// The page, in the user's usual browser.
    BrowsePage,
    /// The link, in a window of its own.
    OpenLink,
    BrowseLink,
    CopyLink,
    CopyLinkText,
    LinkMarkdown,
    OpenImage,
    CopyImage,
    ImageMarkdown,
    /// A selector for the element clicked, as inspect mode finds it.
    CopySelector,
    /// The element clicked, as inspect mode describes it.
    InspectHere,
}

impl Item {
    /// The action whose keys are shown beside the item, if it has one.
    pub fn action(self) -> Option<Action> {
        match self {
            Item::Find => Some(Action::Find),
            Item::CloseWindow => Some(Action::CloseWindow),
            Item::SelectElement => Some(Action::Inspect),
            Item::Devtools => Some(Action::Devtools),
            Item::Shortcuts => Some(Action::Help),
            Item::Quit => Some(Action::Quit),
            Item::Back => Some(Action::Back),
            Item::Forward => Some(Action::Forward),
            Item::Reload => Some(Action::Reload),
            Item::CopySelection => Some(Action::Copy),
            // The zoom row shows its buttons where the keys would go.
            Item::Zoom | Item::Ascii | Item::Kitty | Item::ViewSource | Item::Network => None,
            Item::Suggestion(_)
            | Item::SearchSelection
            | Item::CopyPage
            | Item::BrowsePage
            | Item::OpenLink
            | Item::BrowseLink
            | Item::CopyLink
            | Item::CopyLinkText
            | Item::LinkMarkdown
            | Item::OpenImage
            | Item::CopyImage
            | Item::ImageMarkdown
            | Item::CopySelector
            | Item::InspectHere => None,
        }
    }
}

/// What a right-click was on. The text is the page's: it is copied, never
/// drawn, but for the suggestions, which are the spell checker's.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Target {
    /// The page's address.
    pub page: String,
    /// The addresses of the link and the image, empty if there is none.
    pub link: String,
    pub link_text: String,
    pub image: String,
    pub alt: String,
    /// The text selected.
    pub selection: String,
    /// Whether it is in a frame, where inspect mode can't reach.
    pub framed: bool,
    /// Where, in the page's viewport.
    pub at: (f64, f64),
    /// Whether it is somewhere to type.
    pub editable: bool,
    /// The word clicked there, empty if there is none or it isn't to be
    /// checked, and what it may have been meant to be.
    pub word: String,
    pub suggestions: Vec<String>,
    /// The JavaScript context the page's script answers in.
    pub context: u64,
}

impl Target {
    /// From what the page's script reports (`MENU_HOOK`).
    pub fn new(said: &Value, page: &str, at: (f64, f64)) -> Target {
        let text = |name: &str| said[name].as_str().unwrap_or("").to_owned();
        Target {
            page: page.to_owned(),
            link: text("link"),
            link_text: text("linkText"),
            image: text("image"),
            alt: text("alt"),
            selection: text("selection"),
            framed: said["framed"] == true,
            at,
            editable: said["editable"] == true,
            word: text("word"),
            suggestions: Vec::new(),
            context: said["context"].as_u64().unwrap_or(0),
        }
    }

    /// The text selected as words to search for, on one line.
    fn words(&self) -> String {
        let words: Vec<&str> = self.selection.split_whitespace().collect();
        words.join(" ").chars().take(SEARCH_LENGTH).collect()
    }

    /// The text `item` copies, if it is one that copies.
    pub fn copies(&self, item: Item) -> Option<String> {
        match item {
            Item::CopySelection => Some(self.selection.clone()),
            Item::CopyPage => Some(self.page.clone()),
            Item::CopyLink => Some(self.link.clone()),
            Item::CopyLinkText => Some(self.link_text.clone()),
            Item::LinkMarkdown => {
                let text = if self.link_text.is_empty() { &self.link } else { &self.link_text };
                Some(markdown(text, &self.link))
            }
            Item::CopyImage => Some(self.image.clone()),
            Item::ImageMarkdown => Some(format!("!{}", markdown(&self.alt, &self.image))),
            _ => None,
        }
    }

    /// The address `item` opens, if it is one that opens something.
    pub fn opens(&self, item: Item) -> Option<String> {
        match item {
            Item::BrowsePage => Some(self.page.clone()),
            Item::OpenLink | Item::BrowseLink => Some(self.link.clone()),
            Item::OpenImage => Some(self.image.clone()),
            Item::SearchSelection => Some(ui::search_url(&self.words())),
            _ => None,
        }
    }
}

/// The most characters of a selection to search for: a search engine takes
/// no more than a few dozen words, and refuses a very long address.
const SEARCH_LENGTH: usize = 500;

/// `[text](url)`, with what would end either part early escaped.
fn markdown(text: &str, url: &str) -> String {
    let text = text.replace('\\', r"\\").replace('[', r"\[").replace(']', r"\]");
    let url = url.replace(' ', "%20").replace('(', "%28").replace(')', "%29");
    format!("[{text}]({url})")
}

/// Whether kb's menu offers to open an address: a web page, not a
/// `javascript:` or `mailto:` link, nor a program's own scheme.
fn is_web(url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or("");
    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
}

/// What the menu can offer at the moment it opens.
#[derive(Clone, Copy, Debug)]
pub struct Offer {
    /// How many windows are open.
    pub windows: usize,
    /// Whether Chrome's DevTools can be opened.
    pub devtools: bool,
    /// Whether the terminal draws images, so that pages can be drawn in
    /// characters or in pixels: otherwise they stay in characters, and
    /// ASCII mode isn't offered.
    pub images: bool,
    /// Whether the page is in characters now, so that the item leaves it.
    pub in_ascii: bool,
    /// Where the terminal has both kitty graphics and sixel, whether the
    /// page is in kitty graphics now; None where there is no choice.
    pub in_kitty: Option<bool>,
}

/// A line of the menu: an item and what it says, or a rule between groups.
#[derive(Clone, PartialEq, Debug)]
enum Row {
    Item(Item, String),
    Rule,
}

/// A step of the zoom row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Zoom {
    In,
    Out,
    /// As Ctrl+0: back to 100%, or out until a wide page fits.
    Reset,
}

/// What a key or a click did to the menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Stay,
    Close,
    Choose(Item),
    /// Zoom, and leave the menu open.
    Zoom(Zoom),
}

/// The zoom row's buttons, at the right of it: "−", the percentage, "+".
fn zoom_buttons(zoom: f64) -> String {
    format!("−  {:^5}  +", format!("{:.0}%", zoom * 100.0))
}

/// How wide `zoom_buttons` is: the same for every zoom, so the buttons stay
/// put as it changes.
const ZOOM_BUTTONS: usize = 11;

pub struct Menu {
    rows: Vec<Row>,
    /// The row Enter chooses: always an item, never a rule.
    selected: usize,
    /// The cell clicked, for a right-click's menu to open at; the ⋮ menu
    /// hangs from its button.
    at: Option<(u16, u16)>,
}

impl Menu {
    pub fn new(offer: Offer) -> Menu {
        let item = |item, label: &str| Some(Row::Item(item, label.to_owned()));
        let groups = [
            vec![
                item(Item::Find, "Find in page"),
                item(Item::CloseWindow, "Close window").filter(|_| offer.windows > 1),
                item(Item::Zoom, "Zoom"),
            ],
            vec![
                item(Item::SelectElement, "Select element"),
                item(Item::Ascii, if offer.in_ascii { "Exit ASCII mode" } else { "ASCII mode" })
                    .filter(|_| offer.images),
                offer.in_kitty.and_then(|on| {
                    item(Item::Kitty, if on { "Exit kitty graphics mode" } else { "Kitty graphics mode" })
                }),
                item(Item::ViewSource, "View source"),
                item(Item::Network, "Network performance"),
                item(Item::Devtools, "Developer tools").filter(|_| offer.devtools),
            ],
            vec![item(Item::Shortcuts, "Keyboard shortcuts"), item(Item::Quit, "Quit browser")],
        ];
        Menu::of(groups, None)
    }

    /// The menu of a right-click on `target`, at a cell of the pane. With
    /// `browser`, the user's usual browser can be opened from here.
    pub fn context(target: &Target, browser: bool, at: (u16, u16)) -> Menu {
        let item = |shown: bool, item, label: &str| shown.then(|| Row::Item(item, label.to_owned()));
        let (link, image) = (!target.link.is_empty(), !target.image.is_empty());
        let page = !link && !image && !target.editable && target.selection.is_empty();
        let suggestion = |(n, word): (usize, &String)| item(true, Item::Suggestion(n), &drawable(word));
        let groups = [
            target.suggestions.iter().enumerate().map(suggestion).collect(),
            vec![
                item(!target.selection.is_empty(), Item::CopySelection, "Copy"),
                item(!target.words().is_empty(), Item::SearchSelection, "Search the web"),
            ],
            vec![
                item(page, Item::Back, "Back"),
                item(page, Item::Forward, "Forward"),
                item(page, Item::Reload, "Reload"),
            ],
            vec![
                item(page && !target.page.is_empty(), Item::CopyPage, "Copy page address"),
                item(page && browser && is_web(&target.page), Item::BrowsePage, "Open in default browser"),
            ],
            vec![
                item(is_web(&target.link), Item::OpenLink, "Open in new window"),
                item(browser && is_web(&target.link), Item::BrowseLink, "Open in default browser"),
            ],
            vec![
                item(link, Item::CopyLink, "Copy link address"),
                item(link && !target.link_text.is_empty(), Item::CopyLinkText, "Copy link text"),
                item(link, Item::LinkMarkdown, "Copy link as Markdown"),
            ],
            vec![
                item(is_web(&target.image), Item::OpenImage, "Open image in new window"),
                item(image, Item::CopyImage, "Copy image address"),
                // Not a data: address, the whole image in letters.
                item(is_web(&target.image), Item::ImageMarkdown, "Copy image as Markdown"),
            ],
            vec![
                item(!target.framed, Item::CopySelector, "Copy selector"),
                item(page, Item::ViewSource, "View source"),
                item(!target.framed, Item::InspectHere, "Inspect"),
            ],
        ];
        Menu::of(groups, Some(at))
    }

    /// The groups that have items, with rules between them.
    fn of(groups: impl IntoIterator<Item = Vec<Option<Row>>>, at: Option<(u16, u16)>) -> Menu {
        let mut rows = Vec::new();
        for group in groups {
            let mut group = group.into_iter().flatten().peekable();
            if !rows.is_empty() && group.peek().is_some() {
                rows.push(Row::Rule);
            }
            rows.extend(group);
        }
        Menu { rows, selected: 0, at }
    }

    /// The items, in order, without the rules.
    #[cfg(test)]
    fn items(&self) -> Vec<Item> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                Row::Item(item, _) => Some(*item),
                Row::Rule => None,
            })
            .collect()
    }

    fn item(&self, row: usize) -> Option<Item> {
        match self.rows.get(row) {
            Some(Row::Item(item, _)) => Some(*item),
            _ => None,
        }
    }

    /// Move the selection to the next item, or the one before, round from
    /// one end to the other, past the rules.
    fn step(&mut self, forward: bool) {
        let count = self.rows.len();
        for _ in 0..count {
            self.selected = match forward {
                true => (self.selected + 1) % count,
                false => (self.selected + count - 1) % count,
            };
            if self.item(self.selected).is_some() {
                return;
            }
        }
    }

    pub fn key(&mut self, key: &Key) -> Outcome {
        // On the zoom row, across and Enter zoom; up and down still move.
        if self.item(self.selected) == Some(Item::Zoom) {
            match key.code {
                KeyCode::Left | KeyCode::Char('-' | '_') => return Outcome::Zoom(Zoom::Out),
                KeyCode::Right | KeyCode::Char('+' | '=') => return Outcome::Zoom(Zoom::In),
                KeyCode::Enter | KeyCode::Char('0') => return Outcome::Zoom(Zoom::Reset),
                _ => {}
            }
        }
        match key.code {
            KeyCode::Up => self.step(false),
            KeyCode::Down | KeyCode::Tab => self.step(true),
            KeyCode::Enter => return self.item(self.selected).map_or(Outcome::Stay, Outcome::Choose),
            KeyCode::Esc => return Outcome::Close,
            _ => {}
        }
        Outcome::Stay
    }

    /// Show an item as the one Enter chooses, as the mouse moves over it.
    pub fn hover(&mut self, rect: Rect, col: usize, row: usize) -> bool {
        match self.row_at(rect, col, row).filter(|&at| self.item(at).is_some()) {
            Some(at) if at != self.selected => {
                self.selected = at;
                true
            }
            _ => false,
        }
    }

    /// What a click at `col`, `row` of the pane does: an item chooses it, a
    /// rule or the frame does nothing, and anywhere else closes the menu.
    pub fn click(&self, rect: Rect, col: usize, row: usize) -> Outcome {
        match self.row_at(rect, col, row).and_then(|at| self.item(at)) {
            Some(Item::Zoom) => {
                // Where in the buttons, which end a column before the
                // frame: − with the gap after it, the percentage, then
                // + with the gap before it and the column after.
                let buttons = (rect.col + rect.width) as usize - 2 - ZOOM_BUTTONS;
                match col.checked_sub(buttons) {
                    Some(0..=2) => Outcome::Zoom(Zoom::Out),
                    Some(3..=7) => Outcome::Zoom(Zoom::Reset),
                    Some(8..=11) => Outcome::Zoom(Zoom::In),
                    _ => Outcome::Stay,
                }
            }
            Some(item) => Outcome::Choose(item),
            None if inside(rect, col, row) => Outcome::Stay,
            None => Outcome::Close,
        }
    }

    /// Draw the menu in a pane of `cols` by `rows`, below the ⋮ button or
    /// where the page was clicked, each item with its keys (`keys` says them
    /// for an item, if it has some), the zoom row with `zoom`. Returns where
    /// it is.
    pub fn render(
        &self,
        out: &mut Vec<u8>,
        (cols, rows): (u16, u16),
        zoom: f64,
        keys: impl Fn(Item) -> String,
    ) -> Rect {
        let lines: Vec<Option<(&str, String)>> = self
            .rows
            .iter()
            .map(|row| match row {
                Row::Item(Item::Zoom, label) => Some((label.as_str(), zoom_buttons(zoom))),
                Row::Item(item, label) => Some((label.as_str(), keys(*item))),
                Row::Rule => None,
            })
            .collect();
        let inner = lines
            .iter()
            .flatten()
            .map(|(label, keys)| label.chars().count() + 3 + keys.chars().count())
            .max()
            .unwrap_or(0);
        let width = (inner as u16 + 4).min(cols);
        // Its right edge under ⋮, as Chrome's menu hangs from its button.
        let right = cols.saturating_sub(width) + 1;
        let height = lines.len() as u16 + 2;
        let (col, row) = match self.at {
            None => (right, 2),
            // Down and right from the mouse; moved left where the pane ends,
            // and up from the mouse where there is no room below it. Never
            // over the bar.
            Some((col, row)) if row + height <= rows + 1 => (col.min(right), row.max(2)),
            Some((col, row)) => (col.min(right), (row + 1).saturating_sub(height).max(2)),
        };
        let text_width = width.saturating_sub(4) as usize;
        let colors = ui::palette();
        let style = colors.box_style.as_str();
        let rule = "─".repeat(width.saturating_sub(2) as usize);
        let mut s = format!("\x1b[{row};{col}H{style}╭{rule}╮");
        for (n, line) in lines.iter().enumerate() {
            let at = row + 1 + n as u16;
            let Some((label, keys)) = line else {
                let _ = write!(s, "\x1b[{at};{col}H{style}├{rule}┤");
                continue;
            };
            let pad = text_width.saturating_sub(label.chars().count() + keys.chars().count());
            let text: String = format!("{label}{:pad$}{keys}", "").chars().take(text_width).collect();
            let _ = write!(s, "\x1b[{at};{col}H{style}│");
            match n == self.selected {
                true => {
                    let _ = write!(s, "{} {text} {style}", colors.box_accent);
                }
                false => {
                    let _ = write!(s, " {text} ");
                }
            }
            s.push('│');
        }
        let _ = write!(s, "\x1b[{};{col}H{style}╰{rule}╯\x1b[0m\x1b[?25l", row + 1 + lines.len() as u16);
        out.extend_from_slice(s.as_bytes());
        Rect { col, row, width, height }
    }

    /// The row at a cell of the pane, if one is there: the lines between
    /// the box's top and bottom edges.
    fn row_at(&self, rect: Rect, col: usize, row: usize) -> Option<usize> {
        let first = rect.row as usize + 1;
        (inside(rect, col, row) && row >= first).then(|| row - first).filter(|at| *at < self.rows.len())
    }
}

fn inside(rect: Rect, col: usize, row: usize) -> bool {
    (rect.col as usize..(rect.col + rect.width) as usize).contains(&col)
        && (rect.row as usize..(rect.row + rect.height) as usize).contains(&row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(menu: &mut Menu, code: KeyCode) -> Outcome {
        menu.key(&Key { code, ctrl: false, alt: false, shift: false, cmd: false })
    }

    const PLAIN: Offer = Offer { windows: 1, devtools: false, images: true, in_ascii: false, in_kitty: None };

    #[test]
    fn it_offers_only_what_can_be_done_now() {
        assert_eq!(
            Menu::new(PLAIN).items(),
            [
                Item::Find,
                Item::Zoom,
                Item::SelectElement,
                Item::Ascii,
                Item::ViewSource,
                Item::Network,
                Item::Shortcuts,
                Item::Quit
            ]
        );
        let all = Menu::new(Offer { windows: 2, devtools: true, images: true, in_ascii: false, in_kitty: None });
        assert_eq!(
            all.items(),
            [
                Item::Find,
                Item::CloseWindow,
                Item::Zoom,
                Item::SelectElement,
                Item::Ascii,
                Item::ViewSource,
                Item::Network,
                Item::Devtools,
                Item::Shortcuts,
                Item::Quit
            ]
        );
        // Three groups, two rules between them, none at either end.
        assert_eq!(all.rows.iter().filter(|row| **row == Row::Rule).count(), 2);
        assert!(all.rows.first() != Some(&Row::Rule) && all.rows.last() != Some(&Row::Rule));
    }

    #[test]
    fn keys_move_past_the_rules_and_choose() {
        let mut menu = Menu::new(PLAIN);
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Choose(Item::Find));
        // Down twice from Find: the zoom row, then across the rule to
        // Select element.
        press(&mut menu, KeyCode::Down);
        assert_eq!(press(&mut menu, KeyCode::Down), Outcome::Stay);
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Choose(Item::SelectElement));
        // Up three times: the zoom row, Find, then round to Quit.
        for _ in 0..3 {
            press(&mut menu, KeyCode::Up);
        }
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Choose(Item::Quit));
        // And Down from Quit goes round to Find.
        press(&mut menu, KeyCode::Down);
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Choose(Item::Find));
        assert_eq!(press(&mut menu, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn on_the_zoom_row_across_zooms_and_enter_resets() {
        let mut menu = Menu::new(PLAIN);
        press(&mut menu, KeyCode::Down);
        assert_eq!(press(&mut menu, KeyCode::Right), Outcome::Zoom(Zoom::In));
        assert_eq!(press(&mut menu, KeyCode::Char('+')), Outcome::Zoom(Zoom::In));
        assert_eq!(press(&mut menu, KeyCode::Char('=')), Outcome::Zoom(Zoom::In));
        assert_eq!(press(&mut menu, KeyCode::Left), Outcome::Zoom(Zoom::Out));
        assert_eq!(press(&mut menu, KeyCode::Char('-')), Outcome::Zoom(Zoom::Out));
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Zoom(Zoom::Reset));
        // Up and down still move off it.
        press(&mut menu, KeyCode::Up);
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Choose(Item::Find));
        // Elsewhere across does nothing.
        assert_eq!(press(&mut menu, KeyCode::Right), Outcome::Stay);
    }

    /// The text drawn on `row` of the pane, escapes dropped, from where
    /// the cursor moves to that row to where it moves on.
    fn text_on(drawn: &str, row: u16) -> String {
        let start = drawn.find(&format!("\x1b[{row};")).unwrap();
        let line = &drawn[start..];
        let line = &line[..line[1..].find(&format!("\x1b[{};", row + 1)).map_or(line.len(), |end| end + 1)];
        let mut text = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match c {
                // A CSI escape, up to its final letter.
                '\x1b' => while chars.next().is_some_and(|c| !c.is_ascii_alphabetic()) {},
                c => text.push(c),
            }
        }
        text
    }

    #[test]
    fn it_hangs_below_the_buttons_and_clicks_choose() {
        let mut out = Vec::new();
        let menu = Menu::new(PLAIN);
        let keys = |item| if item == Item::SelectElement { "Ctrl+Shift+C".to_owned() } else { String::new() };
        let rect = menu.render(&mut out, (80, 24), 1.1, keys);
        // Eight items and two rules between edges, right-aligned to the
        // pane's edge, below the bar.
        assert_eq!((rect.col + rect.width - 1, rect.row, rect.height), (80, 2, 12));
        let drawn = String::from_utf8(out).unwrap();
        assert!(drawn.contains("Select element") && drawn.contains("Ctrl+Shift+C"), "{drawn:?}");
        assert_eq!(drawn.matches('├').count(), 2, "{drawn:?}");
        let col = rect.col as usize + 2;
        // Row 2 is the top edge, then Find, Zoom, the rule, Select element...
        assert_eq!(menu.click(rect, col, 2), Outcome::Stay);
        assert_eq!(menu.click(rect, col, 3), Outcome::Choose(Item::Find));
        assert_eq!(menu.click(rect, col, 5), Outcome::Stay);
        assert_eq!(menu.click(rect, col, 6), Outcome::Choose(Item::SelectElement));
        assert_eq!(menu.click(rect, col, 7), Outcome::Choose(Item::Ascii));
        assert_eq!(menu.click(rect, col, 9), Outcome::Choose(Item::Network));
        assert_eq!(menu.click(rect, col, 11), Outcome::Choose(Item::Shortcuts));
        assert_eq!(menu.click(rect, col, 12), Outcome::Choose(Item::Quit));
        assert_eq!(menu.click(rect, col, 13), Outcome::Stay);
        assert_eq!(menu.click(rect, col, 14), Outcome::Close);
        assert_eq!(menu.click(rect, 1, 3), Outcome::Close);
        let mut menu = menu;
        assert!(menu.hover(rect, col, 8));
        assert!(!menu.hover(rect, col, 8));
        // A rule can't be selected.
        assert!(!menu.hover(rect, col, 5));
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Choose(Item::ViewSource));
    }

    #[test]
    fn the_zoom_buttons_are_hit_where_they_are_drawn() {
        let mut out = Vec::new();
        let menu = Menu::new(PLAIN);
        let rect = menu.render(&mut out, (80, 24), 1.25, |_| String::new());
        let drawn = String::from_utf8(out).unwrap();
        let row = 4;
        let line = text_on(&drawn, row);
        assert!(line.contains("−  125%   +"), "{line:?}");
        // The columns of the pane the zoom row's characters are in.
        let column = |what: &str| rect.col as usize + line[..line.find(what).unwrap()].chars().count();
        assert_eq!(menu.click(rect, column("−"), row as usize), Outcome::Zoom(Zoom::Out));
        assert_eq!(menu.click(rect, column("125%"), row as usize), Outcome::Zoom(Zoom::Reset));
        assert_eq!(menu.click(rect, column("%"), row as usize), Outcome::Zoom(Zoom::Reset));
        assert_eq!(menu.click(rect, column("+"), row as usize), Outcome::Zoom(Zoom::In));
        // The word Zoom isn't a button.
        assert_eq!(menu.click(rect, column("Zoom"), row as usize), Outcome::Stay);
        // The buttons are as wide at any zoom, so they don't move.
        for zoom in [0.25, 1.0, 1.1, 3.0] {
            assert_eq!(zoom_buttons(zoom).chars().count(), ZOOM_BUTTONS, "{zoom}");
        }
    }

    #[test]
    fn ascii_mode_is_after_select_element() {
        let mut menu = Menu::new(PLAIN);
        // Find, Zoom, then the tools: Select element, ASCII mode.
        for _ in 0..3 {
            press(&mut menu, KeyCode::Down);
        }
        assert_eq!(press(&mut menu, KeyCode::Enter), Outcome::Choose(Item::Ascii));
    }

    #[test]
    fn the_same_item_leaves_ascii_mode_and_without_images_there_is_none() {
        let rows = |offer: Offer| Menu::new(offer).rows;
        let enter = Row::Item(Item::Ascii, "ASCII mode".to_owned());
        let exit = Row::Item(Item::Ascii, "Exit ASCII mode".to_owned());
        assert!(rows(PLAIN).contains(&enter) && !rows(PLAIN).contains(&exit));
        let leaving = rows(Offer { in_ascii: true, ..PLAIN });
        assert!(leaving.contains(&exit) && !leaving.contains(&enter));
        assert!(!Menu::new(Offer { images: false, in_ascii: true, ..PLAIN }).items().contains(&Item::Ascii));
    }

    #[test]
    fn kitty_graphics_mode_only_where_there_is_a_choice_and_after_ascii_mode() {
        let rows = |offer: Offer| Menu::new(offer).rows;
        assert!(!Menu::new(PLAIN).items().contains(&Item::Kitty));
        let sixel = rows(Offer { in_kitty: Some(false), ..PLAIN });
        let at = sixel.iter().position(|row| matches!(row, Row::Item(Item::Kitty, _))).expect("offered");
        assert_eq!(sixel[at], Row::Item(Item::Kitty, "Kitty graphics mode".to_owned()));
        assert!(matches!(sixel[at - 1], Row::Item(Item::Ascii, _)));
        let kitty = rows(Offer { in_kitty: Some(true), ..PLAIN });
        assert!(kitty.contains(&Row::Item(Item::Kitty, "Exit kitty graphics mode".to_owned())));
    }

    fn on(link: &str, image: &str) -> Target {
        Target {
            page: "https://a.test/".to_owned(),
            link: link.to_owned(),
            link_text: if link.is_empty() { "" } else { "Read [more]" }.to_owned(),
            image: image.to_owned(),
            alt: "A cat".to_owned(),
            ..Target::default()
        }
    }

    #[test]
    fn a_right_click_offers_what_suits_the_target() {
        let items = |target: &Target| Menu::context(target, true, (5, 5)).items();
        let page = [
            Item::Back,
            Item::Forward,
            Item::Reload,
            Item::CopyPage,
            Item::BrowsePage,
            Item::CopySelector,
            Item::ViewSource,
            Item::InspectHere,
        ];
        assert_eq!(items(&on("", "")), page);
        let link = [Item::OpenLink, Item::BrowseLink, Item::CopyLink, Item::CopyLinkText, Item::LinkMarkdown];
        let image = [Item::OpenImage, Item::CopyImage, Item::ImageMarkdown];
        let element = [Item::CopySelector, Item::InspectHere];
        assert_eq!(items(&on("https://b.test/", "")), [&link[..], &element].concat());
        assert_eq!(items(&on("", "https://b.test/i.png")), [&image[..], &element].concat());
        // A link's image has both.
        assert_eq!(items(&on("https://b.test/", "https://b.test/i.png")), [&link[..], &image, &element].concat());
        let selected = Target { selection: "some text".to_owned(), ..on("", "") };
        assert_eq!(items(&selected), [&[Item::CopySelection, Item::SearchSelection][..], &element].concat());
        // Inspect mode can't reach into a frame.
        let framed = Target { framed: true, ..on("", "https://b.test/i.png") };
        assert_eq!(items(&framed), image);
        // No rule at either end, nor two together, whichever groups are empty.
        for target in [on("", ""), on("mailto:a@b.test", "data:image/png;base64,AA"), selected, framed] {
            let rows = Menu::context(&target, false, (5, 5)).rows;
            assert!(rows.first() != Some(&Row::Rule) && rows.last() != Some(&Row::Rule), "{rows:?}");
            assert!(!rows.windows(2).any(|two| two == [Row::Rule, Row::Rule]), "{rows:?}");
        }
    }

    #[test]
    fn only_web_addresses_can_be_opened() {
        for link in ["javascript:alert(1)", "mailto:a@b.test", "file:///etc/hosts", "vscode://x", "data:text/html,x"] {
            let items = Menu::context(&on(link, link), true, (5, 5)).items();
            for item in [Item::OpenLink, Item::BrowseLink, Item::OpenImage, Item::ImageMarkdown] {
                assert!(!items.contains(&item), "{link}: {item:?}");
            }
            assert!(items.contains(&Item::CopyLink) && items.contains(&Item::CopyImage));
        }
        // Over ssh the browser would open on the other computer.
        let items = Menu::context(&on("https://b.test/", ""), false, (5, 5)).items();
        assert!(items.contains(&Item::OpenLink) && !items.contains(&Item::BrowseLink));
    }

    #[test]
    fn what_items_copy() {
        let target = on("https://b.test/a_(b)", "https://b.test/a cat.png");
        assert_eq!(target.copies(Item::CopyLink).unwrap(), "https://b.test/a_(b)");
        assert_eq!(target.copies(Item::LinkMarkdown).unwrap(), r"[Read \[more\]](https://b.test/a_%28b%29)");
        assert_eq!(target.copies(Item::ImageMarkdown).unwrap(), "![A cat](https://b.test/a%20cat.png)");
        let bare = Target { link_text: String::new(), ..on("https://b.test/", "") };
        assert_eq!(bare.copies(Item::LinkMarkdown).unwrap(), "[https://b.test/](https://b.test/)");
        assert_eq!(target.copies(Item::InspectHere), None);
    }

    #[test]
    fn a_text_field_offers_suggestions_and_not_the_pages_items() {
        let field = Target { editable: true, ..on("", "") };
        let element = [Item::CopySelector, Item::InspectHere];
        assert_eq!(Menu::context(&field, true, (5, 5)).items(), element);
        let misspelled = Target { suggestions: vec!["receive".to_owned(), "re\x1blieve".to_owned()], ..field };
        let menu = Menu::context(&misspelled, true, (5, 5));
        assert_eq!(menu.items(), [&[Item::Suggestion(0), Item::Suggestion(1)][..], &element].concat());
        assert_eq!(menu.rows[1], Row::Item(Item::Suggestion(1), "relieve".to_owned()));
    }

    #[test]
    fn selected_text_is_searched_for_on_one_line() {
        let search = |text: &str| {
            let target = Target { selection: text.to_owned(), ..Target::default() };
            target.opens(Item::SearchSelection).unwrap()
        };
        assert_eq!(search(" error[E0499]:\n  a & b "), "https://www.google.com/search?q=error%5BE0499%5D%3A+a+%26+b");
        // Text that looks like an address is still searched for.
        assert_eq!(search("example.com"), "https://www.google.com/search?q=example.com");
        assert_eq!(search(&"x".repeat(9000)).len(), "https://www.google.com/search?q=".len() + SEARCH_LENGTH);
        // Blank text can be copied, but there is nothing to search for.
        let blank = Target { selection: "\n ".to_owned(), ..Target::default() };
        let items = Menu::context(&blank, true, (5, 5)).items();
        assert!(items.contains(&Item::CopySelection) && !items.contains(&Item::SearchSelection));
    }

    #[test]
    fn a_right_click_menu_stays_in_the_pane() {
        let place = |at, pane| {
            let menu = Menu::context(&on("", ""), true, at);
            let rect = menu.render(&mut Vec::new(), pane, 1.0, |_| String::new());
            (rect.col, rect.row, rect.width, rect.height)
        };
        let (col, row, width, height) = place((10, 5), (80, 24));
        assert_eq!((col, row, height), (10, 5, 12));
        // At the right edge it ends there; with no room below the mouse it
        // goes up from it.
        assert_eq!(place((79, 5), (80, 24)), (80 - width + 1, 5, width, 12));
        assert_eq!(place((10, 13), (80, 24)).1, 13);
        assert_eq!(place((10, 14), (80, 24)).1, 3);
        assert_eq!(place((10, 24), (80, 24)).1, 13);
        // In a pane with no room for it, it starts below the bar.
        assert_eq!(place((10, 8), (80, 9)).1, 2);
    }
}
