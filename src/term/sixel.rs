//! Pages as sixel images, for terminals that draw sixel but not kitty
//! graphics (Windows Terminal, foot, xterm, mlterm, tmux built with it).
//! Kitty graphics come first where both are there: they keep images in
//! the terminal, place them, and move what scrolled, where sixel sends
//! every frame whole. Sixel still draws the page in pixels, which ASCII
//! mode can't. The encoder started as the one in pull request #34.

use super::graphics::{self, Pixels};
use crate::ui::Rect;
use std::fmt::Write;

/// At most this many colours a frame, chosen for it. The last index is
/// left out, for the pixels not drawn (the rows above the page).
const COLOURS: usize = 255;
const CLEAR: u8 = 255;

/// A colour to 5 bits a channel, as an index into the histogram.
fn bin([r, g, b]: [u8; 3]) -> usize {
    (r as usize >> 3) << 10 | (g as usize >> 3) << 5 | b as usize >> 3
}

/// A palette for the colours in `bins` (counted to 5 bits a channel, with
/// the sums of their 8-bit values), by median cut: the box of colours
/// spread widest, weighted by how many pixels it holds, is split at its
/// median until there are COLOURS boxes or none left to split. Pages often
/// have fewer colours than that, and each then gets its own. Returns the
/// palette, and each bin's index in it.
fn palette(counts: &[u32], sums: &[[u64; 3]]) -> (Vec<[u8; 3]>, Vec<u8>) {
    let mut bins: Vec<u16> = (0..counts.len()).filter(|&i| counts[i] > 0).map(|i| i as u16).collect();
    let channel = |bin: u16, c: usize| (bin >> (10 - 5 * c)) & 31;
    // The longest side of a box, and which channel it is along.
    let side = |bins: &[u16]| {
        (0..3)
            .map(|c| {
                let (lo, hi) = bins.iter().fold((31, 0), |(lo, hi), &b| (lo.min(channel(b, c)), hi.max(channel(b, c))));
                (hi.saturating_sub(lo), c)
            })
            .max()
            .unwrap_or((0, 0))
    };
    let mut boxes = Vec::with_capacity(COLOURS);
    boxes.push(0..bins.len());
    while boxes.len() < COLOURS {
        let widest = boxes
            .iter()
            .enumerate()
            .filter(|(_, range)| range.len() > 1)
            .map(|(i, range)| {
                let pixels: u64 = bins[range.clone()].iter().map(|&b| counts[b as usize] as u64).sum();
                (side(&bins[range.clone()]).0 as f64 * (pixels as f64).sqrt(), i)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0));
        let Some((_, i)) = widest else { break };
        let range = boxes[i].clone();
        let (_, c) = side(&bins[range.clone()]);
        bins[range.clone()].sort_unstable_by_key(|&b| channel(b, c));
        // At the weighted median, leaving a colour on each side.
        let half: u64 = bins[range.clone()].iter().map(|&b| counts[b as usize] as u64).sum::<u64>() / 2;
        let mut seen = 0;
        let mut cut = range.start + 1;
        for (at, &b) in bins[range.clone()].iter().enumerate() {
            seen += counts[b as usize] as u64;
            if seen >= half {
                cut = (range.start + at + 1).min(range.end - 1).max(range.start + 1);
                break;
            }
        }
        boxes[i] = range.start..cut;
        boxes.push(cut..range.end);
    }
    let mut table = vec![0u8; counts.len()];
    let colours = boxes
        .iter()
        .enumerate()
        .map(|(index, range)| {
            let (mut n, mut sum) = (0u64, [0u64; 3]);
            for &b in &bins[range.clone()] {
                table[b as usize] = index as u8;
                n += counts[b as usize] as u64;
                for c in 0..3 {
                    sum[c] += sums[b as usize][c];
                }
            }
            sum.map(|v| (v / n.max(1)) as u8)
        })
        .collect();
    (colours, table)
}

/// The page drawn as sixel images. It keeps the last frame decoded, so
/// that the agent's pointer can be painted into it again as it moves
/// without decoding Chrome's PNG each time.
#[derive(Default)]
pub struct SixelPage {
    /// Which frame was decoded (the app's count of frames), and its pixels.
    decoded: Option<(u64, Pixels)>,
}

impl SixelPage {
    /// Draw `png`, frame number `frame` from Chrome as base64, to fill
    /// `cols` by `rows` cells from row `top`, with `pointer` painted in: its
    /// pixels, and where their top left goes in pixels from the pane's top
    /// left. Sixel display mode puts the image at the top left without
    /// scrolling the screen, even when it reaches the bottom row, so the rows
    /// above the page are part of it, left clear for the bar drawn over
    /// them. Under tmux, the page is left out under `holes`, the boxes drawn
    /// over it. Returns what was drawn, for the log.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        out: &mut Vec<u8>,
        png: &str,
        frame: u64,
        cols: u16,
        rows: u16,
        cell: (u32, u32),
        top: u16,
        pointer: Option<(&Pixels, (i64, i64))>,
        holes: &[Rect],
    ) -> String {
        if self.decoded.as_ref().is_none_or(|(seen, _)| *seen != frame) {
            self.decoded = crate::base64::decode(png)
                .and_then(|bytes| graphics::decode_png(&bytes, Vec::new()))
                .map(|pixels| (frame, pixels));
        }
        let Some((_, pixels)) = &self.decoded else {
            return "nothing: the frame didn't decode".to_owned();
        };
        let (width, height) = (cols as u32 * cell.0, rows as u32 * cell.1);
        let page_top = (top.saturating_sub(1)) as u32 * cell.1;
        let pointer = pointer.map(|(pixels, (x, y))| (pixels, (x, y - page_top as i64)));
        if width == 0 || height == 0 {
            return "nothing: the pane has no pixels to draw in".to_owned();
        }
        if std::env::var_os("TMUX").is_none() {
            let whole = Area { x: 0, y: 0, width, height };
            let Some(image) = encode(pixels, (width, height), whole, page_top, pointer) else {
                return format!("nothing: a {width}x{height} sixel image is too large");
            };
            out.extend_from_slice(b"\x1b7\x1b[?80h");
            out.extend_from_slice(&image);
            out.extend_from_slice(b"\x1b[?80l\x1b8");
            return format!("{width}x{height} as sixel, {} bytes", image.len());
        }
        // tmux has no display mode: it puts every image at the cursor, so
        // each image is placed where it goes. It deletes an image when text
        // is written over any of it, so the page is drawn in pieces around
        // the boxes over it. And it keeps a row free below each image,
        // scrolling the pane to make one, so the page's last row is left out.
        let page = Rect { col: 1, row: top, width: cols, height: rows.saturating_sub(1) };
        let mut sent = 0;
        let mut drawn = 0;
        for piece in pieces(page, holes) {
            let area = Area {
                x: (piece.col - 1) as u32 * cell.0,
                y: (piece.row - top) as u32 * cell.1,
                width: piece.width as u32 * cell.0,
                height: piece.height as u32 * cell.1,
            };
            if let Some(image) = encode(pixels, (width, height), area, 0, pointer) {
                out.extend_from_slice(format!("\x1b7\x1b[{};{}H", piece.row, piece.col).as_bytes());
                out.extend_from_slice(&image);
                out.extend_from_slice(b"\x1b8");
                sent += image.len();
                drawn += 1;
            }
        }
        if drawn == 0 {
            return "nothing: no rows of the page left to draw".to_owned();
        }
        format!("{width}x{height} as sixel in {drawn} piece(s) for tmux, {sent} bytes")
    }

    /// The screen was cleared: nothing kept is known to be on it, and the
    /// next frame is decoded afresh.
    pub fn forget(&mut self) {
        self.decoded = None;
    }
}

/// `pixels` scaled to `width` by `height`, nearest pixel, as one sixel
/// image, what is see-through in it on black: the logo, which is drawn
/// where the cursor is. None for a size no terminal would take.
pub fn image(pixels: &Pixels, width: u32, height: u32) -> Option<Vec<u8>> {
    encode(pixels, (width, height), Area { x: 0, y: 0, width, height }, 0, None)
}

/// A rectangle of the page, in pixels from its top left.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Area {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// The bands of `page`'s rows (in cells) that none of `holes` reaches:
/// tmux deletes an image when text is written on any row it covers, beside
/// it too, so on a box's rows the page can't be shown at all.
fn pieces(page: Rect, holes: &[Rect]) -> Vec<Rect> {
    let (left, right) = (page.col, page.col + page.width);
    let (top, bottom) = (page.row, page.row + page.height);
    // The holes, cut to the page.
    let holes: Vec<(u16, u16, u16, u16)> = holes
        .iter()
        .map(|h| (h.col.max(left), (h.col + h.width).min(right), h.row.max(top), (h.row + h.height).min(bottom)))
        .filter(|(l, r, t, b)| l < r && t < b)
        .collect();
    let mut edges: Vec<u16> = vec![top, bottom];
    edges.extend(holes.iter().flat_map(|(_, _, t, b)| [*t, *b]));
    edges.sort_unstable();
    edges.dedup();
    let mut pieces = Vec::new();
    for band in edges.windows(2) {
        let (from, to) = (band[0], band[1]);
        if !holes.iter().any(|(_, _, t, b)| *t <= from && to <= *b) {
            pieces.push(Rect { col: left, row: from, width: right - left, height: to - from });
        }
    }
    pieces
}

/// `pixels` scaled to `page` (width by height), nearest pixel, as a sixel
/// image of the `area` of it below `above` clear rows, with `over` (pixels
/// with alpha, and where their top left goes on the page) painted on top.
/// None for a size no terminal would take, or an area off the page.
fn encode(
    pixels: &Pixels,
    page: (u32, u32),
    area: Area,
    above: u32,
    over: Option<(&Pixels, (i64, i64))>,
) -> Option<Vec<u8>> {
    let channels = if pixels.alpha { 4 } else { 3 };
    let (page_w, page_h) = page;
    let total = area.height.checked_add(above)?;
    let wide = pixels.width as usize * channels;
    let inside = area.x.checked_add(area.width)? <= page_w && area.y.checked_add(area.height)? <= page_h;
    if !inside || area.width == 0 || area.height == 0 || pixels.width == 0 || pixels.height == 0 {
        return None;
    }
    if area.width > 16_384 || total > 16_384 || pixels.data.len() < wide * pixels.height as usize {
        return None;
    }
    let (width, total) = (area.width as usize, total as usize);

    // Each pixel's colour, laid on black where it is see-through, counted
    // for the palette.
    let mut colours = vec![0u16; width * area.height as usize];
    let mut counts = vec![0u32; 1 << 15];
    let mut sums = vec![[0u64; 3]; 1 << 15];
    for row in 0..area.height as usize {
        let y = area.y as usize + row;
        let from = y * pixels.height as usize / page_h as usize * wide;
        for column in 0..width {
            let x = area.x as usize + column;
            let at = from + x * pixels.width as usize / page_w as usize * channels;
            let alpha = if pixels.alpha { pixels.data[at + 3] as u32 } else { 255 };
            let mut rgb: [u8; 3] = std::array::from_fn(|c| (pixels.data[at + c] as u32 * alpha / 255) as u8);
            if let Some((over, (left, top))) = over {
                let (dx, dy) = (x as i64 - left, y as i64 - top);
                if over.alpha && (0..over.width as i64).contains(&dx) && (0..over.height as i64).contains(&dy) {
                    let at = (dy as usize * over.width as usize + dx as usize) * 4;
                    let a = over.data[at + 3] as u32;
                    for (c, value) in rgb.iter_mut().enumerate() {
                        *value = ((over.data[at + c] as u32 * a + *value as u32 * (255 - a)) / 255) as u8;
                    }
                }
            }
            let bin = bin(rgb);
            colours[row * width + column] = bin as u16;
            counts[bin] += 1;
            for c in 0..3 {
                sums[bin][c] += rgb[c] as u64;
            }
        }
    }
    let (palette, table) = palette(&counts, &sums);
    let mut indices = vec![CLEAR; width * above as usize];
    indices.extend(colours.iter().map(|&bin| table[bin as usize]));

    // Transparent background (P2 = 1), square pixels, then the palette in
    // percent.
    let mut out = format!("\x1bP0;1q\"1;1;{width};{total}");
    for (index, colour) in palette.iter().enumerate() {
        let [r, g, b] = colour.map(|c| (c as u32 * 100 + 127) / 255);
        let _ = write!(out, "#{index};2;{r};{g};{b}");
    }

    // Six rows at a time: for each colour in the band, a row of characters
    // whose bits say which of the six pixels have it. A colour is written
    // only from its first pixel in the band to its last.
    let mut bits = vec![0u8; 256 * width];
    for band in (0..total).step_by(6) {
        let mut span = [(usize::MAX, 0usize); 256];
        for dy in 0..6.min(total - band) {
            for (x, &index) in indices[(band + dy) * width..][..width].iter().enumerate() {
                if index == CLEAR {
                    continue;
                }
                let index = index as usize;
                bits[index * width + x] |= 1 << dy;
                let (first, last) = &mut span[index];
                *first = (*first).min(x);
                *last = (*last).max(x);
            }
        }
        let mut first_colour = true;
        for (index, &(first, last)) in span.iter().enumerate().filter(|(_, (first, _))| *first != usize::MAX) {
            // $ goes back to the start of the band for the next colour.
            if !first_colour {
                out.push('$');
            }
            first_colour = false;
            let _ = write!(out, "#{index}");
            run(&mut out, 0, first);
            let row = &mut bits[index * width..][..width];
            let mut x = first;
            while x <= last {
                let count = row[x..=last].iter().take_while(|&&b| b == row[x]).count();
                run(&mut out, row[x], count);
                x += count;
            }
            row[first..=last].fill(0);
        }
        // - goes down to the next band.
        if band + 6 < total {
            out.push('-');
        }
    }
    out.push_str("\x1b\\");
    Some(out.into_bytes())
}

/// `count` sixels of `bits`, repeated with ! when that is shorter.
fn run(out: &mut String, bits: u8, count: usize) {
    let character = (bits + b'?') as char;
    if count > 3 {
        let _ = write!(out, "!{count}{character}");
    } else {
        out.extend(std::iter::repeat_n(character, count));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(pixels: &Pixels, width: u32, height: u32, above: u32) -> String {
        String::from_utf8(encode(pixels, (width, height), Area { x: 0, y: 0, width, height }, above, None).unwrap())
            .unwrap()
    }

    /// The palette entries in an image, by index, in percent.
    fn entries(out: &str) -> Vec<String> {
        out.split('#').filter(|part| part.contains(";2;")).map(|part| format!("#{part}")).collect()
    }

    #[test]
    fn each_colour_of_a_few_is_its_own() {
        let data = [[0, 0, 0], [255, 255, 255], [255, 0, 0], [16, 32, 200]].concat();
        let out = image(&Pixels { width: 4, height: 1, alpha: false, data }, 4, 1, 0);
        let mut found = entries(&out);
        found.sort();
        assert_eq!(
            found,
            ["#0;2;0;0;0", "#1;2;6;13;78", "#2;2;100;0;0", "#3;2;100;100;100"].map(String::from).to_vec()
        );
    }

    #[test]
    fn many_colours_share_at_most_the_palette() {
        let data: Vec<u8> = (0..64 * 64).flat_map(|i| [(i % 64 * 4) as u8, (i / 64 * 4) as u8, 128]).collect();
        let out = image(&Pixels { width: 64, height: 64, alpha: false, data }, 64, 64, 0);
        let found = entries(&out);
        assert_eq!(found.len(), COLOURS);
        assert!(!found.iter().any(|entry| entry.starts_with("#255;")));
    }

    #[test]
    fn a_band_and_a_part_band() {
        let white = Pixels { width: 4, height: 7, alpha: false, data: vec![255; 4 * 7 * 3] };
        let out = image(&white, 4, 7, 0);
        assert!(out.starts_with("\x1bP0;1q\"1;1;4;7#0;2;100;100;100#0"), "{out:?}");
        // All six rows in the first band, the top one in the second.
        assert!(out.contains("#0!4~-#0!4@"), "{out:?}");
        assert!(out.ends_with("\x1b\\"));
    }

    #[test]
    fn rows_above_are_left_clear() {
        let white = Pixels { width: 2, height: 1, alpha: false, data: vec![255; 6] };
        let out = image(&white, 2, 1, 7);
        // The page's one row is the second row of the second band.
        assert!(out.contains("\"1;1;2;8"), "{out:?}");
        assert!(out.ends_with("-#0AA\x1b\\"), "{out:?}");
    }

    #[test]
    fn a_colour_starts_at_its_first_pixel() {
        // Black, then three white.
        let data = [[0, 0, 0], [255; 3], [255; 3], [255; 3]].concat();
        let out = image(&Pixels { width: 4, height: 1, alpha: false, data }, 4, 1, 0);
        // The white is written from its first pixel: one clear sixel, then three.
        assert!(out.contains("#0@$#1?@@@"), "{out:?}");
    }

    #[test]
    fn scales_to_the_cells_and_lays_alpha_on_black() {
        let pixels = Pixels { width: 2, height: 1, alpha: true, data: vec![255, 0, 0, 255, 255, 255, 255, 0] };
        let out = image(&pixels, 4, 1, 0);
        assert!(out.contains("#0;2;0;0;0#1;2;100;0;0"), "{out:?}");
        assert!(out.contains("#0??@@$#1@@"), "{out:?}");
    }

    #[test]
    fn the_rows_left_out_are_cropped_not_squeezed() {
        // Four rows, black, white, black, white; the top three drawn.
        let data = [[0, 0, 0], [255; 3], [0, 0, 0], [255; 3]].concat();
        let pixels = Pixels { width: 1, height: 4, alpha: false, data };
        let out =
            String::from_utf8(encode(&pixels, (1, 4), Area { x: 0, y: 0, width: 1, height: 3 }, 0, None).unwrap())
                .unwrap();
        assert!(out.contains("\"1;1;1;3"), "{out:?}");
        // Black in rows 0 and 2 (bits 1 + 4), white in row 1; row 3 is gone.
        assert!(out.contains("#0D$#1A\x1b"), "{out:?}");
    }

    #[test]
    fn the_pointer_is_painted_over_the_page_where_it_is() {
        // A white page, 4 by 1, and a 1 by 1 pointer: solid red at x 1,
        // then half see-through at x 3.
        let white = Pixels { width: 4, height: 1, alpha: false, data: vec![255; 12] };
        let red = |a| Pixels { width: 1, height: 1, alpha: true, data: vec![255, 0, 0, a] };
        let solid = red(255);
        let out = String::from_utf8(
            encode(&white, (4, 1), Area { x: 0, y: 0, width: 4, height: 1 }, 0, Some((&solid, (1, 0)))).unwrap(),
        )
        .unwrap();
        let colours = |out: &str| {
            let mut found: Vec<String> = entries(out).iter().map(|e| e.split_once(';').unwrap().1.to_owned()).collect();
            found.sort();
            found
        };
        assert_eq!(colours(&out), ["2;100;0;0", "2;100;100;100"], "{out:?}");
        // Off the page, it is left out.
        let away = String::from_utf8(
            encode(&white, (4, 1), Area { x: 0, y: 0, width: 4, height: 1 }, 0, Some((&solid, (9, 0)))).unwrap(),
        )
        .unwrap();
        assert_eq!(entries(&away).len(), 1, "{away:?}");
        let half = red(128);
        let out = String::from_utf8(
            encode(&white, (4, 1), Area { x: 0, y: 0, width: 4, height: 1 }, 0, Some((&half, (3, 0)))).unwrap(),
        )
        .unwrap();
        assert!(entries(&out).iter().any(|entry| entry.ends_with(";2;100;50;50")), "{out:?}");
    }

    #[test]
    fn an_area_is_cut_from_the_page_where_it_is() {
        // Black, black, white, white; the right half alone is all white.
        let data = [[0, 0, 0], [0, 0, 0], [255; 3], [255; 3]].concat();
        let pixels = Pixels { width: 4, height: 1, alpha: false, data };
        let right = Area { x: 2, y: 0, width: 2, height: 1 };
        let out = String::from_utf8(encode(&pixels, (4, 1), right, 0, None).unwrap()).unwrap();
        assert!(out.starts_with("\x1bP0;1q\"1;1;2;1#0;2;100;100;100"), "{out:?}");
        // A pointer at x 2 of the page is at the start of this area.
        let red = Pixels { width: 1, height: 1, alpha: true, data: vec![255, 0, 0, 255] };
        let out = String::from_utf8(encode(&pixels, (4, 1), right, 0, Some((&red, (2, 0)))).unwrap()).unwrap();
        assert!(entries(&out).iter().any(|entry| entry.ends_with(";2;100;0;0")), "{out:?}");
    }

    #[test]
    fn the_page_is_cut_into_bands_clear_of_the_boxes() {
        let rect = |col, row, width, height| Rect { col, row, width, height };
        let page = rect(1, 2, 80, 20);
        // No boxes: the page whole.
        assert_eq!(pieces(page, &[]), [page]);
        // A box in the middle: the band above and the band below; not its
        // rows, which tmux clears of images when the box is written.
        let help = rect(21, 6, 40, 10);
        assert_eq!(pieces(page, &[help]), [rect(1, 2, 80, 4), rect(1, 16, 80, 6)]);
        // A menu from the bar down, partly off the page: cut to it.
        let menu = rect(60, 1, 30, 8);
        assert_eq!(pieces(page, &[menu]), [rect(1, 9, 80, 13)]);
        // Boxes whose rows overlap, and one further down: the gaps.
        let (a, b, c) = (rect(1, 3, 10, 4), rect(71, 5, 10, 4), rect(71, 12, 10, 2));
        assert_eq!(pieces(page, &[a, b, c]), [rect(1, 2, 80, 1), rect(1, 9, 80, 3), rect(1, 14, 80, 8)]);
        // A box over the whole page leaves nothing.
        assert!(pieces(page, &[rect(1, 1, 80, 24)]).is_empty());
    }

    #[test]
    fn refuses_what_cant_be_drawn() {
        let empty = Pixels { width: 1, height: 1, alpha: false, data: vec![] };
        assert!(encode(&empty, (1, 1), Area { x: 0, y: 0, width: 1, height: 1 }, 0, None).is_none());
        let one = Pixels { width: 1, height: 1, alpha: false, data: vec![0; 3] };
        assert!(encode(&one, (0, 1), Area { x: 0, y: 0, width: 0, height: 1 }, 0, None).is_none());
        assert!(encode(&one, (1, 1), Area { x: 0, y: 0, width: 1, height: 1 }, u32::MAX, None).is_none());
        assert!(encode(&one, (20_000, 1), Area { x: 0, y: 0, width: 20_000, height: 1 }, 0, None).is_none());
        let mut out = Vec::new();
        assert!(SixelPage::default()
            .draw(&mut out, "not base64!", 1, 2, 2, (8, 16), 2, None, &[])
            .starts_with("nothing"));
        // An area off the page.
        let off = Area { x: 1, y: 0, width: 1, height: 1 };
        assert!(encode(&one, (1, 1), off, 0, None).is_none());
        assert!(out.is_empty());
    }
}
