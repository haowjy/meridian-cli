//! When a machine dials its hub, when it lets the hub hear from it, and when it gives a connection up. It decides
//! and does no I/O.
//!
//! What a machine sends keeps its place at the hub, and what it hears shows that the hub lives. Neither says
//! anything of the other: a hub that has much to tell still lets go of a machine that it doesn't hear.
//!
//! **A machine pings on a clock of its own, never put off by what it hears** (`hub/retry.rs`). The hub ends one that
//! it doesn't hear for 45 seconds, however much it sends it.

use super::frame::{HEARTBEAT, LEASE};
use std::time::{Duration, Instant, SystemTime};

/// Between two tries, the longest there is.
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// After a refusal that trying again won't change by itself.
const REFUSED_WAIT: Duration = Duration::from_secs(5 * 60);
/// How long the hub has to answer a ping.
const PONG_LIMIT: Duration = Duration::from_secs(10);
/// A connection that lasted this long was a good one.
const PROVEN: Duration = Duration::from_secs(30);
/// The longest sleep, so that waking from the machine's own sleep is noticed.
const LOOK: Duration = Duration::from_secs(5);
/// More than this between two looks means that the machine slept.
const SLEPT: Duration = Duration::from_secs(15);

/// Both clocks at one moment. Only the second goes on, on every system, while the machine sleeps.
#[derive(Debug, Clone, Copy)]
pub struct Now {
    pub instant: Instant,
    pub wall: SystemTime,
}

impl Now {
    pub fn get() -> Self {
        Self {
            instant: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    /// Seconds since 1970.
    pub fn unix(self) -> u64 {
        let since = self.wall.duration_since(SystemTime::UNIX_EPOCH);
        since.map_or(0, |it| it.as_secs())
    }
}

/// What to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Dial, then say [`connected`](Retry::connected) or [`failed`](Retry::failed).
    Dial,
    Ping,
    /// Drop the connection without a word, since nobody hears it, and ask again. It
    /// hasn't [`failed`](Retry::failed).
    Drop,
    /// Ask again after this long, or as soon as anything happens.
    Sleep(Duration),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waiting {
        until: Instant,
    },
    Dialing,
    Connected {
        since: Instant,
        /// The last time, if ever.
        pinged: Option<Instant>,
    },
}

#[derive(Debug)]
pub struct Retry {
    phase: Phase,
    /// Since the last connection that lasted.
    failures: u32,
    looked: Now,
}

impl Retry {
    /// It dials at once.
    pub fn new(now: Now) -> Self {
        let until = now.instant;
        Self {
            phase: Phase::Waiting { until },
            failures: 0,
            looked: now,
        }
    }

    /// `heard` is when the last byte came on this connection.
    pub fn step(&mut self, now: Now, heard: Instant) -> Step {
        let slept = now.wall.duration_since(self.looked.wall);
        let slept = slept.ok().filter(|slept| *slept > SLEPT);
        self.looked = now;
        if let Some(slept) = slept {
            self.failures = 0;
            match &mut self.phase {
                Phase::Waiting { until } => *until = now.instant,
                Phase::Dialing => {}
                // The hub has let go of it.
                Phase::Connected { .. } if slept >= LEASE => return self.drop_it(now),
                Phase::Connected { pinged, .. } => {
                    *pinged = Some(now.instant);
                    return Step::Ping;
                }
            }
        }
        let left = |until: Instant| until.saturating_duration_since(now.instant);
        let sleep = |left: Duration| Step::Sleep(left.min(LOOK));
        match &mut self.phase {
            Phase::Dialing => Step::Sleep(LOOK),
            Phase::Waiting { until } => match left(*until) {
                Duration::ZERO => {
                    self.phase = Phase::Dialing;
                    Step::Dial
                }
                left => sleep(left),
            },
            Phase::Connected { since, pinged } => {
                if let Some(at) = pinged.filter(|at| heard <= *at)
                    && left(at + PONG_LIMIT).is_zero()
                {
                    return self.drop_it(now);
                }
                match left(pinged.unwrap_or(*since) + HEARTBEAT) {
                    Duration::ZERO => {
                        *pinged = Some(now.instant);
                        Step::Ping
                    }
                    left => sleep(left),
                }
            }
        }
    }

    fn drop_it(&mut self, now: Now) -> Step {
        let until = now.instant;
        self.phase = Phase::Waiting { until };
        Step::Drop
    }

    pub fn connected(&mut self, now: Now) {
        self.looked = now;
        self.phase = Phase::Connected {
            since: now.instant,
            pinged: None,
        };
    }

    /// It didn't connect, or the connection is gone. `lasting` is what
    /// [`Closed::is_lasting`](super::frame::Closed::is_lasting) says, and `random` is from 0 to 1, so that the
    /// machines of a hub that comes back don't all dial at once.
    pub fn failed(&mut self, now: Now, lasting: bool, random: f64) {
        // Dialing can take longer than `SLEPT`, and nobody asks for a step meanwhile.
        self.looked = now;
        if let Phase::Connected { since, .. } = self.phase
            && now.instant.duration_since(since) >= PROVEN
        {
            self.failures = 0;
        }
        let wait = if lasting {
            REFUSED_WAIT
        } else {
            let limit = Duration::from_secs(1 << self.failures.min(5)).min(LONGEST_WAIT);
            self.failures += 1;
            limit.mul_f64(random.clamp(0.0, 1.0))
        };
        let until = now.instant + wait;
        self.phase = Phase::Waiting { until };
    }

    /// The owner wants a new connection: drop the one there is, if any, and dial.
    pub fn again(&mut self, now: Now) {
        let until = now.instant;
        self.phase = Phase::Waiting { until };
        self.failures = 0;
    }

    /// How long until it dials.
    pub fn left(&self, now: Now) -> Duration {
        match self.phase {
            Phase::Waiting { until } => until.saturating_duration_since(now.instant),
            Phase::Dialing | Phase::Connected { .. } => Duration::ZERO,
        }
    }
}
