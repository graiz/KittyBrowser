//! The logo shown in the middle of a black pane until the first page is
//! drawn, with a light travelling round its ring, as Internet Explorer's
//! logo spun while it loaded. It is a kitty image where the terminal draws
//! those, and a sixel image where it draws sixel instead.

use crate::term::graphics::{self, Pixels};
use crate::term::sixel;
use std::time::{Duration, Instant};

const LOGO: &[u8] = include_bytes!("../assets/logo.png");

/// The image id the logo is drawn under.
const ID: u32 = 3;
/// Frames in one trip round the ring.
const FRAMES: usize = 48;
/// The time between frames while a page loads. With none loading the logo
/// holds still, a home screen that costs nothing.
pub const FRAME_GAP: Duration = Duration::from_millis(60);
/// In sixel every other frame is drawn, so the light goes round as fast with
/// half as much sent: a sixel frame is the whole logo again, in text.
const SIXEL_STEP: usize = 2;

/// The logo is drawn from assets/logo.svg, whose viewBox starts here and is
/// this wide; logo.png is rendered from it with
/// `rsvg-convert -w 570 logo.svg | magick - PNG32:logo.png`.
const SVG_ORIGIN: (f64, f64) = (15.0, 60.0);
const SVG_WIDTH: f64 = 380.0;
/// The ring in the SVG: centre, half widths and tilt in degrees.
const RING: (f64, f64, f64, f64, f64) = (197.0, 212.0, 152.0, 38.0, -15.0);
/// The sphere the ring goes behind: centre and radius.
const SPHERE: (f64, f64, f64) = (205.0, 225.0, 100.0);
/// The pane's background while the logo shows: the logo's own black.
const BLACK: &str = "\x1b[0;48;2;0;0;0m";

pub struct Splash {
    /// The logo as drawn, without the light: shown at rest.
    logo: Pixels,
    frames: Vec<Pixels>,
    next: usize,
    last: Option<Instant>,
    /// Whether the frame on screen is the still one.
    still: bool,
    /// Drawn as a sixel image: the terminal has no kitty graphics.
    sixel: bool,
    /// In sixel, the pane the black was painted for, in cells and their
    /// size: it is painted once, not under each frame, since writing over
    /// a sixel image takes it off the screen.
    painted: Option<(u16, u16, (u32, u32))>,
    /// In sixel, the frames as sixel images of the size in pixels given
    /// first, each made when first drawn and kept: making one costs more
    /// than sending it. The last is the logo at rest.
    encoded: ((u32, u32), Vec<Option<Vec<u8>>>),
}

impl Splash {
    /// The logo, to be drawn as a sixel image if `sixel`, as a kitty image
    /// otherwise.
    pub fn new(sixel: bool) -> Option<Splash> {
        let logo = graphics::decode_png(LOGO, Vec::new()).filter(|logo| logo.alpha)?;
        let frames = (0..FRAMES).map(|n| frame(&logo, n)).collect();
        Some(Splash {
            logo,
            frames,
            next: 0,
            last: None,
            still: false,
            sixel,
            painted: None,
            encoded: ((0, 0), Vec::new()),
        })
    }

    /// Whether it is time for the next frame: while `loading`, one each
    /// FRAME_GAP; otherwise only to come to rest.
    #[cfg(test)]
    pub fn due(&self, loading: bool) -> bool {
        self.wait(loading).is_some_and(|wait| wait.is_zero())
    }

    /// How long until the next frame is due, if one will be.
    pub fn wait(&self, loading: bool) -> Option<Duration> {
        match self.last {
            None => Some(Duration::ZERO),
            Some(_) if !loading => (!self.still).then_some(Duration::ZERO),
            Some(last) => Some(self.gap().saturating_sub(last.elapsed())),
        }
    }

    /// The time between frames while a page loads.
    fn gap(&self) -> Duration {
        if self.sixel {
            FRAME_GAP * SIXEL_STEP as u32
        } else {
            FRAME_GAP
        }
    }

    /// Append the escapes that draw the next frame in the middle of a
    /// `cols` x `rows` area of `cell`-pixel cells whose top row is `top`.
    /// As a kitty image it needs a terminal that reads files. The light
    /// travels round the ring while `loading`, and rests otherwise.
    pub fn draw(&mut self, out: &mut Vec<u8>, cols: u16, rows: u16, cell: (u32, u32), top: u16, loading: bool) {
        let shown = if loading { self.next } else { FRAMES };
        let pixels = if loading { &self.frames[self.next] } else { &self.logo };
        if loading {
            self.next = (self.next + if self.sixel { SIXEL_STEP } else { 1 }) % FRAMES;
        }
        self.still = !loading;
        self.last = Some(Instant::now());

        // Two fifths of the smaller side, and never larger than the logo
        // itself shown at twice its size.
        let space = (cols as f64 * cell.0 as f64).min(rows as f64 * cell.1 as f64);
        let size = (space * 0.4).min(pixels.width as f64 * 2.0);
        let width = ((size / cell.0 as f64).round() as u16).clamp(1, cols);
        let height =
            ((size * pixels.height as f64 / pixels.width as f64 / cell.1 as f64).round() as u16).clamp(1, rows);
        let (col, row) = ((cols - width) / 2 + 1, top + (rows - height) / 2);

        if self.sixel {
            let place = (cols, rows, cell);
            if self.painted != Some(place) {
                self.painted = Some(place);
                paint_black(out, cols, rows, top);
            }
            let size = (width as u32 * cell.0, height as u32 * cell.1);
            if self.encoded.0 != size {
                self.encoded = (size, vec![None; FRAMES + 1]);
            }
            let image = &mut self.encoded.1[shown];
            if image.is_none() {
                *image = sixel::image(pixels, size.0, size.1);
            }
            // A sixel image goes where the cursor is, and one that reaches
            // the screen's last row scrolls it: in a pane too low for the
            // logo to end above that row, only the black is shown.
            if let Some(image) = image.as_ref().filter(|_| height < rows) {
                out.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
                out.extend_from_slice(image);
            }
            return;
        }

        // Paint the pane black around the logo.
        paint_black(out, cols, rows, top);

        if let Ok(path) = graphics::write_frame(&pixels.data) {
            out.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
            graphics::put_image_file(out, &path, pixels, ID, width, height);
        }
    }

    /// Draw a frame at the next chance, still or not: something covered or
    /// uncovered the logo.
    pub fn again(&mut self) {
        self.last = None;
        self.painted = None;
    }

    /// Append the escape that takes the logo away, leaving its black: as a
    /// kitty image it is above the text, so it would cover a box drawn over
    /// it. A sixel image is in the cells, and the box is drawn over it. The
    /// logo is then left alone until `again`, or while `loading` until the
    /// next frame would be due, when this is called again.
    pub fn hide(&mut self, out: &mut Vec<u8>, loading: bool) {
        if !self.sixel {
            out.extend_from_slice(format!("\x1b_Ga=d,d=I,i={ID},q=2\x1b\\").as_bytes());
        }
        self.still = !loading;
        self.last = Some(Instant::now());
    }

    /// Append the escapes that remove the logo and its black, from the row
    /// `top` down. The page is drawn under cells with a colour of their own,
    /// so they must go before it can show.
    pub fn remove(&self, out: &mut Vec<u8>, top: u16) {
        if !self.sixel {
            out.extend_from_slice(format!("\x1b_Ga=d,d=I,i={ID},q=2\x1b\\").as_bytes());
        }
        // In sixel the logo is in the cells, and goes with them.
        out.extend_from_slice(format!("\x1b[0m\x1b[{top};1H\x1b[J").as_bytes());
    }
}

/// Append the escapes that paint `rows` rows of `cols` cells black, from
/// the row `top` down.
fn paint_black(out: &mut Vec<u8>, cols: u16, rows: u16, top: u16) {
    let blank = " ".repeat(cols as usize);
    for line in top..top + rows {
        out.extend_from_slice(format!("\x1b[{line};1H{BLACK}{blank}").as_bytes());
    }
    out.extend_from_slice(b"\x1b[0m");
}

/// Where the light is at `turn` (0 to 1 round the ring), in SVG units, and
/// whether that part of the ring is hidden behind the sphere.
fn on_ring(turn: f64) -> (f64, f64, bool) {
    let (cx, cy, a, b, tilt) = RING;
    let angle = turn * std::f64::consts::TAU;
    let (x, y) = (a * angle.cos(), b * angle.sin());
    let tilt = tilt.to_radians();
    let (px, py) = (cx + x * tilt.cos() - y * tilt.sin(), cy + x * tilt.sin() + y * tilt.cos());
    // The far half of the ring is the upper one; where it crosses the
    // sphere it is behind it.
    let (sx, sy, r) = SPHERE;
    let hidden = angle.sin() < 0.0 && (px - sx).hypot(py - sy) < r * 0.92;
    (px, py, hidden)
}

/// The logo with the light `n` steps round the ring, trailing a short tail.
fn frame(logo: &Pixels, n: usize) -> Pixels {
    let mut pixels = Pixels { width: logo.width, height: logo.height, alpha: true, data: logo.data.clone() };
    for (step, strength) in [(0.0, 1.0), (0.012, 0.55), (0.024, 0.3), (0.036, 0.15)] {
        let turn = n as f64 / FRAMES as f64 - step;
        let (x, y, hidden) = on_ring(turn.rem_euclid(1.0));
        let strength = if hidden { strength * 0.12 } else { strength };
        let scale = logo.width as f64 / SVG_WIDTH;
        glow(&mut pixels, (x - SVG_ORIGIN.0) * scale, (y - SVG_ORIGIN.1) * scale, scale, strength);
    }
    pixels
}

/// Add a soft white-violet light at (`x`, `y`), sized for a logo drawn at
/// `scale` pixels per SVG unit.
fn glow(pixels: &mut Pixels, x: f64, y: f64, scale: f64, strength: f64) {
    let radius = 16.0 * scale;
    let (width, height) = (pixels.width as i64, pixels.height as i64);
    let reach = (radius * 2.5) as i64;
    for py in (y as i64 - reach).max(0)..(y as i64 + reach).min(height) {
        for px in (x as i64 - reach).max(0)..(x as i64 + reach).min(width) {
            let d = ((px as f64 - x).powi(2) + (py as f64 - y).powi(2)) / (radius * radius);
            let light = strength * ((-d * 2.0).exp() + 0.6 * (-d * 8.0).exp());
            if light < 0.004 {
                continue;
            }
            let at = (py * width + px) as usize * 4;
            let rgba = &mut pixels.data[at..at + 4];
            for (channel, tint) in rgba[..3].iter_mut().zip([235.0, 220.0, 255.0]) {
                *channel = (*channel as f64 + tint * light).min(255.0) as u8;
            }
            rgba[3] = rgba[3].max((light * 255.0).min(255.0) as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spins_only_while_loading() {
        let splash = |last: Option<Instant>, still: bool| Splash {
            logo: Pixels { width: 0, height: 0, alpha: true, data: Vec::new() },
            frames: Vec::new(),
            next: 0,
            last,
            still,
            sixel: false,
            painted: None,
            encoded: ((0, 0), Vec::new()),
        };
        // The first frame is drawn either way.
        assert!(splash(None, false).due(false) && splash(None, false).due(true));
        // At rest with nothing loading: nothing more to draw, nor to wake for.
        let rest = splash(Some(Instant::now()), true);
        assert!(!rest.due(false) && rest.wait(false).is_none());
        // Loading: the next frame a gap after the last.
        let gap = rest.wait(true).unwrap();
        assert!(gap > Duration::ZERO && gap <= FRAME_GAP);
        let late = splash(Instant::now().checked_sub(FRAME_GAP), false);
        assert!(late.due(true));
        // Loading done mid-trip: one more frame, the still one, at once.
        let moving = splash(Some(Instant::now()), false);
        assert!(moving.due(false));
    }

    #[test]
    fn in_sixel_the_black_is_painted_once_and_each_frame_is_made_once() {
        let mut splash = Splash::new(true).expect("the logo is an RGBA PNG");
        let mut first = Vec::new();
        splash.draw(&mut first, 80, 24, (10, 20), 2, true);
        let first = String::from_utf8_lossy(&first).into_owned();
        // Black cells, then a sixel image at the cursor, and no kitty escape.
        assert!(first.contains(BLACK) && first.contains("\x1bP") && !first.contains("\x1b_G"), "{first:?}");
        assert_eq!(splash.next, SIXEL_STEP);
        let mut second = Vec::new();
        splash.draw(&mut second, 80, 24, (10, 20), 2, true);
        let second = String::from_utf8_lossy(&second).into_owned();
        assert!(!second.contains(BLACK) && second.contains("\x1bP"), "{second:?}");
        assert_eq!(splash.encoded.1.iter().flatten().count(), 2);
        // Another size of pane: the black again, and the frames anew.
        splash.draw(&mut Vec::new(), 100, 30, (10, 20), 2, false);
        assert_eq!(splash.encoded.1.iter().flatten().count(), 1);
        assert_eq!(splash.painted, Some((100, 30, (10, 20))));
        // A pane of one row: the image would scroll the screen, so none.
        let mut low = Vec::new();
        splash.draw(&mut low, 80, 1, (10, 20), 2, true);
        let low = String::from_utf8_lossy(&low).into_owned();
        assert!(low.contains(BLACK) && !low.contains("\x1bP"), "{low:?}");
        // Something covered it: all of it is drawn again.
        splash.again();
        assert!(splash.painted.is_none() && splash.due(false));
        // Taking it away sends nothing kitty's either.
        let mut gone = Vec::new();
        splash.remove(&mut gone, 2);
        assert_eq!(gone, b"\x1b[0m\x1b[2;1H\x1b[J");
    }

    #[test]
    fn a_hidden_logo_waits_as_a_drawn_one_does() {
        for sixel in [false, true] {
            let mut splash = Splash::new(sixel).expect("the logo is an RGBA PNG");
            let mut out = Vec::new();
            splash.hide(&mut out, false);
            assert_eq!(out.is_empty(), sixel);
            // Nothing loading: nothing to wake for until it is shown again.
            assert!(splash.wait(false).is_none());
            splash.hide(&mut out, true);
            assert!(splash.wait(true).is_some_and(|wait| !wait.is_zero()));
            splash.again();
            assert!(splash.due(false));
        }
    }

    #[test]
    fn logo_decodes_and_the_light_moves() {
        let splash = Splash::new(false).expect("the logo is an RGBA PNG");
        assert_eq!(splash.frames.len(), FRAMES);
        assert_ne!(splash.frames[0].data, splash.frames[FRAMES / 2].data);
        // The near half of the ring is in front, the far half partly behind.
        assert!(!on_ring(0.25).2);
        assert!(on_ring(0.75).2);
    }
}
