//! How fast frames reach the terminal, measured by asking it.
//!
//! A write returns once the pty has taken the bytes, but between kb and the
//! screen there can be much more: an ssh connection's window, a network, a
//! terminal like Rex that forwards to a client elsewhere and reads the pty
//! only as fast as that client keeps up. Each holds frames that kb thinks
//! are drawn, and over a slow link frames queued up seconds deep: the page
//! showed where it had been, not where it was.
//!
//! So each frame ends with a status request (`CSI 5 n`), which the terminal
//! answers once it has read and acted on everything before it. A new frame
//! waits while earlier ones are unanswered, so at most a frame or two are
//! ever in the way, and the next frame drawn is the latest. The answers'
//! times also say how fast the link is, which sets how many bytes a frame
//! can have and still arrive soon (`budget`).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What to append to a frame to have the terminal say when it got it.
pub const QUERY: &[u8] = b"\x1b[5n";

/// A frame should take no longer than this to cross the link.
const TARGET: Duration = Duration::from_millis(60);
/// No answer to the first request in this long, and the terminal is taken
/// not to answer at all: frames go as they did before. Until a first
/// answer, frames aren't held back for one.
const NO_ANSWER: Duration = Duration::from_secs(3);
/// An answer this late is taken as lost, so a dropped one can't stop
/// drawing for good; two in a row, and the terminal has stopped answering
/// (a multiplexer reattached, say).
const LOST: Duration = Duration::from_secs(5);
/// The least time a frame of a link's base latency takes is the quickest
/// answer in this long.
const BASE_WINDOW: Duration = Duration::from_secs(30);
/// A link this fast, in bytes a second, takes frames as they come: about
/// 30 Mbit/s, where a whole frame crosses in a few tens of ms.
const FAST: f64 = 4_000_000.0;
/// Frames on their way may take this long to clear the link.
const IN_FLIGHT: Duration = Duration::from_millis(120);
/// At most this many frames are on their way at once.
const MAX_WAITING: usize = 4;
/// The part of a slow link a page left alone may use.
const IDLE_SHARE: f64 = 0.25;
/// An answer slower than this, and the terminal is taken to be behind.
const SLOW_ANSWER: Duration = Duration::from_millis(100);
/// The longest a page left alone waits between frames on a slow link.
const IDLE_MAX: Duration = Duration::from_secs(2);
/// A lone request goes when nothing has for this long.
const PING_GAP: Duration = Duration::from_secs(2);
/// Frames smaller than this say little about the link's speed.
const SAMPLE_BYTES: usize = 8 * 1024;
/// How many answers' times the terminal's usual answer time is taken from.
const ANSWER_TIMES: usize = 5;

#[derive(Default)]
pub struct Link {
    /// Frames sent and not yet answered, oldest first: when, and how many
    /// bytes.
    waiting: VecDeque<(Instant, usize)>,
    /// Whether the terminal has ever answered.
    answers: bool,
    /// Gave up on answers: the terminal doesn't send them.
    deaf: bool,
    /// Quickest answers lately, to know the link's latency from its speed.
    quickest: VecDeque<(Instant, Duration)>,
    /// Bytes a second the link carries, once measured.
    rate: Option<f64>,
    /// The last few frames' times from sent to answered, newest last.
    times: VecDeque<Duration>,
    /// When a frame or a lone request last went.
    last_sent: Option<Instant>,
    /// Requests given up as lost, by when: their answers, if they come,
    /// are for no frame now waiting, and are passed over. An answer can't
    /// say which request it is for, so one that hasn't come in `LOST` more
    /// is taken never to come, lest every answer after it be passed over.
    ignore: VecDeque<Instant>,
    /// Requests given up as lost since the last answer.
    lost: usize,
}

impl Link {
    /// Note a frame of `bytes` was sent with `QUERY` after it. Returns
    /// whether to append the query (false for a terminal that doesn't answer).
    pub fn sent(&mut self, bytes: usize, now: Instant) -> bool {
        if self.deaf {
            return false;
        }
        self.waiting.push_back((now, bytes));
        self.last_sent = Some(now);
        true
    }

    /// Whether to send a lone request now, to keep the link's latency
    /// known: frames of a busy page are all big, and show only its speed.
    pub fn ping_due(&self, now: Instant) -> bool {
        !self.deaf && self.waiting.is_empty() && self.last_sent.is_some_and(|at| now - at > PING_GAP)
    }

    /// The terminal answered a status request: the oldest frame waiting
    /// has arrived.
    pub fn answered(&mut self, now: Instant) {
        self.answers = true;
        self.lost = 0;
        if self.deaf {
            // Late, but it answers after all: a first frame over a slow
            // link can take longer than `NO_ANSWER` to cross.
            self.deaf = false;
            crate::trace::event("answer", format_args!("late: asking again"));
        }
        self.ignore.retain(|given_up| now.saturating_duration_since(*given_up) < LOST);
        if self.ignore.pop_front().is_some() {
            return;
        }
        let Some((sent, bytes)) = self.waiting.pop_front() else { return };
        let took = now.saturating_duration_since(sent);
        if self.times.len() == ANSWER_TIMES {
            self.times.pop_front();
        }
        self.times.push_back(took);
        // Small frames show the latency; a big one only bounds it.
        self.quickest.retain(|(at, _)| now - *at < BASE_WINDOW);
        if bytes < SAMPLE_BYTES || self.quickest.is_empty() {
            self.quickest.push_back((now, took));
        }
        let base = self.quickest.iter().map(|(_, t)| *t).min().unwrap_or_default().min(took);
        // What the frame took beyond the link's latency is its bytes going
        // through; one that took no longer is quick, and says the link is
        // at least that fast.
        if bytes >= SAMPLE_BYTES && took > base {
            let moving = (took.saturating_sub(base)).max(Duration::from_millis(4));
            let sample = bytes as f64 / moving.as_secs_f64();
            self.rate = Some(match self.rate {
                Some(rate) if sample < rate => rate * 0.5 + sample * 0.5,
                Some(rate) => rate * 0.7 + sample * 0.3,
                None => sample,
            });
        }
        crate::trace::event(
            "answer",
            format_args!("{:.1}ms\t{bytes} bytes\t{:.0} B/s", took.as_secs_f64() * 1000.0, self.rate.unwrap_or(0.0)),
        );
    }

    /// Whether a new frame can be sent now: none is waiting, or one is and
    /// the link would take it soon after.
    pub fn ready(&mut self, now: Instant) -> bool {
        if self.deaf {
            return true;
        }
        if let Some(&(sent, _)) = self.waiting.front() {
            let waited = now.saturating_duration_since(sent);
            if !self.answers {
                if waited > NO_ANSWER {
                    self.stop_asking("the terminal doesn't answer status requests", now);
                }
                return true;
            }
            if waited > LOST {
                // What is waiting is all as good as lost: its answers, if
                // they come, are for frames gone, not those sent next.
                self.ignore.extend(std::iter::repeat_n(now, self.waiting.len()));
                self.waiting.clear();
                self.lost += 1;
                crate::trace::event("answer", format_args!("lost"));
                if self.lost >= 2 {
                    self.stop_asking("the terminal stopped answering status requests", now);
                }
                return true;
            }
        }
        // Frames on their way that the link clears in `TARGET`: enough to
        // keep a link with latency busy, too few to stand in the way of the
        // next. Until its speed is known, two.
        let bytes: usize = self.waiting.iter().map(|(_, bytes)| bytes).sum();
        match self.rate {
            _ if self.waiting.is_empty() => true,
            _ if self.waiting.len() >= MAX_WAITING => false,
            Some(rate) if rate >= FAST => true,
            Some(rate) => (bytes as f64 / rate) < IN_FLIGHT.as_secs_f64(),
            None => self.waiting.len() < 2,
        }
    }

    /// The least time between frames while the page is left alone, for a
    /// frame of `bytes`: a page that animates by itself takes at most a
    /// quarter of a slow link, leaving the rest for what the user does.
    ///
    /// A terminal slow to answer, whatever the frames' size (by file only
    /// names cross the pty, and the terminal reads the pixels itself), gets
    /// a frame at most every four of its usual answer times: the median of
    /// the last few, so that one slow answer (a big frame to decode, a
    /// pause in the terminal) doesn't slow an animation for long.
    pub fn idle_gap(&self, bytes: usize) -> Duration {
        let by_answer =
            self.usual_answer().filter(|usual| *usual > SLOW_ANSWER).map_or(Duration::ZERO, |usual| usual * 4);
        self.share_gap(bytes).max(by_answer).min(IDLE_MAX)
    }

    /// The median of the last few answers' times, the lower of the two
    /// middle ones when there are an even number.
    fn usual_answer(&self) -> Option<Duration> {
        let mut times: Vec<Duration> = self.times.iter().copied().collect();
        times.sort();
        times.get(times.len().checked_sub(1)? / 2).copied()
    }

    /// About how long the terminal takes to answer for everything sent so
    /// far: its latency, and the bytes on their way at the link's speed.
    pub fn drain_time(&self) -> Duration {
        let latency = self.quickest.iter().map(|(_, t)| *t).min().unwrap_or_default();
        let bytes: usize = self.waiting.iter().map(|(_, bytes)| bytes).sum();
        let moving = self.rate.map_or(Duration::ZERO, |rate| Duration::from_secs_f64(bytes as f64 / rate));
        latency * 2 + moving
    }

    /// The least time between draws of `bytes` for them to take no more
    /// than a quarter of a slow link: for an animation, and for sharpening.
    pub fn share_gap(&self, bytes: usize) -> Duration {
        match self.budget() {
            Some(_) => {
                Duration::from_secs_f64(bytes as f64 / (self.rate.unwrap_or(f64::MAX) * IDLE_SHARE)).min(IDLE_MAX)
            }
            None => Duration::ZERO,
        }
    }

    fn stop_asking(&mut self, why: &str, now: Instant) {
        self.deaf = true;
        // Should their answers come after all, they are for no frame.
        self.ignore.extend(std::iter::repeat_n(now, self.waiting.len()));
        self.waiting.clear();
        crate::trace::event("answer", format_args!("none: {why}"));
    }

    /// The terminal was lent to another program (an editor), which has
    /// read or will read any answers still to come: nothing is waiting.
    pub fn forget(&mut self) {
        self.waiting.clear();
        self.ignore.clear();
    }

    /// When a frame waiting would be taken as lost or the terminal as
    /// deaf, to wake then.
    pub fn next_due(&self) -> Option<Instant> {
        let (sent, _) = self.waiting.front()?;
        Some(*sent + if self.answers { LOST } else { NO_ANSWER })
    }

    /// The most bytes a frame should have to cross the link in `TARGET`,
    /// once the link has been seen to be slow; None while it keeps up.
    pub fn budget(&self) -> Option<usize> {
        let rate = self.rate.filter(|&rate| rate < FAST)?;
        Some((rate * TARGET.as_secs_f64()) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn waits_for_the_answer() {
        let (mut link, start) = (Link::default(), Instant::now());
        link.sent(500, start);
        link.answered(start + ms(5));
        // Speed unknown: two may be on their way, not three.
        assert!(link.ready(start + ms(10)));
        assert!(link.sent(100_000, start + ms(10)));
        assert!(link.ready(start + ms(10)));
        link.sent(100_000, start + ms(10));
        assert!(!link.ready(start + ms(20)));
        link.answered(start + ms(30));
        link.answered(start + ms(40));
        assert!(link.ready(start + ms(40)));
    }

    #[test]
    fn a_terminal_that_never_answers_is_left_alone() {
        let (mut link, start) = (Link::default(), Instant::now());
        // Until it first answers, frames aren't held back.
        for n in 0..5 {
            link.sent(1000, start + ms(n));
            assert!(link.ready(start + ms(n + 1)));
        }
        assert!(link.ready(start + NO_ANSWER + ms(1)));
        assert!(!link.sent(1000, start + NO_ANSWER + ms(2)));
        assert!(link.ready(start + NO_ANSWER + ms(3)));
    }

    #[test]
    fn a_lost_answer_is_passed_over_and_two_stop_the_asking() {
        let (mut link, start) = (Link::default(), Instant::now());
        link.sent(500, start);
        link.answered(start + ms(30));
        // Two frames go; neither is answered in time.
        link.sent(20_000, start + ms(100));
        link.sent(20_000, start + ms(110));
        assert!(!link.ready(start + ms(200)));
        assert!(link.ready(start + ms(100) + LOST + ms(1)));
        assert!(link.waiting.is_empty());
        // Their answers come late: they aren't taken as the next frame's.
        let at = start + ms(100) + LOST + ms(10);
        link.sent(20_000, at);
        link.answered(at + ms(5));
        link.answered(at + ms(6));
        assert_eq!(link.waiting.len(), 1);
        link.answered(at + ms(200));
        assert!(link.waiting.is_empty());
        assert_eq!(link.times.back(), Some(&ms(200)));
        // Then it stops answering: lost twice running, it isn't asked.
        let at = at + ms(300);
        link.sent(1000, at);
        assert!(link.ready(at + LOST + ms(1)));
        let at = at + LOST + ms(2);
        link.sent(1000, at);
        assert!(link.ready(at + LOST + ms(1)));
        assert!(!link.sent(1000, at + LOST + ms(2)));
    }

    #[test]
    fn lending_the_terminal_forgets_what_waits() {
        let (mut link, start) = (Link::default(), Instant::now());
        link.sent(500, start);
        link.answered(start + ms(30));
        link.sent(500, start + ms(40));
        link.forget();
        assert!(link.ready(start + ms(41)));
        // An answer that comes anyway is for nothing.
        link.answered(start + ms(50));
        assert_eq!(link.times.back(), Some(&ms(30)));
    }

    #[test]
    fn a_slow_link_gets_a_budget() {
        let (mut link, start) = (Link::default(), Instant::now());
        // A small frame shows the latency: 30 ms.
        link.sent(500, start);
        link.answered(start + ms(30));
        assert_eq!(link.budget(), None);
        // 250 KB a second: 100 KB takes 400 ms beyond the latency.
        let at = start + ms(100);
        link.sent(100_000, at);
        link.answered(at + ms(430));
        let budget = link.budget().unwrap();
        assert!((14_000..16_000).contains(&budget), "{budget}");
        // Another the same: the terminal usually takes 430 ms to answer. A
        // quarter of 250 KB a second would be a 25 KB frame every 400 ms,
        // but that is every four of its answers' times.
        let at = at + ms(500);
        link.sent(100_000, at);
        link.answered(at + ms(430));
        assert_eq!(link.idle_gap(25_000), ms(1720));
        assert_eq!(link.idle_gap(1_000_000), IDLE_MAX);
        // One frame waiting that takes long: no second.
        let at = at + ms(500);
        link.sent(100_000, at);
        assert!(!link.ready(at + ms(1)));
    }

    #[test]
    fn a_fast_link_has_no_budget() {
        let (mut link, start) = (Link::default(), Instant::now());
        for n in 0..5 {
            let at = start + ms(n * 20);
            link.sent(400_000, at);
            link.answered(at + ms(3));
        }
        assert_eq!(link.budget(), None);
        assert_eq!(link.idle_gap(400_000), Duration::ZERO);
        // One slow answer (a big frame to decode, say) changes nothing.
        let at = start + ms(200);
        link.sent(300, at);
        link.answered(at + ms(300));
        assert_eq!(link.idle_gap(300), Duration::ZERO);
        // Small frames, but the terminal usually takes 300 ms to answer.
        for n in 1..3 {
            let at = start + ms(200 + n * 400);
            link.sent(300, at);
            link.answered(at + ms(300));
        }
        assert_eq!(link.idle_gap(300), ms(1200));
    }

    #[test]
    fn a_first_answer_slower_than_no_answer_starts_the_asking_again() {
        let (mut link, start) = (Link::default(), Instant::now());
        // A big first frame over a slow link: no answer within NO_ANSWER.
        link.sent(1_000_000, start);
        assert!(link.ready(start + NO_ANSWER + ms(1)));
        assert!(!link.sent(1000, start + NO_ANSWER + ms(2)));
        // Its answer comes after all: the terminal is asked again, and the
        // late answer is for no frame sent since.
        link.answered(start + ms(8000));
        assert!(link.sent(1000, start + ms(8100)));
        assert_eq!(link.waiting.len(), 1);
        link.answered(start + ms(8130));
        assert!(link.waiting.is_empty());
        assert_eq!(link.times.back(), Some(&ms(30)));
    }

    #[test]
    fn answers_that_never_come_are_not_waited_for_forever() {
        let (mut link, start) = (Link::default(), Instant::now());
        link.sent(500, start);
        link.answered(start + ms(30));
        // Two frames go, and their answers are lost for good.
        link.sent(20_000, start + ms(100));
        link.sent(20_000, start + ms(110));
        let given_up = start + ms(100) + LOST + ms(1);
        assert!(link.ready(given_up));
        // Long after, a frame is answered: the answer is its own, not
        // taken for one of those lost.
        let at = given_up + LOST + ms(10);
        link.sent(500, at);
        link.answered(at + ms(40));
        assert!(link.waiting.is_empty());
        assert_eq!(link.times.back(), Some(&ms(40)));
    }
}
