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
//! ever in the way, and the next frame drawn is the latest.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What to append to a frame to have the terminal say when it got it.
pub const QUERY: &[u8] = b"\x1b[5n";

/// No answer to the first request in this long, and the terminal is taken
/// not to answer at all: frames go as they did before. Until a first
/// answer, frames aren't held back for one.
const NO_ANSWER: Duration = Duration::from_secs(3);
/// An answer this late is taken as lost, so a dropped one can't stop
/// drawing for good; two in a row, and the terminal has stopped answering
/// (a multiplexer reattached, say).
const LOST: Duration = Duration::from_secs(5);
/// An answer usually slower than this, and the terminal is taken to be
/// behind: one frame at a time goes, not two, and a page left alone is
/// drawn less often.
const SLOW_ANSWER: Duration = Duration::from_millis(100);
/// How many answers' times the terminal's usual answer time is taken from.
const ANSWER_TIMES: usize = 5;
/// The longest a page left alone waits between frames on a slow link.
const IDLE_MAX: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Link {
    /// When each frame sent and not yet answered went, oldest first.
    waiting: VecDeque<Instant>,
    /// Whether the terminal has ever answered.
    answers: bool,
    /// Gave up on answers: the terminal doesn't send them.
    deaf: bool,
    /// The last few frames' times from sent to answered, newest last.
    times: VecDeque<Duration>,
    /// Requests given up as lost, by when: their answers, if they come,
    /// are for no frame now waiting, and are passed over. An answer can't
    /// say which request it is for, so one that hasn't come in `LOST` more
    /// is taken never to come, lest every answer after it be passed over.
    ignore: VecDeque<Instant>,
    /// Requests given up as lost since the last answer.
    lost: usize,
}

impl Link {
    /// Note a frame was sent. Returns whether to append `QUERY` to it
    /// (false for a terminal that doesn't answer).
    pub fn sent(&mut self, now: Instant) -> bool {
        if self.deaf {
            return false;
        }
        self.waiting.push_back(now);
        true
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
        let Some(sent) = self.waiting.pop_front() else { return };
        let took = now.saturating_duration_since(sent);
        if self.times.len() == ANSWER_TIMES {
            self.times.pop_front();
        }
        self.times.push_back(took);
        crate::trace::event("answer", format_args!("{:.1}ms", took.as_secs_f64() * 1000.0));
    }

    /// Whether a new frame can be sent now: none is waiting, or one is and
    /// the terminal usually answers quickly, so a second keeps it busy
    /// without standing in the way of the next.
    pub fn ready(&mut self, now: Instant) -> bool {
        if self.deaf {
            return true;
        }
        let Some(&sent) = self.waiting.front() else { return true };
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
        let slow = self.usual_answer().is_some_and(|usual| usual > SLOW_ANSWER);
        self.waiting.len() < if slow { 1 } else { 2 }
    }

    /// The least time between frames while the page is left alone. A
    /// terminal slow to answer, because the link is slow or it takes long
    /// to draw, gets a frame at most every four of its usual answer times,
    /// leaving the rest for what the user does.
    pub fn idle_gap(&self) -> Duration {
        let usual = self.usual_answer().filter(|usual| *usual > SLOW_ANSWER);
        usual.map_or(Duration::ZERO, |usual| (usual * 4).min(IDLE_MAX))
    }

    /// The median of the last few answers' times, the lower of the two
    /// middle ones when there are an even number: one slow answer (a big
    /// frame to decode, a pause in the terminal) doesn't count for long.
    fn usual_answer(&self) -> Option<Duration> {
        let mut times: Vec<Duration> = self.times.iter().copied().collect();
        times.sort();
        times.get(times.len().checked_sub(1)? / 2).copied()
    }

    /// About how long the terminal will take to answer for the frames on
    /// their way.
    pub fn drain_time(&self) -> Duration {
        let usual = self.usual_answer().unwrap_or_default();
        usual * self.waiting.len().max(1) as u32
    }

    fn stop_asking(&mut self, why: &str, now: Instant) {
        self.deaf = true;
        // Should their answers come after all, they are for no frame.
        self.ignore.extend(std::iter::repeat_n(now, self.waiting.len()));
        self.waiting.clear();
        crate::trace::event("answer", format_args!("none: {why}"));
    }

    /// How many frames are on their way, their answers still to come.
    pub fn waiting(&self) -> usize {
        self.waiting.len()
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
        let sent = self.waiting.front()?;
        Some(*sent + if self.answers { LOST } else { NO_ANSWER })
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
        link.sent(start);
        link.answered(start + ms(5));
        // A quick terminal: two may be on their way, not three.
        assert!(link.ready(start + ms(10)));
        assert!(link.sent(start + ms(10)));
        assert!(link.ready(start + ms(10)));
        link.sent(start + ms(10));
        assert!(!link.ready(start + ms(20)));
        link.answered(start + ms(30));
        link.answered(start + ms(40));
        assert!(link.ready(start + ms(40)));
    }

    #[test]
    fn a_slow_terminal_takes_one_frame_at_a_time() {
        let (mut link, start) = (Link::default(), Instant::now());
        for n in 0..3 {
            let at = start + ms(n * 1000);
            link.sent(at);
            link.answered(at + ms(400));
        }
        link.sent(start + ms(5000));
        assert!(!link.ready(start + ms(5001)));
        // A page left alone gets a frame every four answers' times.
        assert_eq!(link.idle_gap(), ms(1600));
        assert_eq!(link.drain_time(), ms(400));
    }

    #[test]
    fn a_terminal_that_never_answers_is_left_alone() {
        let (mut link, start) = (Link::default(), Instant::now());
        // Until it first answers, frames aren't held back.
        for n in 0..5 {
            link.sent(start + ms(n));
            assert!(link.ready(start + ms(n + 1)));
        }
        assert!(link.ready(start + NO_ANSWER + ms(1)));
        assert!(!link.sent(start + NO_ANSWER + ms(2)));
        assert!(link.ready(start + NO_ANSWER + ms(3)));
    }

    #[test]
    fn a_first_answer_slower_than_no_answer_starts_the_asking_again() {
        let (mut link, start) = (Link::default(), Instant::now());
        // A big first frame over a slow link: no answer within NO_ANSWER.
        link.sent(start);
        assert!(link.ready(start + NO_ANSWER + ms(1)));
        assert!(!link.sent(start + NO_ANSWER + ms(2)));
        // Its answer comes after all: the terminal is asked again, and the
        // late answer is for no frame sent since.
        link.answered(start + ms(6000));
        assert!(link.sent(start + ms(6100)));
        assert_eq!(link.waiting.len(), 1);
        link.answered(start + ms(6130));
        assert!(link.waiting.is_empty());
        assert_eq!(link.times.back(), Some(&ms(30)));
    }

    #[test]
    fn a_lost_answer_is_passed_over_and_two_stop_the_asking() {
        let (mut link, start) = (Link::default(), Instant::now());
        link.sent(start);
        link.answered(start + ms(30));
        // Two frames go; neither is answered in time.
        link.sent(start + ms(100));
        link.sent(start + ms(110));
        assert!(!link.ready(start + ms(200)));
        assert!(link.ready(start + ms(100) + LOST + ms(1)));
        assert!(link.waiting.is_empty());
        // Their answers come late: they aren't taken as the next frame's.
        let at = start + ms(100) + LOST + ms(10);
        link.sent(at);
        link.answered(at + ms(5));
        link.answered(at + ms(6));
        assert_eq!(link.waiting.len(), 1);
        link.answered(at + ms(200));
        assert!(link.waiting.is_empty());
        assert_eq!(link.times.back(), Some(&ms(200)));
        // Then it stops answering: lost twice running, it isn't asked.
        let at = at + ms(300);
        link.sent(at);
        assert!(link.ready(at + LOST + ms(1)));
        let at = at + LOST + ms(2);
        link.sent(at);
        assert!(link.ready(at + LOST + ms(1)));
        assert!(!link.sent(at + LOST + ms(2)));
    }

    #[test]
    fn answers_that_never_come_are_not_waited_for_forever() {
        let (mut link, start) = (Link::default(), Instant::now());
        link.sent(start);
        link.answered(start + ms(30));
        // Two frames go, and their answers are lost for good.
        link.sent(start + ms(100));
        link.sent(start + ms(110));
        let given_up = start + ms(100) + LOST + ms(1);
        assert!(link.ready(given_up));
        // Long after, a frame is answered: the answer is its own, not
        // taken for one of those lost.
        let at = given_up + LOST + ms(10);
        link.sent(at);
        link.answered(at + ms(40));
        assert!(link.waiting.is_empty());
        assert_eq!(link.times.back(), Some(&ms(40)));
    }

    #[test]
    fn lending_the_terminal_forgets_what_waits() {
        let (mut link, start) = (Link::default(), Instant::now());
        link.sent(start);
        link.answered(start + ms(30));
        link.sent(start + ms(40));
        link.forget();
        assert!(link.ready(start + ms(41)));
        // An answer that comes anyway is for nothing.
        link.answered(start + ms(50));
        assert_eq!(link.times.back(), Some(&ms(30)));
    }

    #[test]
    fn one_slow_answer_changes_nothing() {
        let (mut link, start) = (Link::default(), Instant::now());
        for n in 0..4 {
            let at = start + ms(n * 20);
            link.sent(at);
            link.answered(at + ms(3));
        }
        let at = start + ms(200);
        link.sent(at);
        link.answered(at + ms(300));
        assert_eq!(link.idle_gap(), Duration::ZERO);
        assert!(link.ready(at + ms(301)));
    }
}
