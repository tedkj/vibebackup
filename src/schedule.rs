//! When a job runs. Pure: a schedule, a zone and a moment in, the next moment out. Intervals
//! count real elapsed time from the last run's start (an hourly job keeps its minute); a daily
//! job runs at a local wall time, DST included. Missed runs (the PC asleep or off) are caught up
//! once, a minute after the app notices, never once per miss.

use crate::time::Zone;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schedule {
    Every { minutes: u32 },
    /// Local time of day, in minutes after midnight.
    Daily { minute: u32 },
    Manual,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule::Every { minutes: 60 }
    }
}

/// The choices the job form offers, in its order. Daily's time is a field of its own.
pub const INTERVALS: [u32; 5] = [15, 30, 60, 120, 360];

/// After a missed run (or at start-up), how long the app lets the PC settle (network, drives)
/// before it catches up.
pub const CATCH_UP_DELAY: i64 = 60;
/// The scheduler ticks every 30 s; a gap longer than this between ticks means the PC slept.
pub const WAKE_GAP: i64 = 120;
/// A destination that is not there (USB unplugged, NAS off) is looked for again this often.
pub const WAIT_RETRY: i64 = 120;
/// A failed run is tried again after this long, or sooner if the schedule is sooner.
pub const FAIL_RETRY: i64 = 15 * 60;

impl Schedule {
    pub fn label(&self) -> String {
        match *self {
            Schedule::Every { minutes: 60 } => "Every hour".into(),
            Schedule::Every { minutes } if minutes % 60 == 0 => format!("Every {} hours", minutes / 60),
            Schedule::Every { minutes } => format!("Every {minutes} minutes"),
            Schedule::Daily { minute } => format!("Daily at {}", hhmm(minute)),
            Schedule::Manual => "Manual only".into(),
        }
    }

    /// Normalized: intervals at least 5 minutes, a daily time inside the day.
    pub fn sane(self) -> Schedule {
        match self {
            Schedule::Every { minutes } => Schedule::Every { minutes: minutes.clamp(5, 7 * 24 * 60) },
            Schedule::Daily { minute } => Schedule::Daily { minute: minute.min(24 * 60 - 1) },
            Schedule::Manual => Schedule::Manual,
        }
    }
}

pub fn hhmm(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60 % 24, minute % 60)
}

/// "3:05", "03:05", "0305", "3" (hours) into minutes after midnight.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let s = s.trim();
    let (h, m) = if let Some((h, m)) = s.split_once([':', '.']) {
        (h, m)
    } else if s.len() == 4 && s.is_ascii() {
        // Four ASCII characters (IN-VibeBackup-5): four bytes of any other text could split
        // inside a character, which panics.
        s.split_at(2)
    } else {
        (s, "0")
    };
    let all_digits = |t: &str| !t.is_empty() && t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(h) || !all_digits(m) {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

/// The first run strictly after `t`, or None for manual jobs.
pub fn next_after(s: Schedule, zone: &dyn Zone, t: i64) -> Option<i64> {
    match s.sane() {
        Schedule::Manual => None,
        Schedule::Every { minutes } => Some(t + minutes as i64 * 60),
        Schedule::Daily { minute } => {
            let today = zone.local(t).days;
            for k in 0..3 {
                let wall = (today + k) * 86_400 + minute as i64 * 60;
                // In a fall-back night the time happens twice: the first one is the day's run.
                // In a spring-forward night it never happens: the run is when the clock jumps.
                let at = match zone.to_utc(wall).first() {
                    Some(&u) => u,
                    None => zone.gap_end(wall),
                };
                if at > t {
                    return Some(at);
                }
            }
            None
        }
    }
}

/// The next run after one that started at `started` and finished at `finished`. A run longer
/// than the interval does not start the next one straight away.
pub fn after_run(s: Schedule, zone: &dyn Zone, started: i64, finished: i64) -> Option<i64> {
    let n = next_after(s, zone, started)?;
    if n > finished { Some(n) } else { next_after(s, zone, finished) }
}

/// A run that was due while the PC slept (or before the app started) happens once, a minute
/// from now.
pub fn catch_up(next: i64, now: i64) -> i64 {
    if next <= now { now + CATCH_UP_DELAY } else { next }
}

/// A planned run is never further away than one schedule step from now. Normally a no-op; after
/// the clock was set back (by hand, or a bad time sync), a next run planned by the old clock
/// would otherwise keep a job silent until the clock caught up.
pub fn cap(s: Schedule, zone: &dyn Zone, next: i64, now: i64) -> i64 {
    next_after(s, zone, now).map_or(next, |limit| next.min(limit))
}

/// When to try a failed job again: the sooner of its schedule and FAIL_RETRY; manual jobs wait
/// for the user.
pub fn after_failure(s: Schedule, zone: &dyn Zone, now: i64) -> Option<i64> {
    let n = next_after(s, zone, now)?;
    Some(n.min(now + FAIL_RETRY))
}
