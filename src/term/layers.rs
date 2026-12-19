//! Frames through the pty that send only what the terminal doesn't have.
//!
//! Over ssh the terminal can't read kb's files, so every pixel it shows
//! crosses the link. When the page scrolls, most of a new frame is the old
//! one moved up or down, and the terminal already holds those pixels. So the
//! screen is a stack of images: the last whole frame at the bottom, and
//! above it strips of what changed since. A placement can show any rectangle
//! of an image at any pixel, so to scroll, the placements are moved up or
//! down and cut to what is still on the page; then what the move didn't
//! account for, the newly exposed rows and whatever didn't move with the
//! page (a sticky header), goes on top as raw pixels, zlib-compressed. When
//! the page doesn't move (a typed letter) only that goes.
//!
//! Part of a page can scroll while the rest stays put (a fixed sidebar, a
//! scrolling box), so the frame is cut into columns a cell wide, each finds
//! how far it moved, and neighbours that moved alike are moved together.
//!
//! Images that scroll off are kept for a while, with their pixels here:
//! scrolled back, the page shows them again, and rows found in one are
//! placed from it instead of sent. Placements that leave the page or are
//! hidden are deleted, and images that haven't shown for longest beyond a
//! couple of pages' worth. When too much is new for strips to pay, or
//! placements pile up, the whole frame goes again as Chrome sent it. The
//! screen always ends exactly at Chrome's frame: whatever isn't known to be
//! on screen already, pixel for pixel, is sent.
//!
//! Images are placed at their own size, not scaled to cells, so this relies
//! on `cell` being the terminal's cell to the pixel (`KB_TRANSFER=png` if not).

use super::graphics::{crop, cut, decode_png, fits, png_size, transmit, write_frame, Pixels};
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::PathBuf;

/// Ids from here up are these images, clear of the page, the cursor and
/// queries.
const FIRST_ID: u32 = 1000;
/// How many image ids, and placement ids, are used before starting again.
const IDS: u32 = 1_000_000;
/// Images are stacked from here up, each above the last. Below
/// -1,073,741,824 an image is drawn under text and cell backgrounds, as the
/// page is (see graphics::PAGE_Z).
const BOTTOM_Z: i64 = -2_000_000_000;
/// More placements than this and the whole frame goes again.
const MAX_PLACEMENTS: usize = 96;
/// Changed rows this close together go in one strip: a strip's own cost
/// (headers, an escape) is worth about this many unchanged rows.
const GAP: u32 = 16;
/// Fewer than one in this many rows of columns changed, and nothing is
/// taken to have moved.
const STILL: usize = 32;
/// One column in this many votes on how far things moved.
const SAMPLE: usize = 4;
/// Images that no longer show are kept, up to this many pages' worth, to
/// be placed again when the page scrolls back to them.
const RETAIN: u64 = 2;
/// A file sent this many draws ago and still there, the terminal never
/// read: it is removed.
const FILE_DRAWS: u64 = 64;
/// Rows of a held image are placed again only this many at a time or
/// more; fewer cost about as much to place as to send.
const MIN_RUN: u32 = 32;

/// A rectangle, in pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Rect {
    fn contains(&self, other: &Rect) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && other.x + other.width <= self.x + self.width
            && other.y + other.height <= self.y + self.height
    }
}

/// Part of an image shown on the page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Placement {
    image: u32,
    id: u32,
    z: i64,
    /// What of the image shows.
    from: Rect,
    /// Where on the page, the same size.
    x: u32,
    y: u32,
}

impl Placement {
    fn on_page(&self) -> Rect {
        Rect { x: self.x, y: self.y, width: self.from.width, height: self.from.height }
    }

    /// What of this shows in `region` of the next frame, where what was at
    /// row `y + shift` is now at row `y`, on a page `height` pixels tall.
    fn moved(&self, region: &Region, height: u32) -> Option<Placement> {
        let (shift, page) = (region.shift, self.on_page());
        let left = page.x.max(region.x.start);
        let right = (page.x + page.width).min(region.x.end);
        // Rows of the region's own, before and after: what moves into it
        // from a band that stayed (a sticky header) isn't shown again.
        let top = (page.y as i64).max(shift).max(0).max(region.y.start as i64 + shift).max(region.y.start as i64);
        let bottom = ((page.y + page.height) as i64)
            .min(shift + height as i64)
            .min(height as i64)
            .min(region.y.end as i64 + shift)
            .min(region.y.end as i64);
        if left >= right || top >= bottom {
            return None;
        }
        let (top, bottom) = (top as u32, bottom as u32);
        Some(Placement {
            from: Rect {
                x: self.from.x + left - page.x,
                y: self.from.y + top - page.y,
                width: right - left,
                height: bottom - top,
            },
            x: left,
            y: (top as i64 - shift) as u32,
            ..*self
        })
    }
}

/// Columns `x` and rows `y` of the page, which moved up by `shift` pixels
/// (down if negative): row `y` of the new frame is row `y + shift` of the
/// old.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Region {
    x: std::ops::Range<u32>,
    y: std::ops::Range<u32>,
    shift: i64,
}

impl Region {
    /// All rows of columns `x`, on a page `height` pixels tall.
    fn columns(x: std::ops::Range<u32>, shift: i64, height: u32) -> Region {
        Region { x, y: 0..height, shift }
    }
}

/// What `Layers::draw` sent.
#[derive(PartialEq, Eq, Debug)]
pub enum Sent {
    /// The whole frame, as Chrome sent it.
    Whole(Why),
    /// The placements moved by the largest `shift` of any part of the page,
    /// and this many strips laid over them.
    Strips { shift: i64, strips: usize },
}

/// Why the whole frame was sent.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum Why {
    /// Nothing this drew is on the screen.
    First,
    /// Half the page or more changed.
    Changed,
    /// Strips would have left too many placements.
    Placements,
}

/// The frame on screen and a hash of each cell-wide column of each of its
/// rows, column by column.
struct Shown {
    pixels: Pixels,
    hashes: Vec<u64>,
    /// Where what shows isn't known, having been uncovered by `predict`:
    /// it differs from any frame, and `pixels` there are blank.
    unknown: Vec<Rect>,
}

#[derive(Default)]
pub struct Layers {
    shown: Option<Shown>,
    /// Bottom to top.
    placements: Vec<Placement>,
    next_image: u32,
    next_placement: u32,
    next_z: i64,
    /// A frame's worth of memory to decode the next frame into.
    spare: Vec<u8>,
    /// The images the terminal holds, oldest first, with their pixels.
    held: Vec<Held>,
    /// Draws so far, to know which held image showed least recently.
    clock: u64,
    /// Whether the terminal reads pixels from files: then whole frames and
    /// strips go by file, and only their names cross the pty.
    files: bool,
    /// The files sent, oldest first, with the draw each went in.
    files_sent: VecDeque<(u64, PathBuf)>,
    /// Draws so far, whole or not, to age the files by.
    draws: u64,
    /// The most bytes a draw should send through the pty, when the link is
    /// slow (see `link::Link::budget`): past it, pixels are softened.
    budget: Option<usize>,
    /// Where the last frame was drawn, for `sharpen`.
    page: Option<Page>,
    /// How the page last moved: which parts scrolled and which stayed (a
    /// sticky header), for `predict`.
    moving: Option<Vec<Region>>,
}

/// An image the terminal holds, placed or not, and what is in it. Once a
/// strip has scrolled off the page it is kept for a while: scrolled back,
/// the page shows it again, and it can be placed instead of sent.
struct Held {
    id: u32,
    /// The page column of its left edge (pages move only up and down).
    x: u32,
    pixels: Pixels,
    /// The draw it last showed in.
    used: u64,
    /// Sent softened, to fit a slow link: its pixels are what the terminal
    /// shows, not the page's, and `sharpen` sends the page's in its place.
    soft: bool,
    /// Where each row that occurs once in it is, by a hash of its columns
    /// `.0` to `.0 + .1`: made when first looked in, kept for next time.
    rows: Vec<(u32, u32, Rows)>,
}

/// Rows by their hash, `None` for one that occurs more than once.
type Rows = HashMap<u64, Option<u32>, BuildHasherDefault<Identity>>;

impl Layers {
    /// The terminal reported an error for image `id`. If it is one of
    /// these, it was most likely dropped, and the screen is in no known
    /// state: this forgets it all and returns true, and the caller should
    /// clear the screen of images and draw the frame again.
    pub fn lost(&mut self, id: u32) -> bool {
        let ours = self.held.iter().any(|held| held.id == id);
        if ours {
            self.forget();
        }
        ours
    }

    /// Send by file from now on, if `files`, or through the pty.
    pub fn by_file(&mut self, files: bool) {
        self.files = files;
    }

    /// Keep what a draw sends through the pty to about `budget` bytes, by
    /// softening its pixels; None sends them as they are.
    pub fn set_budget(&mut self, budget: Option<usize>) {
        self.budget = budget;
    }

    /// Whether some of what shows was sent softened.
    pub fn soft(&self) -> bool {
        self.page.is_some_and(|page| {
            let width = self.shown.as_ref().map_or(0, |shown| shown.pixels.width);
            soft_rows(&self.placements, &self.held, width, page).contains(&true)
        })
    }

    /// Send the page's own pixels over what shows softened, up to about
    /// `max_area` pixels of it, top first, in bands as wide as the page.
    /// Returns how many strips went, or None if nothing showed softened.
    pub fn sharpen(&mut self, out: &mut Vec<u8>, max_area: u64) -> Option<usize> {
        let page = self.page?;
        if self.shown.as_ref().is_some_and(|shown| !shown.unknown.is_empty()) {
            return None;
        }
        let shown = self.shown.take()?;
        let rows = soft_rows(&self.placements, &self.held, shown.pixels.width, page);
        let Some(first) = rows.iter().position(|&soft| soft) else {
            self.shown = Some(shown);
            return None;
        };
        // From the first soft row, as many rows as `max_area` allows, but
        // never less than one row of cells, nor half the page or more,
        // which strips don't send (see `patch`).
        let half = (shown.pixels.height / 2).saturating_sub(page.cell.1) as u64;
        let tall = (max_area / shown.pixels.width.max(1) as u64).min(half).max(page.cell.1 as u64) as u32;
        let first = first as u32 * page.cell.1;
        let last = (first + tall).min(shown.pixels.height);
        let mut strips = Vec::new();
        let mut y = first;
        while y < last {
            let row = (y / page.cell.1) as usize;
            let bottom = ((row as u32 + 1) * page.cell.1).min(last);
            if rows[row] {
                match strips.last_mut() {
                    Some(Rect { y: top, height, .. }) if *top + *height == y => *height = bottom - *top,
                    _ => strips.push(Rect { x: 0, y, width: shown.pixels.width, height: bottom - y }),
                }
            }
            y = bottom;
        }
        let regions = [Region::columns(0..shown.pixels.width, 0, shown.pixels.height)];
        let budget = self.budget.take();
        let sent = match self.patch(out, &shown.pixels, &regions, &strips, None, page) {
            Ok(sent) => Some(sent),
            // Too many placements to lay strips over: on a fast link the
            // frame goes again whole; on a slow one, that would hold up
            // everything behind it, so what shows stays soft for now.
            Err(_) if budget.is_none() => {
                let data = compress(&shown.pixels.data);
                let pixels = Pixels { data: shown.pixels.data.clone(), ..shown.pixels };
                self.whole_raw(out, pixels, &data, false, page);
                Some(1)
            }
            Err(_) => None,
        };
        self.budget = budget;
        self.shown = Some(shown);
        sent
    }

    /// Move what shows by `shift` pixels (up if positive), as the page last
    /// moved: the parts that scrolled then scroll, what stayed stays. Only
    /// placements change, so it costs a few bytes; what comes into view is
    /// left blank, and the next frame fills it in, and puts right any part
    /// that didn't move so. Returns whether anything moved: not if nothing
    /// has been seen to scroll yet. Whether the page will move at all (it
    /// may be at its end) is the caller's to judge.
    pub fn predict(&mut self, out: &mut Vec<u8>, shift: i64) -> bool {
        let (Some(page), Some(template)) = (self.page, self.moving.as_ref()) else { return false };
        if shift == 0 {
            return false;
        }
        let regions: Vec<Region> =
            template.iter().map(|r| Region { shift: if r.shift == 0 { 0 } else { shift }, ..r.clone() }).collect();
        let Some(old) = self.shown.take() else { return false };
        if self.patch(out, &old.pixels, &regions, &[], None, page).is_err() {
            self.shown = Some(old);
            return false;
        }
        // What the screen shows now: the old frame moved, and blanks. It is
        // moved where it lies, pixels and hashes alike, rather than copied
        // and hashed again: a glide does this up to every 8 ms, on frames
        // of tens of megabytes.
        let Shown { mut pixels, mut hashes, unknown: old_unknown } = old;
        let bytes = if pixels.alpha { 4 } else { 3 };
        let height = pixels.height;
        let stride = pixels.width as usize * bytes;
        let column = page.cell.0.max(1);
        let mut unknown: Vec<Rect> = Vec::new();
        for region in &regions {
            let (left, right) = (region.x.start as usize * bytes, region.x.end as usize * bytes);
            let columns = (region.x.start / column) as usize..region.x.end.div_ceil(column) as usize;
            // Moving up, each row comes from one below, not yet moved;
            // down, from one above: so the rows go in that order.
            let rows: Box<dyn Iterator<Item = u32>> = match region.shift > 0 {
                true => Box::new(region.y.clone()),
                false => Box::new(region.y.clone().rev()),
            };
            for y in rows {
                let from = y as i64 + region.shift;
                // A row comes from the part of the page it moves with: what
                // comes into view below a sticky header is new, not the
                // header.
                let known = (region.y.start as i64..region.y.end as i64).contains(&from)
                    && !old_unknown.iter().any(|r| {
                        (r.y..r.y + r.height).contains(&(from as u32))
                            && r.x < region.x.end
                            && region.x.start < r.x + r.width
                    });
                let at = y as usize * stride;
                if known {
                    let from = from as usize;
                    if from != y as usize {
                        pixels.data.copy_within(from * stride + left..from * stride + right, at + left);
                        for c in columns.clone() {
                            hashes[c * height as usize + y as usize] = hashes[c * height as usize + from];
                        }
                    }
                    continue;
                }
                pixels.data[at + left..at + right].fill(0);
                // Unknown cells match nothing, so nothing is taken to have
                // moved from them.
                for c in columns.clone() {
                    hashes[c * height as usize + y as usize] = mix(self.clock ^ 0x5eed, (c as u64) << 32 | y as u64);
                }
                match unknown.last_mut() {
                    Some(r) if r.x == region.x.start && r.y == y + 1 && r.width == region.x.end - r.x => {
                        r.y = y;
                        r.height += 1
                    }
                    Some(r) if r.x == region.x.start && r.y + r.height == y && r.width == region.x.end - r.x => {
                        r.height += 1
                    }
                    _ => unknown.push(Rect { x: region.x.start, y, width: region.x.end - region.x.start, height: 1 }),
                }
            }
        }
        self.shown = Some(Shown { pixels, hashes, unknown });
        true
    }

    /// The screen was cleared of images: the next draw sends the whole frame.
    pub fn forget(&mut self) {
        self.shown = None;
        self.moving = None;
        self.placements.clear();
        self.held.clear();
    }

    /// Append the escapes that bring the screen to `png_base64`, one of
    /// Chrome's frames, drawn at `top` (a screen row) over `cols` x `rows`
    /// cells of `cell` pixels. `None`, having appended nothing, if the frame
    /// doesn't line up with the cells (see `graphics::fits`) or can't be
    /// decoded; the caller then draws it some other way, and calls `forget`
    /// once it has cleared the screen.
    pub fn draw(
        &mut self,
        out: &mut Vec<u8>,
        png_base64: &str,
        cols: u16,
        rows: u16,
        cell: (u32, u32),
        top: u16,
    ) -> Option<Sent> {
        self.draws += 1;
        // Decoding takes 10 ms or so: not for a frame that can't be used.
        if !png_size(png_base64).is_some_and(|size| fits(size, cols, rows, cell)) {
            return None;
        }
        let new = decode_png(&crate::base64::decode(png_base64)?, std::mem::take(&mut self.spare))?;
        let bytes = if new.alpha { 4 } else { 3 };
        let new = crop(new, cols as u32 * cell.0, rows as u32 * cell.1, bytes)?;
        let hashes = column_hashes(&new, cell.0);
        let page = Page { top, cell, height: new.height };
        self.page = Some(page);

        let old = self.shown.take().filter(|old| {
            (old.pixels.width, old.pixels.height, old.pixels.alpha) == (new.width, new.height, new.alpha)
        });
        let sent = match &old {
            None => Sent::Whole(Why::First),
            Some(old) => {
                let regions = find_regions(&old.hashes, &hashes, new.height as usize, cell.0, new.width);
                if regions.iter().any(|region| region.shift != 0) {
                    self.moving = Some(regions.clone());
                }
                let mut strips = Vec::new();
                for region in &regions {
                    strips.extend(changed(&old.pixels, &new, region, &old.unknown));
                }
                let strips = merge(strips);
                let mut result = self.patch(out, &new, &regions, &strips, None, page);
                // Placements piled up, as they do when a page scrolls a few
                // rows at a time and each step's rows go in a strip of their
                // own: rather than send the whole frame again, send the band
                // where they crowd most as one strip, which covers them.
                if let Err((Why::Placements, Some(band))) = result {
                    result = self.patch(out, &new, &regions, &strips, Some(band), page);
                }
                match result {
                    Err((why, _)) => Sent::Whole(why),
                    Ok(sent) => {
                        let shift = regions.iter().map(|r| r.shift).max_by_key(|s| s.abs()).unwrap_or(0);
                        Sent::Strips { shift, strips: sent }
                    }
                }
            }
        };
        if let Sent::Whole(_) = sent {
            self.whole(out, png_base64, &new, page);
        }
        self.shown = Some(Shown { pixels: new, hashes, unknown: Vec::new() });
        if let Some(old) = old {
            self.spare = old.pixels.data;
        }
        Some(sent)
    }

    /// Replace everything with the frame Chrome sent, which may be a pixel
    /// or two larger than `new` (its cropped copy): only `new`'s part shows.
    fn whole(&mut self, out: &mut Vec<u8>, png_base64: &str, new: &Pixels, page: Page) {
        // Too big for a slow link: softened, as compressed pixels, if that
        // is smaller than the PNG (which has row filters that raw pixels
        // don't, so it may not be).
        if let Some(budget) = self.budget.filter(|_| !self.files) {
            let png = png_base64.len() / 4 * 3;
            if png > budget {
                let mut best: Option<(Pixels, Vec<u8>)> = None;
                for factor in [2, 4] {
                    let pixels = soften(new, factor);
                    let data = compress(&pixels.data);
                    let fits = data.len() <= budget;
                    if best.as_ref().is_none_or(|(_, smallest)| data.len() < smallest.len()) {
                        best = Some((pixels, data));
                    }
                    if fits {
                        break;
                    }
                }
                if let Some((pixels, data)) = best.filter(|(_, data)| data.len() < png) {
                    self.whole_raw(out, pixels, &data, true, page);
                    return;
                }
            }
        }
        self.placements.clear();
        for held in self.held.drain(..) {
            delete_image(out, held.id);
        }
        // Nothing is left, so ids and z start again.
        (self.next_image, self.next_placement, self.next_z) = (0, 0, BOTTOM_Z);
        let placement = self.new_placement(Rect { x: 0, y: 0, width: new.width, height: new.height }, &[]);
        page.cursor(out, &placement);
        match self.files.then(|| write_frame(&new.data).ok()).flatten() {
            Some(path) => self.send_file(out, path, new, &placement, page),
            None => {
                let keys = format!(
                    "a=T,f=100,i={},p={},w={},h={},z={},C=1,q=2",
                    placement.image, placement.id, new.width, new.height, placement.z
                );
                transmit(out, &keys, png_base64);
            }
        }
        self.placements.push(placement);
        let pixels = Pixels { data: new.data.clone(), ..*new };
        self.held.push(Held { id: placement.image, x: 0, pixels, used: self.clock, rows: Vec::new(), soft: false });
    }

    /// Replace everything with `pixels`, sent as `data`, their compressed
    /// form, through the pty; `soft` if they were softened.
    fn whole_raw(&mut self, out: &mut Vec<u8>, pixels: Pixels, data: &[u8], soft: bool, page: Page) {
        let new = &pixels;
        self.placements.clear();
        for held in self.held.drain(..) {
            delete_image(out, held.id);
        }
        (self.next_image, self.next_placement, self.next_z) = (0, 0, BOTTOM_Z);
        let placement = self.new_placement(Rect { x: 0, y: 0, width: new.width, height: new.height }, &[]);
        page.cursor(out, &placement);
        let keys = format!(
            "a=T,f={},s={},v={},o=z,i={},p={},z={},C=1,q=2",
            if new.alpha { 32 } else { 24 },
            new.width,
            new.height,
            placement.image,
            placement.id,
            placement.z
        );
        transmit(out, &keys, &crate::base64::encode(data));
        self.placements.push(placement);
        self.held.push(Held { id: placement.image, x: 0, pixels, used: self.clock, rows: Vec::new(), soft });
    }

    /// Move the placements as `regions` say and lay `strips` of `new` over
    /// them, and `band`, if any, sent as it is: not looked for in held
    /// images, whose placements it is there to replace. Returns how many
    /// strips there were. Fails, having appended nothing (though ids and z
    /// may have moved on), if what held images don't have is too much of the
    /// page to be worth sending in strips, or it would leave too many
    /// placements; then with the band that would relieve them, if one would.
    fn patch(
        &mut self,
        out: &mut Vec<u8>,
        new: &Pixels,
        regions: &[Region],
        strips: &[Rect],
        band: Option<Rect>,
        page: Page,
    ) -> Result<usize, (Why, Option<Rect>)> {
        let mut reused = Vec::new();
        let mut send: Vec<Rect> = band.into_iter().collect();
        // What the band covers it sends already.
        for strip in strips.iter().filter(|strip| band.is_none_or(|band| !band.contains(strip))) {
            self.reuse(new, *strip, &mut reused, &mut send);
        }
        let covers: Vec<Rect> = strips.iter().copied().chain(band).collect();
        if area(&send) * 2 >= new.width as u64 * new.height as u64 {
            return Err((Why::Changed, None));
        }
        // Compressing is most of the work, so big strips are cut into
        // pieces compressed side by side; by file, nothing is compressed,
        // and a strip is better one file than several.
        let threads = match self.files {
            true => 1,
            false => std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_THREADS),
        };
        let pieces = split(&send, threads);

        // Where everything goes, bottom to top: each placement's part in
        // each region, if any shows and no strip covers it (the first part
        // keeps the placement's id), then the held images placed again,
        // then the pieces sent.
        let old = std::mem::take(&mut self.placements);
        let mut next = Vec::with_capacity(old.len() + reused.len() + pieces.len());
        for placement in &old {
            let parts = regions
                .iter()
                .filter_map(|region| placement.moved(region, page.height))
                .filter(|part| !covers.iter().any(|strip| strip.contains(&part.on_page())));
            for (n, part) in parts.enumerate() {
                next.push(if n == 0 { part } else { Placement { id: self.next_id(&old), ..part } });
            }
        }
        for &(image, from, x, y) in &reused {
            self.next_z += 1;
            next.push(Placement { image, id: self.next_id(&old), z: self.next_z, from, x, y });
        }
        let first_sent = next.len();
        for piece in &pieces {
            let mut placement = self.new_placement(*piece, &old);
            (placement.x, placement.y) = (piece.x, piece.y);
            next.push(placement);
        }
        self.placements = old;
        let shows = visible(&next, new.width, page);
        let showing: Vec<Rect> =
            next[..first_sent].iter().zip(&shows).filter(|(_, &shows)| shows).map(|(p, _)| p.on_page()).collect();
        if showing.len() + pieces.len() > MAX_PLACEMENTS {
            // Down to two thirds of the limit, so as not to come back to it
            // at the next step.
            let crowd = showing.len() + pieces.len() - MAX_PLACEMENTS * 2 / 3;
            return Err((Why::Placements, crowded(&showing, crowd).filter(|_| band.is_none())));
        }

        // A placement that went is deleted, but not its image, which
        // `tidy` keeps or deletes.
        let before: HashMap<(u32, u32), Placement> =
            self.placements.iter().map(|placement| ((placement.image, placement.id), *placement)).collect();
        let after: std::collections::HashSet<(u32, u32)> =
            next.iter().zip(&shows).filter(|(_, &shows)| shows).map(|(p, _)| (p.image, p.id)).collect();
        for placement in &self.placements {
            if !after.contains(&(placement.image, placement.id)) {
                out.extend_from_slice(
                    format!("\x1b_Ga=d,d=i,i={},p={},q=2\x1b\\", placement.image, placement.id).as_bytes(),
                );
            }
        }
        for (placement, _) in next[..first_sent].iter().zip(&shows).filter(|(_, &shows)| shows) {
            if before.get(&(placement.image, placement.id)) != Some(placement) {
                page.place(out, placement);
            }
        }

        // A piece that something above covers isn't sent at all: its
        // placement would be forgotten here but not by the terminal, and
        // show its stale pixels once what covers it goes.
        let sent: Vec<&Placement> =
            next[first_sent..].iter().zip(&shows[first_sent..]).filter(|(_, &shows)| shows).map(|(p, _)| p).collect();
        let cuts: Vec<Pixels> =
            sent.iter().map(|piece| cut(new, piece.x, piece.y, piece.from.width, piece.from.height)).collect();
        // By file, a strip costs only its name on the pty and nothing to
        // compress; through the pty, or if its file can't be written, its
        // pixels go compressed.
        let files: Vec<Option<std::path::PathBuf>> =
            cuts.iter().map(|cut| self.files.then(|| write_frame(&cut.data).ok()).flatten()).collect();
        let squeeze = |cuts: &[Pixels]| -> Vec<Vec<u8>> {
            std::thread::scope(|scope| {
                let work: Vec<_> = cuts
                    .iter()
                    .zip(&files)
                    .map(|(cut, file)| {
                        scope.spawn(move || if file.is_none() { compress(&cut.data) } else { Vec::new() })
                    })
                    .collect();
                work.into_iter().map(|done| done.join().unwrap_or_default()).collect()
            })
        };
        let (mut cuts, mut compressed) = match files.iter().all(Option::is_some) {
            true => (cuts, vec![Vec::new(); sent.len()]),
            false => {
                let compressed = squeeze(&cuts);
                (cuts, compressed)
            }
        };
        // Too much for a slow link: the pixels averaged in blocks, which
        // compress to a third or a tenth, sharpened once the page is still.
        let mut soft = false;
        if let Some(budget) = self.budget.filter(|_| files.iter().all(Option::is_none)) {
            let full: Vec<Pixels> = std::mem::take(&mut cuts);
            for factor in [2, 4] {
                if compressed.iter().map(Vec::len).sum::<usize>() <= budget {
                    break;
                }
                cuts = full.iter().map(|cut| soften(cut, factor)).collect();
                compressed = squeeze(&cuts);
                soft = true;
            }
            if cuts.is_empty() {
                cuts = full;
            }
        }
        let count = sent.len();
        for (((placement, pixels), file), data) in sent.into_iter().zip(cuts).zip(files).zip(compressed) {
            page.cursor(out, placement);
            match file {
                Some(path) => self.send_file(out, path, &pixels, placement, page),
                None => {
                    let keys = format!(
                        "a=T,f={},s={},v={},o=z,i={},p={},X={},Y={},z={},C=1,q=2",
                        if new.alpha { 32 } else { 24 },
                        pixels.width,
                        pixels.height,
                        placement.image,
                        placement.id,
                        placement.x % page.cell.0,
                        placement.y % page.cell.1,
                        placement.z
                    );
                    transmit(out, &keys, &crate::base64::encode(&data));
                }
            }
            self.held.push(Held {
                id: placement.image,
                x: placement.x,
                pixels,
                used: self.clock,
                rows: Vec::new(),
                soft,
            });
        }
        self.placements = next.into_iter().zip(shows).filter(|(_, shows)| *shows).map(|(p, _)| p).collect();
        self.tidy(out, new.width as u64 * new.height as u64);
        Ok(count)
    }

    /// Append the escape that shows `pixels`, saved at `path` (see
    /// `write_frame`), as `placement`. The terminal reads the file and
    /// deletes it; should it not (it refused the escape, or it was dropped
    /// while the terminal was lent), kb does, `FILE_DRAWS` draws later.
    fn send_file(&mut self, out: &mut Vec<u8>, path: PathBuf, pixels: &Pixels, placement: &Placement, page: Page) {
        let name = crate::base64::encode(path.as_os_str().as_encoded_bytes());
        out.extend_from_slice(
            format!(
                "\x1b_Ga=T,f={},s={},v={},t=t,i={},p={},X={},Y={},z={},C=1,q=2;{name}\x1b\\",
                if pixels.alpha { 32 } else { 24 },
                pixels.width,
                pixels.height,
                placement.image,
                placement.id,
                placement.x % page.cell.0,
                placement.y % page.cell.1,
                placement.z
            )
            .as_bytes(),
        );
        self.files_sent.push_back((self.draws, path));
        while self.files_sent.front().is_some_and(|(draw, _)| draw + FILE_DRAWS < self.draws) {
            if let Some((_, old)) = self.files_sent.pop_front() {
                let _ = std::fs::remove_file(old);
            }
        }
    }

    /// Note which images show, and delete those that haven't for longest
    /// beyond `RETAIN` pages' worth of pixels.
    fn tidy(&mut self, out: &mut Vec<u8>, page: u64) {
        self.clock += 1;
        for held in &mut self.held {
            if self.placements.iter().any(|p| p.image == held.id) {
                held.used = self.clock;
            }
        }
        let size = |held: &Held| held.pixels.width as u64 * held.pixels.height as u64;
        let mut kept: u64 = self.held.iter().filter(|h| h.used < self.clock).map(size).sum();
        while kept > RETAIN * page {
            let unused = self.held.iter().enumerate().filter(|(_, h)| h.used < self.clock);
            let Some((oldest, _)) = unused.min_by_key(|(_, h)| h.used) else { break };
            let held = self.held.remove(oldest);
            kept -= size(&held);
            delete_image(out, held.id);
        }
    }

    /// Split `strip` of `new` into what held images already have, pushed
    /// to `reused` as the image, the part of it, and where it goes on the
    /// page, and the rest, pushed to `send`.
    fn reuse(&mut self, new: &Pixels, strip: Rect, reused: &mut Vec<(u32, Rect, u32, u32)>, send: &mut Vec<Rect>) {
        if strip.height < MIN_RUN {
            send.push(strip);
            return;
        }
        let line = |pixels, x, y| line(pixels, x, y, strip.width);
        let mut done = vec![false; strip.height as usize];
        let hashes: Vec<u64> = (0..strip.height).map(|y| row_hash(line(new, strip.x, strip.y + y))).collect();
        for held in self.held.iter_mut().rev() {
            if held.soft
                || held.pixels.alpha != new.alpha
                || strip.x < held.x
                || strip.x + strip.width > held.x + held.pixels.width
            {
                continue;
            }
            if done.iter().all(|&d| d) {
                break;
            }
            let from = strip.x - held.x;
            let index = match held.rows.iter().position(|(x, width, _)| (*x, *width) == (from, strip.width)) {
                Some(index) => index,
                None => {
                    let mut rows = Rows::default();
                    for y in 0..held.pixels.height {
                        let hash = row_hash(line(&held.pixels, from, y));
                        rows.entry(hash).and_modify(|row| *row = None).or_insert(Some(y));
                    }
                    // A strip of a sidebar and one of the page beside it
                    // take turns: each keeps its index.
                    if held.rows.len() == 2 {
                        held.rows.remove(0);
                    }
                    held.rows.push((from, strip.width, rows));
                    held.rows.len() - 1
                }
            };
            let rows = &held.rows[index].2;
            let same = |y: u32, k: u32| line(new, strip.x, strip.y + y) == line(&held.pixels, from, k);
            let mut y = 0;
            while y < strip.height {
                let found = match rows.get(&hashes[y as usize]) {
                    Some(Some(k)) if !done[y as usize] && same(y, *k) => *k,
                    _ => {
                        y += 1;
                        continue;
                    }
                };
                // Grow the match up and down over rows not yet found.
                let (mut top, mut k_top) = (y, found);
                while top > 0 && k_top > 0 && !done[top as usize - 1] && same(top - 1, k_top - 1) {
                    (top, k_top) = (top - 1, k_top - 1);
                }
                let mut bottom = y + 1;
                while bottom < strip.height
                    && k_top + (bottom - top) < held.pixels.height
                    && !done[bottom as usize]
                    && same(bottom, k_top + bottom - top)
                {
                    bottom += 1;
                }
                if bottom - top >= MIN_RUN {
                    done[top as usize..bottom as usize].fill(true);
                    let part = Rect { x: from, y: k_top, width: strip.width, height: bottom - top };
                    reused.push((held.id, part, strip.x, strip.y + top));
                }
                y = bottom;
            }
        }
        // What no image had is sent, a run of rows at a time.
        let mut y = 0;
        while y < strip.height {
            if done[y as usize] {
                y += 1;
                continue;
            }
            let start = y;
            while y < strip.height && !done[y as usize] {
                y += 1;
            }
            send.push(Rect { y: strip.y + start, height: y - start, ..strip });
        }
    }

    /// A new image of `size`, all of it placed at the page's top left, on
    /// top of everything. `live` are the placements on screen.
    fn new_placement(&mut self, size: Rect, live: &[Placement]) -> Placement {
        // Ids start again after `IDS`, skipping those still held: under an
        // animation the first image can stay for as long as kb runs.
        loop {
            self.next_image =
                if (FIRST_ID..FIRST_ID + IDS).contains(&self.next_image) { self.next_image + 1 } else { FIRST_ID };
            if !self.held.iter().any(|held| held.id == self.next_image) {
                break;
            }
        }
        self.next_z = self.next_z.max(BOTTOM_Z) + 1;
        Placement {
            image: self.next_image,
            id: self.next_id(live),
            z: self.next_z,
            from: Rect { x: 0, y: 0, ..size },
            x: 0,
            y: 0,
        }
    }

    /// A placement id that none of `live`, the placements on screen, has.
    fn next_id(&mut self, live: &[Placement]) -> u32 {
        loop {
            self.next_placement = self.next_placement % IDS + 1;
            if !live.iter().any(|placement| placement.id == self.next_placement) {
                return self.next_placement;
            }
        }
    }
}

/// The shortest band of the page that holds `count` of the `placements`
/// whole, as wide as they are together; sent as one strip, it takes the
/// place of them all.
fn crowded(placements: &[Rect], count: usize) -> Option<Rect> {
    if count == 0 || count > placements.len() {
        return None;
    }
    let mut best: Option<(u32, u32, u32)> = None;
    for top in placements {
        let mut bottoms: Vec<u32> = placements.iter().filter(|r| r.y >= top.y).map(|r| r.y + r.height).collect();
        if bottoms.len() < count {
            continue;
        }
        bottoms.sort_unstable();
        let bottom = bottoms[count - 1].max(top.y + top.height);
        if best.is_none_or(|(_, _, height)| bottom - top.y < height) {
            best = Some((top.y, bottom, bottom - top.y));
        }
    }
    let (y, bottom, _) = best?;
    let inside = placements.iter().filter(|r| r.y >= y && r.y + r.height <= bottom);
    let (left, right) = inside.fold((u32::MAX, 0), |(l, r), p| (l.min(p.x), r.max(p.x + p.width)));
    (left < right).then_some(Rect { x: left, y, width: right - left, height: bottom - y })
}

/// Which of `placements`, bottom to top on a page `width` pixels wide,
/// can be seen: those with a cell that the placements above them don't
/// cover. A cell counts as covered only by one placement that covers all
/// of it, which errs towards keeping a placement.
fn visible(placements: &[Placement], width: u32, page: Page) -> Vec<bool> {
    let (cols, rows) = (width.div_ceil(page.cell.0) as usize, page.height.div_ceil(page.cell.1) as usize);
    let mut covered = vec![false; cols * rows];
    let mut order: Vec<usize> = (0..placements.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse((placements[i].z, i)));
    let mut shows = vec![false; placements.len()];
    for i in order {
        let rect = placements[i].on_page();
        let touched = (
            rect.x / page.cell.0,
            rect.y / page.cell.1,
            (rect.x + rect.width).div_ceil(page.cell.0),
            (rect.y + rect.height).div_ceil(page.cell.1),
        );
        let inside = (
            rect.x.div_ceil(page.cell.0),
            rect.y.div_ceil(page.cell.1),
            (rect.x + rect.width) / page.cell.0,
            (rect.y + rect.height) / page.cell.1,
        );
        let cells = |(left, top, right, bottom): (u32, u32, u32, u32)| {
            (top as usize..bottom as usize)
                .flat_map(move |row| (left as usize..right as usize).map(move |col| row * cols + col))
        };
        shows[i] = cells(touched).any(|at| !covered[at]);
        for at in cells(inside) {
            covered[at] = true;
        }
    }
    shows
}

/// Which rows of cells of a page `width` pixels wide show something sent
/// softened: in a cell, the topmost placement that covers all of it shows;
/// one that covers only part of it counts as showing too, which errs
/// towards sharpening.
fn soft_rows(placements: &[Placement], held: &[Held], width: u32, page: Page) -> Vec<bool> {
    let (cols, rows) = (width.div_ceil(page.cell.0) as usize, page.height.div_ceil(page.cell.1) as usize);
    let mut cells = vec![false; cols * rows];
    let mut order: Vec<&Placement> = placements.iter().collect();
    order.sort_by_key(|p| p.z);
    for placement in order {
        let soft = held.iter().any(|h| h.id == placement.image && h.soft);
        let rect = placement.on_page();
        let (left, top) = (rect.x / page.cell.0, rect.y / page.cell.1);
        let (right, bottom) =
            ((rect.x + rect.width).div_ceil(page.cell.0), (rect.y + rect.height).div_ceil(page.cell.1));
        for row in top as usize..(bottom as usize).min(rows) {
            for col in left as usize..(right as usize).min(cols) {
                let whole = (col as u32 * page.cell.0 >= rect.x)
                    && ((col as u32 + 1) * page.cell.0 <= rect.x + rect.width)
                    && (row as u32 * page.cell.1 >= rect.y)
                    && ((row as u32 + 1) * page.cell.1 <= rect.y + rect.height);
                let cell = &mut cells[row * cols + col];
                *cell = if whole { soft } else { *cell || soft };
            }
        }
    }
    cells.chunks(cols.max(1)).map(|row| row.contains(&true)).collect()
}

/// Where the page is on the screen.
#[derive(Clone, Copy)]
struct Page {
    /// The screen row of its top.
    top: u16,
    cell: (u32, u32),
    /// In pixels.
    height: u32,
}

impl Page {
    /// Move the cursor to the cell that holds `placement`'s top left.
    fn cursor(&self, out: &mut Vec<u8>, placement: &Placement) {
        let (line, column) = (self.top as u32 + placement.y / self.cell.1, 1 + placement.x / self.cell.0);
        out.extend_from_slice(format!("\x1b[{line};{column}H").as_bytes());
    }

    /// Place an image the terminal has, or move a placement of it. An
    /// image that has been gone a while may have been dropped (a terminal
    /// keeps only so much), so the terminal is asked to say if it has: see
    /// `Layers::lost`.
    fn place(&self, out: &mut Vec<u8>, placement: &Placement) {
        self.cursor(out, placement);
        let from = placement.from;
        out.extend_from_slice(
            format!(
                "\x1b_Ga=p,i={},p={},x={},y={},w={},h={},X={},Y={},z={},C=1,q=1\x1b\\",
                placement.image,
                placement.id,
                from.x,
                from.y,
                from.width,
                from.height,
                placement.x % self.cell.0,
                placement.y % self.cell.1,
                placement.z
            )
            .as_bytes(),
        );
    }
}

fn delete_image(out: &mut Vec<u8>, id: u32) {
    out.extend_from_slice(format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").as_bytes());
}

/// How hard zlib works on strips: 3 makes them about as small as Chrome's
/// own PNGs, in a third of the time 6 takes; PNG's row filters only made
/// them larger.
const LEVEL: u8 = 3;

/// At most this many strips are compressed at once.
const MAX_THREADS: usize = 4;
/// A strip is cut in pieces of no fewer than this many pixels.
const PIECE: u64 = 128 * 1024;

/// `strips`, the larger cut across into up to `threads` pieces, to be
/// compressed in parallel.
fn split(strips: &[Rect], threads: usize) -> Vec<Rect> {
    let mut pieces = Vec::new();
    for strip in strips {
        let count = (strip.width as u64 * strip.height as u64 / PIECE).clamp(1, threads as u64) as u32;
        let count = count.min(strip.height);
        for n in 0..count {
            let (top, bottom) = (strip.height * n / count, strip.height * (n + 1) / count);
            pieces.push(Rect { y: strip.y + top, height: bottom - top, ..*strip });
        }
    }
    pieces
}

/// `pixels` with each `factor`-pixel square averaged: the same size, but
/// with a quarter (2) or a sixteenth (4) of the detail, which compresses
/// that much smaller. A factor of 1 leaves them as they are.
fn soften(pixels: &Pixels, factor: u32) -> Pixels {
    if factor <= 1 {
        return Pixels { data: pixels.data.clone(), ..*pixels };
    }
    let bytes = if pixels.alpha { 4 } else { 3 };
    let (width, height) = (pixels.width as usize, pixels.height as usize);
    let f = factor as usize;
    let mut data = vec![0u8; pixels.data.len()];
    for top in (0..height).step_by(f) {
        let bottom = (top + f).min(height);
        for left in (0..width).step_by(f) {
            let right = (left + f).min(width);
            let mut sum = [0u32; 4];
            for y in top..bottom {
                for x in left..right {
                    let at = (y * width + x) * bytes;
                    for (s, &v) in sum.iter_mut().zip(&pixels.data[at..at + bytes]) {
                        *s += v as u32;
                    }
                }
            }
            let count = ((bottom - top) * (right - left)) as u32;
            let mean: Vec<u8> = sum[..bytes].iter().map(|s| ((s + count / 2) / count) as u8).collect();
            for y in top..bottom {
                for x in left..right {
                    let at = (y * width + x) * bytes;
                    data[at..at + bytes].copy_from_slice(&mean);
                }
            }
        }
    }
    Pixels { data, ..*pixels }
}

/// Raw pixels, zlib-compressed for the terminal (`o=z`).
fn compress(data: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(data, LEVEL)
}

/// `width` pixels of row `y` of `pixels`, from column `x`.
fn line(pixels: &Pixels, x: u32, y: u32, width: u32) -> &[u8] {
    let bytes = if pixels.alpha { 4 } else { 3 };
    &pixels.data[(y as usize * pixels.width as usize + x as usize) * bytes..][..width as usize * bytes]
}

/// A hash of a row of pixels.
fn row_hash(row: &[u8]) -> u64 {
    let (words, rest) = row.as_chunks::<8>();
    let mut hash = row.len() as u64;
    for word in words {
        hash = mix(hash, u64::from_le_bytes(*word));
    }
    for &byte in rest {
        hash = mix(hash, byte as u64);
    }
    hash
}

/// Maps keyed by row hashes (`find_regions`, `Rows`) use them as they are:
/// they are already well mixed, and hashing them again would only cost
/// time.
#[derive(Default)]
struct Identity(u64);

impl Hasher for Identity {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = mix(self.0, byte as u64);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

fn mix(hash: u64, word: u64) -> u64 {
    (hash.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95)
}

/// A hash of each `width`-pixel column of each row of `pixels`: all of the
/// first column's rows, top to bottom, then the next column's.
fn column_hashes(pixels: &Pixels, width: u32) -> Vec<u64> {
    let bytes = if pixels.alpha { 4 } else { 3 };
    let (stride, column) = (pixels.width as usize * bytes, width.max(1) as usize * bytes);
    let height = pixels.height as usize;
    let columns = stride.div_ceil(column);
    let mut hashes = vec![0; columns * height];
    for (y, row) in pixels.data.chunks_exact(stride).enumerate() {
        for (c, part) in row.chunks(column).enumerate() {
            hashes[c * height + y] = row_hash(part);
        }
    }
    hashes
}

/// How far each part of the page moved between two frames, given their
/// `column_hashes` for columns `column` pixels wide on a page `width` by
/// `height`. Each row of a column that occurs once in that column of the
/// old frame (not blank space or a rule) votes for how far it moved; then
/// each column takes, of the likeliest shifts and no shift, the one that
/// leaves it the fewest rows to send.
fn find_regions(old: &[u64], new: &[u64], height: usize, column: u32, width: u32) -> Vec<Region> {
    // Little changed (a caret, a typed word): nothing moved worth finding,
    // and looking costs more than the rest of a frame's work.
    if old.iter().zip(new).filter(|(a, b)| a != b).count() * STILL < old.len() {
        return vec![Region::columns(0..width, 0, height as u32)];
    }
    let columns = old.len() / height.max(1);
    // Where each row that occurs once in its column of the old frame was,
    // for every fourth column: enough to find a part that moved a few cells
    // wide, in a quarter of the time.
    let sampled = || (0..columns).step_by(SAMPLE).flat_map(|c| (0..height).map(move |y| (c, y)));
    let key = |c: usize, hash: u64| hash.wrapping_add((c as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let mut rows: HashMap<u64, Option<usize>, BuildHasherDefault<Identity>> = HashMap::default();
    rows.reserve(old.len() / SAMPLE + height);
    for (c, y) in sampled() {
        rows.entry(key(c, old[c * height + y])).and_modify(|row| *row = None).or_insert(Some(y));
    }
    let mut votes: HashMap<i64, usize> = HashMap::new();
    for (c, y) in sampled() {
        if let Some(Some(from)) = rows.get(&key(c, new[c * height + y])) {
            *votes.entry(*from as i64 - y as i64).or_default() += 1;
        }
    }
    let mut likely: Vec<(i64, usize)> = votes.into_iter().filter(|&(shift, count)| shift != 0 && count >= 2).collect();
    likely.sort_by_key(|&(shift, count)| (std::cmp::Reverse(count), shift.abs()));
    let mut shifts = vec![0];
    shifts.extend(likely.iter().take(4).map(|&(shift, _)| shift));

    let mut regions: Vec<Region> = Vec::new();
    for c in 0..columns {
        let (old, new) = (&old[c * height..][..height], &new[c * height..][..height]);
        // Rows that come into view are counted at an eighth: they go in
        // the same strip as the next column's, so cost little more.
        let unmatched = |shift: i64| {
            let exposed = shift.unsigned_abs().min(height as u64) as usize;
            let rows = (0..height).filter(|&y| (0..height as i64).contains(&(y as i64 + shift)));
            rows.filter(|&y| old[(y as i64 + shift) as usize] != new[y]).count() + exposed / 8
        };
        // Ties go to the column to the left, so regions stay whole.
        let previous = regions.last().map(|r| r.shift);
        let shift = shifts
            .iter()
            .map(|&shift| (unmatched(shift), previous != Some(shift), shift))
            .min()
            .map_or(0, |(_, _, shift)| shift);
        let x = c as u32 * column..((c as u32 + 1) * column).min(width);
        match regions.last_mut() {
            Some(region) if region.shift == shift => region.x.end = x.end,
            _ => regions.push(Region::columns(x, shift, height as u32)),
        }
    }
    regions.into_iter().flat_map(|region| bands(region, old, new, height, column)).collect()
}

/// `region` split into the band at its top and the one at its bottom that
/// stayed where they were while the rest moved (a sticky header, a bar
/// fixed to the bottom), and the rest. Left in the part that moves, such a
/// band would be sent again with every step.
fn bands(region: Region, old: &[u64], new: &[u64], height: usize, column: u32) -> Vec<Region> {
    if region.shift == 0 {
        return vec![region];
    }
    let columns = region.x.start as usize / column as usize..(region.x.end as usize).div_ceil(column as usize);
    let still = |y: usize| columns.clone().all(|c| old[c * height + y] == new[c * height + y]);
    // At most a third of the page each, so a page that barely moved isn't
    // taken for one that stayed.
    let most = height / 3;
    let top = (0..most).take_while(|&y| still(y)).count() as u32;
    let bottom = (0..most).take_while(|&y| still(height - 1 - y)).count() as u32;
    let height = height as u32;
    let mut parts = Vec::new();
    if top > 0 {
        parts.push(Region { x: region.x.clone(), y: 0..top, shift: 0 });
    }
    parts.push(Region { x: region.x.clone(), y: top..height - bottom, shift: region.shift });
    if bottom > 0 {
        parts.push(Region { x: region.x.clone(), y: height - bottom..height, shift: 0 });
    }
    parts
}

/// The rectangles of `new` in `region` that differ from `old` moved as the
/// region says, top to bottom. Rows with nothing in `old` to come from,
/// in the region, differ.
fn changed(old: &Pixels, new: &Pixels, region: &Region, unknown: &[Rect]) -> Vec<Rect> {
    let bytes = if new.alpha { 4 } else { 3 };
    let stride = new.width as usize * bytes;
    let (left, right) = (region.x.start as usize * bytes, region.x.end as usize * bytes);
    let mut strips: Vec<Rect> = Vec::new();
    // The strip being grown: first row, last row, and the columns it spans.
    let mut open: Option<(u32, u32, u32, u32)> = None;
    for y in region.y.clone() {
        let row = &new.data[y as usize * stride..][left..right];
        let from = y as i64 + region.shift;
        let known = |from: u32| {
            !unknown
                .iter()
                .any(|r| (r.y..r.y + r.height).contains(&from) && r.x < region.x.end && region.x.start < r.x + r.width)
        };
        // Only rows of the region came with it (see `Placement::moved`).
        let span = if (region.y.start as i64..region.y.end.min(old.height) as i64).contains(&from) && known(from as u32)
        {
            let before = &old.data[from as usize * stride..][left..right];
            // Most rows are the same, and comparing them whole is quickest.
            (row != before).then(|| row.iter().zip(before).position(|(a, b)| a != b).unwrap_or(0)).map(|first| {
                let last =
                    row.len() - 1 - row.iter().rev().zip(before.iter().rev()).position(|(a, b)| a != b).unwrap_or(0);
                region.x.start + (first / bytes) as u32..region.x.start + (last / bytes) as u32 + 1
            })
        } else {
            Some(region.x.clone())
        };
        let Some(span) = span else { continue };
        open = match open {
            Some((start, end, left, right)) if y - end <= GAP => {
                Some((start, y, left.min(span.start), right.max(span.end)))
            }
            other => {
                if let Some((start, end, left, right)) = other {
                    strips.push(Rect { x: left, y: start, width: right - left, height: end + 1 - start });
                }
                Some((y, y, span.start, span.end))
            }
        };
    }
    if let Some((start, end, left, right)) = open {
        strips.push(Rect { x: left, y: start, width: right - left, height: end + 1 - start });
    }
    strips
}

/// What a strip costs beyond its pixels (an escape and its keys, zlib's
/// header and checksum, a placement for the terminal to keep), in pixels.
const STRIP_COST: u64 = 4096;

/// Join strips that cost less together than apart, as many small ones
/// along the edge of a region that moved tend to.
fn merge(mut strips: Vec<Rect>) -> Vec<Rect> {
    let union = |a: &Rect, b: &Rect| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        let right = (a.x + a.width).max(b.x + b.width);
        let bottom = (a.y + a.height).max(b.y + b.height);
        Rect { x, y, width: right - x, height: bottom - y }
    };
    let size = |r: &Rect| r.width as u64 * r.height as u64;
    'again: loop {
        for i in 0..strips.len() {
            for j in i + 1..strips.len() {
                let both = union(&strips[i], &strips[j]);
                if size(&both) <= size(&strips[i]) + size(&strips[j]) + STRIP_COST {
                    strips[i] = both;
                    strips.swap_remove(j);
                    continue 'again;
                }
            }
        }
        return strips;
    }
}

fn area(rects: &[Rect]) -> u64 {
    rects.iter().map(|r| r.width as u64 * r.height as u64).sum()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `pixels` as a base64 PNG, as Chrome sends frames.
    pub(crate) fn encode(pixels: &Pixels) -> String {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, pixels.width, pixels.height);
        encoder.set_color(if pixels.alpha { png::ColorType::Rgba } else { png::ColorType::Rgb });
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels.data).unwrap();
        writer.finish().unwrap();
        crate::base64::encode(&png)
    }

    /// A frame `width` pixels wide whose pixel at `x`, `y` is `at(x, y)`.
    pub(crate) fn frame(width: u32, height: u32, at: impl Fn(u32, u32) -> u8) -> Pixels {
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                data.extend([at(x, y); 3]);
            }
        }
        Pixels { width, height, alpha: false, data }
    }

    /// A page of distinct rows, 8 pixels wide, `scrolled` pixels down.
    fn page(scrolled: u32) -> Pixels {
        frame(8, 40, |_, y| ((y + scrolled) * 7 % 251) as u8)
    }

    fn whole_page(shift: i64) -> Vec<Region> {
        vec![Region::columns(0..8, shift, 40)]
    }

    #[test]
    fn finds_how_far_the_page_moved() {
        let at = |scrolled| column_hashes(&page(scrolled), 4);
        assert_eq!(find_regions(&at(10), &at(10), 40, 4, 8), whole_page(0));
        assert_eq!(find_regions(&at(10), &at(17), 40, 4, 8), whole_page(7));
        assert_eq!(find_regions(&at(17), &at(10), 40, 4, 8), whole_page(-7));
        // Nothing in common: no shift.
        let blank = column_hashes(&frame(8, 40, |_, _| 255), 4);
        assert_eq!(find_regions(&at(0), &blank, 40, 4, 8), whole_page(0));
    }

    #[test]
    fn finds_a_part_that_moved() {
        // A sidebar 4 pixels wide that stays put, and a column beside it
        // that scrolls 5 pixels, 12 wide, with an edge of 2 that is a
        // column of its own.
        let at = |scrolled| {
            column_hashes(
                &frame(
                    18,
                    40,
                    |x, y| if x < 4 { y as u8 } else { (((y + scrolled) * 7 % 251) as u8).wrapping_add(x as u8) },
                ),
                4,
            )
        };
        assert_eq!(
            find_regions(&at(3), &at(8), 40, 4, 18),
            vec![Region::columns(0..4, 0, 40), Region::columns(4..18, 5, 40)]
        );
    }

    #[test]
    fn sends_the_exposed_rows_and_what_did_not_move() {
        let (old, mut new) = (page(10), page(17));
        assert_eq!(changed(&old, &new, &whole_page(7)[0], &[]), vec![Rect { x: 0, y: 33, width: 8, height: 7 }]);
        assert_eq!(changed(&new, &old, &whole_page(-7)[0], &[]), vec![Rect { x: 0, y: 0, width: 8, height: 7 }]);
        // A sticky header, two rows tall, stays put; one pixel changes in
        // row 20, close enough to the exposed rows to go with them.
        for y in 0..2 {
            new.data[y * 24..(y + 1) * 24].copy_from_slice(&old.data[y * 24..(y + 1) * 24]);
        }
        new.data[20 * 24 + 3 * 3] ^= 1;
        assert_eq!(
            changed(&old, &new, &whole_page(7)[0], &[]),
            vec![Rect { x: 0, y: 0, width: 8, height: 2 }, Rect { x: 0, y: 20, width: 8, height: 20 }]
        );
    }

    #[test]
    fn sends_one_changed_pixel() {
        let (old, mut new) = (page(10), page(10));
        new.data[20 * 24 + 3 * 3 + 2] ^= 1;
        assert_eq!(changed(&old, &new, &whole_page(0)[0], &[]), vec![Rect { x: 3, y: 20, width: 1, height: 1 }]);
        assert_eq!(changed(&old, &new, &Region::columns(4..8, 0, 40), &[]), vec![]);
        assert!(changed(&old, &old, &whole_page(0)[0], &[]).is_empty());
    }

    #[test]
    fn placements_move_and_are_cut() {
        let placement =
            Placement { image: 1, id: 1, z: 0, from: Rect { x: 2, y: 4, width: 6, height: 30 }, x: 2, y: 10 };
        let moved = |x: std::ops::Range<u32>, shift| placement.moved(&Region::columns(x, shift, 40), 40);
        assert_eq!(moved(0..8, 0), Some(placement));
        // Up 15: its top 5 rows go off the page.
        assert_eq!(
            moved(0..8, 15),
            Some(Placement { from: Rect { x: 2, y: 9, width: 6, height: 25 }, x: 2, y: 0, ..placement })
        );
        // Down 5 in columns 4 to 6 only.
        assert_eq!(
            moved(4..6, -5),
            Some(Placement { from: Rect { x: 4, y: 4, width: 2, height: 25 }, x: 4, y: 15, ..placement })
        );
        assert_eq!(moved(0..2, 0), None);
        assert_eq!(moved(0..8, 40), None);
    }

    #[test]
    fn draws_whole_then_strips() {
        // 2 columns, 10 rows of 4x4 pixel cells.
        let (cols, rows, cell) = (2, 10, (4, 4));
        let mut layers = Layers::default();
        let mut out = Vec::new();
        assert_eq!(layers.draw(&mut out, &encode(&page(10)), cols, rows, cell, 2), Some(Sent::Whole(Why::First)));
        let text = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(
            text.starts_with("\x1b[2;1H\x1b_Ga=T,f=100,i=1000,p=1,w=8,h=40,z=-1999999999,C=1,q=2,m=0;"),
            "{text:?}"
        );

        // Scrolled 6 pixels: the frame moves up a cell and a half, and the
        // last 6 rows come in from row 34, which is row 8 of the cells and 2
        // pixels down.
        assert_eq!(
            layers.draw(&mut out, &encode(&page(16)), cols, rows, cell, 2),
            Some(Sent::Strips { shift: 6, strips: 1 })
        );
        let text = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(
            text.starts_with("\x1b[2;1H\x1b_Ga=p,i=1000,p=1,x=0,y=6,w=8,h=34,X=0,Y=0,z=-1999999999,C=1,q=1\x1b\\"),
            "{text:?}"
        );
        assert!(
            text.contains("\x1b[10;1H\x1b_Ga=T,f=24,s=8,v=6,o=z,i=1001,p=2,X=0,Y=2,z=-1999999998,C=1,q=2,"),
            "{text:?}"
        );

        // Back up 3: the first image moves down 3, the strip too, losing
        // its last 3 rows off the bottom, and the top 3 rows are sent.
        assert_eq!(
            layers.draw(&mut out, &encode(&page(13)), cols, rows, cell, 2),
            Some(Sent::Strips { shift: -3, strips: 1 })
        );
        let text = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(text.contains("\x1b[2;1H\x1b_Ga=p,i=1000,p=1,x=0,y=6,w=8,h=34,X=0,Y=3,"), "{text:?}");
        assert!(text.contains("\x1b[11;1H\x1b_Ga=p,i=1001,p=2,x=0,y=0,w=8,h=3,X=0,Y=1,"), "{text:?}");
        assert!(text.contains("\x1b[2;1H\x1b_Ga=T,f=24,s=8,v=3,o=z,i=1002,p=3,X=0,Y=0,"), "{text:?}");

        // Nothing changes: nothing is sent.
        assert_eq!(
            layers.draw(&mut out, &encode(&page(13)), cols, rows, cell, 2),
            Some(Sent::Strips { shift: 0, strips: 0 })
        );
        assert!(out.is_empty());
    }

    /// Just enough of a kitty-graphics terminal to see what `Layers` (and
    /// `page::PageImage`) puts on the screen: images, from the pty or from
    /// files, placements of parts of them at pixels within cells, stacked by
    /// z, and deletions.
    #[derive(Default)]
    pub(crate) struct Screen {
        cursor: (u32, u32),
        images: HashMap<u32, Pixels>,
        /// Image, placement id, z, order placed, part of the image, and its
        /// top left on the screen in pixels.
        placements: Vec<(u32, u32, i64, usize, Rect, u32, u32)>,
        partial: Option<(HashMap<String, String>, String)>,
        placed: usize,
    }

    impl Screen {
        pub(crate) fn feed(&mut self, mut bytes: &[u8], cell: (u32, u32)) {
            while !bytes.is_empty() {
                if let Some(rest) = bytes.strip_prefix(b"\x1b[") {
                    let end = rest.iter().position(|&b| b == b'H').unwrap();
                    let (row, col) = std::str::from_utf8(&rest[..end]).unwrap().split_once(';').unwrap();
                    self.cursor = (row.parse().unwrap(), col.parse().unwrap());
                    bytes = &rest[end + 1..];
                } else {
                    let rest = bytes.strip_prefix(b"\x1b_G").expect("only cursor moves and graphics");
                    let end = rest.windows(2).position(|w| w == b"\x1b\\").unwrap();
                    self.escape(std::str::from_utf8(&rest[..end]).unwrap(), cell);
                    bytes = &rest[end + 2..];
                }
            }
        }

        fn escape(&mut self, text: &str, cell: (u32, u32)) {
            let (keys, payload) = text.split_once(';').unwrap_or((text, ""));
            let keys: HashMap<String, String> =
                keys.split(',').filter_map(|pair| pair.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
            let (mut keys, mut data) = self.partial.take().unwrap_or_else(|| (keys.clone(), String::new()));
            data.push_str(payload);
            if text.contains("m=1") {
                self.partial = Some((keys, data));
                return;
            }
            keys.remove("m");
            let number = |key: &str| keys.get(key).map(|v| v.parse::<i64>().unwrap());
            if keys["a"] == "d" && keys["d"] == "A" {
                self.placements.clear();
                self.images.clear();
                return;
            }
            let id = number("i").unwrap() as u32;
            match keys["a"].as_str() {
                "d" => {
                    match number("p") {
                        Some(p) => self.placements.retain(|q| (q.0, q.1) != (id, p as u32)),
                        None => self.placements.retain(|q| q.0 != id),
                    }
                    if keys["d"] == "I" {
                        assert!(self.images.remove(&id).is_some(), "deleted image {id}, which isn't there");
                    }
                }
                action => {
                    if action == "T" {
                        let mut bytes = crate::base64::decode(&data).unwrap();
                        if keys.get("t").is_some_and(|t| t == "t") {
                            // A file's name: read it, and delete it.
                            let path = String::from_utf8(bytes).unwrap();
                            bytes = std::fs::read(&path).unwrap();
                            std::fs::remove_file(&path).unwrap();
                        }
                        if keys.get("o").is_some_and(|o| o == "z") {
                            bytes = miniz_oxide::inflate::decompress_to_vec_zlib(&bytes).unwrap();
                        }
                        // An image scaled to cells (`c`, `r`) is drawn at
                        // its own size: the frames here fill their cells.
                        let pixels = match number("f") {
                            Some(100) => decode_png(&bytes, Vec::new()).unwrap(),
                            Some(24) => Pixels {
                                width: number("s").unwrap() as u32,
                                height: number("v").unwrap() as u32,
                                alpha: false,
                                data: bytes,
                            },
                            other => panic!("format {other:?}"),
                        };
                        self.images.insert(id, pixels);
                    }
                    let image = self.images.get(&id).unwrap_or_else(|| panic!("placed image {id}, which isn't there"));
                    let p = number("p").unwrap() as u32;
                    let (x, y) = (number("x").unwrap_or(0) as u32, number("y").unwrap_or(0) as u32);
                    let width = number("w").map_or(image.width - x, |w| w as u32);
                    let height = number("h").map_or(image.height - y, |h| h as u32);
                    let (dx, dy) = (number("X").unwrap_or(0) as u32, number("Y").unwrap_or(0) as u32);
                    assert!(dx < cell.0 && dy < cell.1, "an offset outside its cell");
                    self.placements.retain(|q| (q.0, q.1) != (id, p));
                    self.placed += 1;
                    let at = ((self.cursor.1 - 1) * cell.0 + dx, (self.cursor.0 - 1) * cell.1 + dy);
                    let from = Rect { x, y, width, height };
                    self.placements.push((id, p, number("z").unwrap(), self.placed, from, at.0, at.1));
                }
            }
        }

        /// The pixels of the screen from row `top`, `width` by `height`.
        pub(crate) fn page(&self, top: u32, cell: (u32, u32), width: u32, height: u32) -> Vec<u8> {
            let mut page = vec![0; width as usize * height as usize * 3];
            let mut order: Vec<_> = self.placements.iter().collect();
            order.sort_by_key(|q| (q.2, q.3));
            for &&(id, _, _, _, from, x, y) in &order {
                let image = &self.images[&id];
                for row in 0..from.height {
                    let Some(to) = (y + row).checked_sub((top - 1) * cell.1).filter(|&to| to < height) else {
                        continue;
                    };
                    let source = line(image, from.x, from.y + row, from.width);
                    let at = (to as usize * width as usize + x as usize) * 3;
                    let fits = (width - x).min(from.width) as usize * 3;
                    page[at..at + fits].copy_from_slice(&source[..fits]);
                }
            }
            page
        }
    }

    #[test]
    fn the_screen_ends_as_the_frame() {
        // 4 columns and 30 rows of 4x4 cells: a sidebar a cell wide that
        // stays put, and a page beside it that scrolls under a sticky
        // header 6 pixels tall.
        let (cols, rows, cell) = (4u16, 30u16, (4u32, 4u32));
        let (width, height) = (16, 120);
        let frame = |scrolled: u32, caret: bool| {
            frame(width, height, |x, y| match (x, y) {
                (0..4, _) => (y * 5 % 256) as u8,
                (_, 0..6) => 200 + x as u8,
                (10, 50..54) if caret => 0,
                _ => ((y + scrolled) * 13 % 256 + x * 3) as u8,
            })
        };
        let mut layers = Layers::default();
        let mut screen = Screen::default();
        let mut scrolled = 0;
        // Down by more than a run of held rows, back up over what was seen,
        // a caret on and off, and a jump too far for anything to be kept.
        let steps = [(0, false), (40, false), (40, false), (7, false), (-47, false), (-40, true), (0, false)];
        for (n, (step, caret)) in steps.into_iter().chain([(5, false), (200, false), (-3, true)]).enumerate() {
            scrolled = (scrolled as i64 + step) as u32;
            let new = frame(scrolled, caret);
            let mut out = Vec::new();
            let sent = layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, width, height) == new.data, "scrolled to {scrolled} and sent {sent:?}");
            if n == 4 {
                // Back up over rows seen before: placed again, not sent.
                assert!(!String::from_utf8_lossy(&out).contains("a=T"), "sent rows the terminal had: {sent:?}");
            }
        }
    }

    #[test]
    fn a_sticky_header_stays_put() {
        // A header 8 pixels tall that stays while the page under it
        // scrolls: only the rows that come into view are sent.
        let (cols, rows, cell) = (4u16, 30u16, (4u32, 4u32));
        let (width, height) = (16, 120);
        let frame = |scrolled: u32| {
            frame(width, height, |x, y| match y {
                0..8 => 200 + x as u8,
                _ => ((y + scrolled) * 13 % 256 + x * 3) as u8,
            })
        };
        let (mut layers, mut screen) = (Layers::default(), Screen::default());
        let mut out = Vec::new();
        layers.draw(&mut out, &encode(&frame(0)), cols, rows, cell, 2).unwrap();
        screen.feed(&out, cell);
        for (before, scrolled) in [(0, 5), (5, 10), (10, 17)] {
            let new = frame(scrolled);
            let mut out = Vec::new();
            let sent = layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, width, height) == new.data, "{sent:?}");
            assert_eq!(sent, Sent::Strips { shift: scrolled as i64 - before, strips: 1 });
            // The one strip is at the bottom: rows 2 and 3 of the screen
            // (the header) get nothing new.
            let text = String::from_utf8(out).unwrap();
            assert!(!text.contains("\x1b[2;1H\x1b_Ga=T") && !text.contains("\x1b[3;1H\x1b_Ga=T"), "{text:?}");
            nothing_left_behind(&layers, &screen);
        }
    }

    #[test]
    fn predicted_then_put_right() {
        // A sticky header 8 pixels tall over a page that scrolls.
        let (cols, rows, cell) = (4u16, 30u16, (4u32, 4u32));
        let (width, height) = (16, 120);
        let frame = |scrolled: u32| {
            frame(width, height, |x, y| match y {
                0..8 => 200 + x as u8,
                _ => ((y + scrolled) * 13 % 256 + x * 3) as u8,
            })
        };
        let (mut layers, mut screen) = (Layers::default(), Screen::default());
        let draw = |layers: &mut Layers, screen: &mut Screen, scrolled| {
            let new = frame(scrolled);
            let mut out = Vec::new();
            layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, width, height) == new.data, "at {scrolled}");
        };
        draw(&mut layers, &mut screen, 0);
        let mut out = Vec::new();
        // Nothing has moved yet: nothing to go on.
        assert!(!layers.predict(&mut out, 6));
        draw(&mut layers, &mut screen, 6);
        // Up 6 more: the page moves, the header stays, and the rows that
        // come into view are blank until the frame comes.
        assert!(layers.predict(&mut out, 6));
        screen.feed(&out, cell);
        let shown = layers.shown.as_ref().unwrap();
        assert_eq!(shown.unknown, vec![Rect { x: 0, y: 114, width: 16, height: 6 }]);
        let on_screen = screen.page(2, cell, width, height);
        let expected = frame(12);
        let rows_match = |y: usize| on_screen[y * 48..][..48] == expected.data[y * 48..][..48];
        assert!((0..114).all(rows_match), "the page didn't move as predicted");
        assert!(on_screen == shown.pixels.data);
        nothing_left_behind(&layers, &screen);
        // The frame comes, as predicted: only the blank rows are sent.
        let mut out = Vec::new();
        let new = frame(12);
        assert_eq!(
            layers.draw(&mut out, &encode(&new), cols, rows, cell, 2),
            Some(Sent::Strips { shift: 0, strips: 1 })
        );
        screen.feed(&out, cell);
        assert!(screen.page(2, cell, width, height) == new.data);
        // Predicted twice, but the page moved less, then not at all: the
        // frames put it right.
        let mut out = Vec::new();
        assert!(layers.predict(&mut out, 4));
        assert!(layers.predict(&mut out, 4));
        screen.feed(&out, cell);
        draw(&mut layers, &mut screen, 15);
        let mut out = Vec::new();
        assert!(layers.predict(&mut out, 4));
        screen.feed(&out, cell);
        draw(&mut layers, &mut screen, 15);
        nothing_left_behind(&layers, &screen);

        // Back up the page: moved where it lies, the rows go bottom first,
        // and the hashes moved with them are those of the pixels.
        draw(&mut layers, &mut screen, 24);
        draw(&mut layers, &mut screen, 18);
        let mut out = Vec::new();
        assert!(layers.predict(&mut out, -6));
        screen.feed(&out, cell);
        let shown = layers.shown.as_ref().unwrap();
        assert_eq!(shown.unknown, vec![Rect { x: 0, y: 8, width: 16, height: 6 }]);
        let on_screen = screen.page(2, cell, width, height);
        let expected = frame(12);
        let rows_match = |y: usize| on_screen[y * 48..][..48] == expected.data[y * 48..][..48];
        assert!((0..8).chain(14..120).all(rows_match), "the page didn't move as predicted");
        assert!(on_screen == shown.pixels.data);
        let hashes = column_hashes(&shown.pixels, cell.0);
        let known = |i: usize| !(8..14).contains(&(i % height as usize));
        assert!((0..hashes.len()).filter(|&i| known(i)).all(|i| hashes[i] == shown.hashes[i]));
        draw(&mut layers, &mut screen, 12);
        nothing_left_behind(&layers, &screen);
    }

    #[test]
    fn softened_to_fit_then_sharpened() {
        // 4 columns and 30 rows of 4x4 cells; a budget of a byte softens
        // everything sent, whole frames and strips.
        let (cols, rows, cell) = (4u16, 30u16, (4u32, 4u32));
        let (width, height) = (16, 120);
        let frame = |scrolled: u32| frame(width, height, |x, y| ((y + scrolled) * 13 % 256 + x * 7) as u8);
        let (mut layers, mut screen) = (Layers::default(), Screen::default());
        layers.set_budget(Some(1));
        for scrolled in [0, 9, 30] {
            let new = frame(scrolled);
            let mut out = Vec::new();
            layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, width, height) != new.data, "nothing softened at {scrolled}");
            assert!(layers.soft());
            nothing_left_behind(&layers, &screen);
        }
        // Sharpened a band at a time, the screen ends as the frame.
        let new = frame(30);
        for _ in 0..30 {
            let mut out = Vec::new();
            if layers.sharpen(&mut out, (width * 16) as u64).is_none() {
                break;
            }
            screen.feed(&out, cell);
            nothing_left_behind(&layers, &screen);
        }
        assert!(!layers.soft());
        assert!(screen.page(2, cell, width, height) == new.data);
        // Scrolled back with no budget, softened rows aren't placed again
        // as if they were the page's.
        layers.set_budget(None);
        let new = frame(9);
        let mut out = Vec::new();
        layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
        screen.feed(&out, cell);
        assert!(screen.page(2, cell, width, height) == new.data);
    }

    #[test]
    fn a_slow_link_never_gets_the_whole_frame_from_sharpening() {
        // Sharpening asked for the whole page on a slow link sends bands of
        // less than half of it, never the frame again whole.
        let (cols, rows, cell) = (4u16, 30u16, (4u32, 4u32));
        let (width, height) = (16, 120);
        let new = frame(width, height, |x, y| ((y * 13) % 256 + x * 7) as u8);
        let (mut layers, mut screen) = (Layers::default(), Screen::default());
        layers.set_budget(Some(1));
        let mut out = Vec::new();
        layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
        screen.feed(&out, cell);
        let mut rounds = 0;
        loop {
            let mut out = Vec::new();
            if layers.sharpen(&mut out, u64::MAX).is_none() {
                break;
            }
            let text = String::from_utf8(out.clone()).unwrap();
            assert!(!text.contains(&format!("v={height},")), "sent the whole frame: {text:?}");
            screen.feed(&out, cell);
            rounds += 1;
            assert!(rounds < 10);
        }
        assert!(rounds >= 2);
        assert!(screen.page(2, cell, width, height) == new.data);
    }

    #[test]
    fn a_softened_frame_is_never_bigger_than_the_png() {
        // Smooth, with rows alike: a PNG's filters shrink it to little,
        // which softened raw pixels may not beat.
        let (cols, rows, cell) = (4u16, 30u16, (4u32, 4u32));
        for at in [|x: u32, y: u32| (x * 3 + y) as u8, |x: u32, y: u32| ((x * 37 + y * 91) % 251) as u8] {
            let new = frame(16, 120, at);
            let png = encode(&new);
            let mut layers = Layers::default();
            layers.set_budget(Some(1));
            let mut out = Vec::new();
            layers.draw(&mut out, &png, cols, rows, cell, 2).unwrap();
            assert!(out.len() <= png.len() + 200, "{} bytes for a PNG of {}", out.len(), png.len());
        }
    }

    #[test]
    fn soften_averages_squares() {
        let pixels = frame(4, 2, |x, _| (x * 10) as u8);
        assert_eq!(soften(&pixels, 2).data, frame(4, 2, |x, _| if x < 2 { 5 } else { 25 }).data);
        assert_eq!(soften(&pixels, 1).data, pixels.data);
        // Squares cut short by the edge average what they have.
        let odd = frame(3, 1, |x, _| (x * 10) as u8);
        assert_eq!(soften(&odd, 2).data, frame(3, 1, |x, _| if x < 2 { 5 } else { 20 }).data);
    }

    /// Check that the terminal holds exactly the images and placements
    /// `layers` thinks it does: one it has forgotten could show again.
    fn nothing_left_behind(layers: &Layers, screen: &Screen) {
        let sorted = |mut list: Vec<(u32, u32)>| {
            list.sort();
            list
        };
        let held = sorted(layers.held.iter().map(|held| (held.id, 0)).collect());
        let images = sorted(screen.images.keys().map(|&id| (id, 0)).collect());
        assert_eq!(held, images, "images");
        let placed = sorted(layers.placements.iter().map(|p| (p.image, p.id)).collect());
        let placements = sorted(screen.placements.iter().map(|q| (q.0, q.1)).collect());
        assert_eq!(placed, placements, "placements");
    }

    #[test]
    fn ids_start_again_around_those_in_use() {
        // The first image, and its first placement, stay all along while
        // the ids run out: the page beside the sidebar scrolls, which cuts
        // the first image in two placements, and a caret blinks.
        let (cols, rows, cell) = (4u16, 30u16, (4u32, 4u32));
        let (width, height) = (16, 120);
        let frame = |scrolled: u32, caret: bool| {
            frame(width, height, |x, y| match (x, y) {
                (0..4, _) => (y * 5 % 256) as u8,
                (10, 50..54) if caret => 0,
                _ => ((y + scrolled) * 13 % 256 + x * 3) as u8,
            })
        };
        let mut layers = Layers::default();
        let mut screen = Screen::default();
        for (n, scrolled) in [0, 0, 3, 6, 9, 12, 15, 18].into_iter().enumerate() {
            let new = frame(scrolled, n % 2 == 1);
            let mut out = Vec::new();
            let sent = layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, width, height) == new.data, "step {n}: sent {sent:?}");
            nothing_left_behind(&layers, &screen);
            if n == 0 {
                (layers.next_image, layers.next_placement) = (FIRST_ID + IDS - 1, IDS - 1);
            }
        }
    }

    #[test]
    fn a_covered_piece_is_not_sent() {
        // 2 columns, 10 rows of 4x4 pixel cells. Rows 8 to 16 change, and
        // come as two strips: one row, then all of them over it.
        let (cols, rows, cell) = (2, 10, (4, 4));
        let mut layers = Layers::default();
        let mut screen = Screen::default();
        let mut out = Vec::new();
        layers.draw(&mut out, &encode(&page(10)), cols, rows, cell, 2).unwrap();
        let mut new = page(10);
        new.data[8 * 24..16 * 24].fill(9);
        let strips = [Rect { x: 0, y: 9, width: 8, height: 1 }, Rect { x: 0, y: 8, width: 8, height: 8 }];
        let page = Page { top: 2, cell, height: 40 };
        assert!(layers.patch(&mut out, &new, &whole_page(0), &strips, None, page).is_ok());
        screen.feed(&out, cell);
        assert!(screen.page(2, cell, 8, 40) == new.data);
        nothing_left_behind(&layers, &screen);
    }

    #[test]
    fn a_long_walk_leaves_nothing_behind() {
        // A sidebar that stays put, a page that scrolls by any amount, and
        // here and there a few pixels that change, smaller than a cell.
        let (cols, rows, cell) = (6u16, 20u16, (4u32, 5u32));
        let (width, height) = (24, 100);
        let mut seed = 7u64;
        let mut random = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        let mut layers = Layers::default();
        let mut screen = Screen::default();
        let mut scrolled = 300i64;
        for step in 0..400 {
            scrolled = (scrolled + random(41) as i64 - 20).max(0);
            let (dot, dot_x, dot_y) = (random(3) == 0, random(width as u64) as u32, random(height as u64) as u32);
            let new = frame(width, height, |x, y| match (x, y) {
                (0..4, _) => (y * 5 % 256) as u8,
                _ if dot && (dot_x..dot_x + 2).contains(&x) && (dot_y..dot_y + 3).contains(&y) => 1,
                _ => ((y as i64 + scrolled) * 13 % 256 + x as i64 * 3) as u8,
            });
            let mut out = Vec::new();
            let sent = layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, width, height) == new.data, "step {step}: sent {sent:?}");
            nothing_left_behind(&layers, &screen);
        }
    }

    #[test]
    fn a_slow_scroll_never_sends_the_whole_page_again() {
        // A few rows at a time, as a glide sends them: each step's rows
        // are a strip of their own, and they pile up.
        scroll_by_steps(3, 100, 400);
        // Steps tall enough that the strips could be found again in held
        // images, and placed from them rather than sent as one band.
        scroll_by_steps(40, 800, 110);
    }

    fn scroll_by_steps(step_height: u32, rows: u16, steps: u32) {
        let (cols, cell) = (2u16, (4u32, 5u32));
        let (width, height) = (8, rows as u32 * cell.1);
        let mut layers = Layers::default();
        let mut screen = Screen::default();
        for step in 0..steps {
            let scrolled = step * step_height;
            // Rows that differ, so that how far the page moved can be found.
            let new =
                frame(width, height, |x, y| (((y + scrolled) as u64 * 2_654_435_761 + x as u64 * 40_503) >> 13) as u8);
            let mut out = Vec::new();
            let sent = layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            if step > 0 {
                assert!(matches!(sent, Sent::Strips { .. }), "step {step}: sent {sent:?}");
            }
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, width, height) == new.data, "step {step}: sent {sent:?}");
            nothing_left_behind(&layers, &screen);
        }
    }

    #[test]
    fn pixels_go_by_file_where_the_terminal_reads_files() {
        let (cols, rows, cell) = (4u16, 10u16, (4u32, 4u32));
        let mut layers = Layers::default();
        layers.by_file(true);
        let mut screen = Screen::default();
        for scrolled in [0, 3, 40, 43] {
            let new = frame(16, 40, |x, y| ((y + scrolled) * 7 % 251 + x) as u8);
            let mut out = Vec::new();
            let sent = layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            let text = String::from_utf8(out.clone()).unwrap();
            // Whole frames and strips alike: names of files, not pixels.
            assert!(text.contains(",t=t,") && !text.contains("f=100") && !text.contains("o=z"), "{text:?}");
            screen.feed(&out, cell);
            assert!(screen.page(2, cell, 16, 40) == new.data, "after {sent:?}");
        }
        crate::term::graphics::tidy_frames();
    }

    #[test]
    fn files_the_terminal_never_reads_are_removed() {
        // Every frame new from top to bottom, as a video makes them, so
        // each goes whole, by file, to a terminal that reads none of them.
        let (cols, rows, cell) = (4u16, 10u16, (4u32, 4u32));
        let mut layers = Layers::default();
        layers.by_file(true);
        let mut names = Vec::new();
        for n in 0..FILE_DRAWS + 10 {
            let new = frame(16, 40, |x, y| (x * 31 + y * 17 + n as u32 * 101) as u8);
            let mut out = Vec::new();
            layers.draw(&mut out, &encode(&new), cols, rows, cell, 2).unwrap();
            names.extend(layers.files_sent.back().map(|(_, path)| path.clone()));
        }
        assert!(layers.files_sent.len() as u64 <= FILE_DRAWS + 1, "{} kept", layers.files_sent.len());
        assert!(!names[0].exists() && names.last().unwrap().exists());
        for (_, path) in layers.files_sent.drain(..) {
            let _ = std::fs::remove_file(path);
        }
        crate::term::graphics::tidy_frames();
    }

    #[test]
    fn the_band_is_where_placements_crowd_most() {
        let rect = |y, height| Rect { x: 0, y, width: 8, height };
        // Thin strips close together at 100, and two tall ones apart.
        let placements = [rect(0, 50), rect(100, 2), rect(102, 2), rect(104, 2), rect(300, 50)];
        assert_eq!(crowded(&placements, 3), Some(rect(100, 6)));
        assert_eq!(crowded(&placements, 0), None);
        assert_eq!(crowded(&placements, 6), None);
        // As wide as the placements in it.
        let narrow = [Rect { x: 4, y: 10, width: 2, height: 1 }, Rect { x: 1, y: 11, width: 2, height: 1 }];
        assert_eq!(crowded(&narrow, 2), Some(Rect { x: 1, y: 10, width: 5, height: 2 }));
    }
}
