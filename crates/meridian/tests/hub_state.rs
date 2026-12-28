//! What a hub decides about its machines, and when a machine dials: from lists of events, with no I/O.

use meridian::hub::frame::{HubFrame, LEASE, Names, Refusal, Status};
use meridian::hub::keys::{Hash, Identity, Kind, Nonce, SigningKey};
use meridian::hub::log::Log;
use meridian::hub::presence::{Event, File, Machines, Record, Standing, TokenRecord};
use meridian::hub::retry::{Now, Retry, Step};
use std::time::{Duration, Instant, SystemTime};

const UNIX: u64 = 1_800_000_000;
const DAY: u64 = 24 * 3600;

fn seconds(number: u64) -> Duration {
    Duration::from_secs(number)
}

fn identity(id: &str) -> Identity {
    Identity::sign(&SigningKey::generate(), id, Kind::Machine)
}

fn names(name: &str) -> Names {
    Names {
        name: name.to_owned(),
        was: Vec::new(),
    }
}

fn token(name: &str, uses: u32) -> TokenRecord {
    TokenRecord {
        id: Hash::of(name.as_bytes()),
        key: Nonce::random(),
        kind: Kind::Machine,
        uses,
        expires_at: UNIX + 900,
    }
}

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";
const C: &str = "cccccccccccc";

/// A hub, its clock, and what it said last.
struct Hub {
    machines: Machines,
    start: Instant,
}

impl Hub {
    fn new() -> Self {
        let tokens = vec![token("many", 9)];
        Self {
            machines: Machines::new(Vec::new(), tokens),
            start: Instant::now(),
        }
    }

    fn enroll(&mut self, token: &str, who: &Identity, name: &str) -> Result<String, Refusal> {
        let hash = Hash::of(token.as_bytes());
        let named = self
            .machines
            .enroll(UNIX, &hash, who.clone(), names(name))?;
        assert!(self.machines.confirm(&who.machine_id));
        Ok(named.name)
    }

    fn hello(&mut self, at: u64, conn: u64, who: &Identity, run: &str) -> Result<(), Refusal> {
        let name = self
            .machines
            .record(&who.machine_id)
            .map(|it| it.name.clone());
        let name = names(&name.unwrap_or("nobody".to_owned()));
        let now = self.now(at);
        let machines = &mut self.machines;
        machines
            .hello(now, conn, who, run, name, Status::default())
            .map(drop)
    }

    fn now(&self, at: u64) -> Now {
        Now {
            instant: self.start + seconds(at),
            wall: SystemTime::UNIX_EPOCH + seconds(UNIX + at),
        }
    }

    fn leave(&mut self, at: u64, who: &Identity) -> Result<(), Refusal> {
        self.machines.leave(UNIX + at, who)
    }

    /// Whom a command can mean by this.
    fn meant(&self, who: &str) -> Vec<String> {
        let found = self.machines.find(who);
        found.into_iter().map(|it| it.machine_id).collect()
    }

    fn has_left(&self, id: &str) -> bool {
        matches!(self.machines.view(id, UNIX), Some(HubFrame::Tombstone(it)) if it.left)
    }

    /// Two copies drive each other out, until the hub has seen enough.
    fn fight(&mut self, at: u64, who: &Identity) {
        for turn in 0..20 {
            let run = if turn % 2 == 0 { "original" } else { "copy" };
            if self.hello(at + turn, at + turn, who, run) == Err(Refusal::Duplicate) {
                return;
            }
        }
        panic!("no clone was seen");
    }

    fn tick(&mut self, at: u64) {
        self.machines.tick(self.start + seconds(at), UNIX + at);
    }

    fn closing(&mut self) -> Vec<(u64, Refusal)> {
        self.machines.take_outcome().closing
    }

    fn online(&self, id: &str) -> bool {
        match self.machines.view(id, UNIX) {
            Some(HubFrame::Peer(peer)) => peer.online,
            _ => false,
        }
    }

    /// As it is after a restart: from its files.
    fn restart(self, ids: &[&str]) -> Self {
        let records = ids.iter().filter_map(|id| self.machines.record(id));
        let records: Vec<Record> = records.cloned().collect();
        Self {
            machines: Machines::new(records, vec![token("many", 9)]),
            ..self
        }
    }
}

#[test]
fn a_token_enrolls_as_many_as_it_may_and_nobody_else() {
    let (a, b) = (identity(A), identity(B));
    let mut hub = Hub::new();
    hub.machines.add_token(token("one", 1));
    assert_eq!(hub.enroll("none", &a, "a"), Err(Refusal::TokenUnknown));
    assert_eq!(hub.enroll("one", &a, "a"), Ok("a".to_owned()));
    assert_eq!(hub.enroll("one", &b, "b"), Err(Refusal::TokenUsed));
    // The reply was lost.
    assert_eq!(hub.enroll("one", &a, "a"), Ok("a".to_owned()));
    // The same machine ID with another key.
    assert_eq!(
        hub.enroll("many", &identity(A), "a"),
        Err(Refusal::AlreadyEnrolled)
    );

    let late = TokenRecord {
        expires_at: UNIX,
        ..token("late", 1)
    };
    hub.machines.add_token(late);
    assert_eq!(hub.enroll("late", &b, "b"), Err(Refusal::TokenExpired));
    let other = TokenRecord {
        kind: Kind::Sandbox,
        ..token("sandbox", 1)
    };
    hub.machines.add_token(other);
    assert_eq!(hub.enroll("sandbox", &b, "b"), Err(Refusal::TokenKind));
}

#[test]
fn an_enrollment_that_cant_be_written_never_was() {
    let (a, b) = (identity(A), identity(B));
    let mut hub = Hub::new();
    hub.machines.add_token(token("one", 1));
    let hash = Hash::of(b"one");
    hub.machines
        .enroll(UNIX, &hash, a.clone(), names("a"))
        .unwrap();
    assert!(
        hub.machines.view(A, UNIX).is_none(),
        "nobody hears of it yet"
    );
    assert_eq!(hub.hello(0, 1, &a, "run"), Err(Refusal::UnknownMachine));
    hub.machines.withdraw(A);
    let unsaved = hub.machines.take_outcome().unsaved;
    assert!(
        unsaved.contains(&File::Machine(A.to_owned())),
        "what may be there goes"
    );
    assert!(hub.machines.record(A).is_none() && !hub.machines.confirm(A));
    assert_eq!(hub.enroll("one", &b, "b"), Ok("b".to_owned()));
}

#[test]
fn a_name_is_one_machines() {
    let (a, b, c) = (identity(A), identity(B), identity(C));
    let mut hub = Hub::new();
    assert_eq!(hub.enroll("many", &a, "laptop"), Ok("laptop".to_owned()));
    assert_eq!(hub.enroll("many", &b, "laptop"), Ok("laptop-2".to_owned()));
    assert_eq!(hub.enroll("many", &c, "laptop"), Ok("laptop-3".to_owned()));
    let hello = |hub: &mut Hub, who: &Identity, name: &str| {
        let status = Status::default();
        let named = hub
            .machines
            .hello(hub.now(0), 1, who, "run", names(name), status)
            .unwrap();
        (named.name, named.name_conflict)
    };
    let conflict = Some("laptop".to_owned());
    assert_eq!(
        hello(&mut hub, &b, "laptop"),
        ("laptop-2".to_owned(), conflict)
    );
    assert_eq!(hello(&mut hub, &a, "desk"), ("desk".to_owned(), None));
    assert_eq!(hello(&mut hub, &b, "laptop"), ("laptop".to_owned(), None));
    assert_eq!(hub.meant("laptop"), [B]);
    hub.machines.revoke(B, UNIX);
    assert_eq!(hello(&mut hub, &c, "laptop"), ("laptop".to_owned(), None));
}

/// Else `hub revoke desk`, given again because its answer was lost, revokes another machine than the first time.
#[test]
fn a_name_that_several_machines_had_means_none_of_them() {
    let (a, b, c) = (identity(A), identity(B), identity(C));
    let mut hub = Hub::new();
    hub.enroll("many", &a, "desk").unwrap();
    hub.machines.revoke(A, UNIX + 1);
    assert_eq!(hub.meant("desk"), [A]);
    hub.enroll("many", &b, "desk").unwrap();
    assert_eq!(hub.meant("desk"), [A, B]);
    hub.leave(2, &b).unwrap();
    hub.enroll("many", &c, "desk").unwrap();
    hub.hello(3, 1, &c, "run").unwrap();
    let found = hub.machines.find("desk");
    let found = found.iter().map(|it| (&*it.machine_id, it.standing, it.at));
    assert_eq!(
        found.collect::<Vec<_>>(),
        [
            (A, Standing::Revoked, Some(UNIX + 1)),
            (B, Standing::Left, Some(UNIX + 2)),
            (C, Standing::Online, None),
        ]
    );
    // An ID always works, and is never a name.
    assert_eq!(hub.meant(B), [B]);
    hub.enroll("many", &identity("dddddddddddd"), "eeeeeeeeeeee")
        .unwrap();
    assert!(hub.meant("eeeeeeeeeeee").is_empty());
}

#[test]
fn a_machine_is_online_until_its_lease_ends() {
    let a = identity(A);
    let mut hub = Hub::new();
    hub.enroll("many", &a, "a").unwrap();
    assert!(!hub.online(A));
    hub.hello(0, 1, &a, "run").unwrap();
    let heard = hub.start + seconds(100);
    hub.machines.closed(A, 1, heard);
    hub.tick(100 + LEASE.as_secs() - 1);
    assert!(hub.online(A));
    // Back in time, under a new connection. That the old one is gone says nothing any more.
    hub.hello(145, 2, &a, "run").unwrap();
    hub.machines.closed(A, 1, heard);
    hub.tick(1000);
    assert!(hub.online(A));
    hub.machines.closed(A, 2, hub.start + seconds(1000));
    hub.machines.take_outcome();
    hub.tick(1050);
    let outcome = hub.machines.take_outcome();
    assert!(!hub.online(A) && outcome.changed.contains(A));
    assert_eq!(hub.machines.record(A).unwrap().last_seen, Some(UNIX + 1000));
}

#[test]
fn only_two_copies_that_drive_each_other_out_are_a_clone() {
    let a = identity(A);
    let mut hub = Hub::new();
    hub.enroll("many", &a, "a").unwrap();
    hub.machines.take_outcome();
    // The same daemon on a new network, and then daemons that keep crashing: never one that was there before.
    for (conn, run) in (1..).zip(["1", "1", "1", "1", "1", "2", "3", "4", "5", "6", "7"]) {
        hub.hello(conn, conn, &a, run).unwrap();
        let superseded = (conn > 1).then(|| (conn - 1, Refusal::Superseded));
        assert_eq!(hub.closing(), superseded.into_iter().collect::<Vec<_>>());
    }
    // Two copies, but each is back only once in a while.
    for (at, run) in (1..).zip(["x", "y", "x", "y", "x", "y", "x"]) {
        hub.hello(at * 100, 100 + at, &a, run).unwrap();
    }
    hub.closing();
    // At the usual pace.
    let runs = ["y", "x", "y"];
    let results: Vec<_> = (1..)
        .zip(runs)
        .map(|(at, run)| hub.hello(2000 + at * 2, 200 + at, &a, run))
        .collect();
    assert_eq!(results, [Ok(()), Ok(()), Ok(())]);
    hub.closing();
    assert_eq!(hub.hello(2008, 204, &a, "x"), Err(Refusal::Duplicate));
    assert_eq!(hub.closing(), [(203, Refusal::Duplicate)]);
    assert_eq!(hub.hello(9000, 206, &a, "z"), Err(Refusal::Duplicate));

    let mut hub = hub.restart(&[A]);
    assert_eq!(hub.hello(0, 1, &a, "z"), Err(Refusal::Duplicate));
    assert!(hub.machines.unquarantine(A) && !hub.machines.unquarantine(A));
    assert_eq!(hub.hello(1, 2, &a, "z"), Ok(()));
}

/// Whether the original was there, had only lost its connection or was off for longer than anything is kept.
#[test]
fn a_copy_that_leaves_takes_nothing_from_the_original() {
    let a = identity(A);
    for away in [None, Some(1), Some(40 * DAY)] {
        let mut hub = Hub::new();
        hub.enroll("many", &a, "a").unwrap();
        hub.hello(0, 1, &a, "original").unwrap();
        if away.is_some() {
            hub.machines.closed(A, 1, hub.start);
            hub.tick(100);
        }
        hub.closing();
        // The answer was lost, and it is asked again later.
        for at in [101, 200] {
            assert_eq!(hub.leave(at, &a), Ok(()));
            assert!(hub.has_left(A) && !hub.online(A));
        }
        let closing = away.is_none().then_some((1, Refusal::Superseded));
        assert_eq!(hub.closing(), Vec::from_iter(closing));
        let back = 200 + away.unwrap_or(1);
        hub.tick(back);
        let mut hub = hub.restart(&[A]);
        assert_eq!(hub.hello(back, 2, &a, "original"), Ok(()));
        assert!(hub.online(A) && !hub.has_left(A));
        assert!(!hub.restart(&[A]).has_left(A));
    }
}

/// Nobody else has its key, though it looks as if a copy were there, or there was one.
#[test]
fn the_only_home_that_leaves_has_left() {
    let a = identity(A);
    let mut hub = Hub::new();
    hub.enroll("many", &a, "a").unwrap();
    // It lost power, and the hub hasn't noticed.
    hub.hello(0, 1, &a, "before").unwrap();
    assert_eq!(hub.leave(1, &a), Ok(()));
    assert!(hub.has_left(A));
    assert_eq!(hub.closing(), [(1, Refusal::Superseded)]);

    let mut hub = Hub::new();
    hub.enroll("many", &a, "a").unwrap();
    hub.fight(0, &a);
    hub.machines.unquarantine(A);
    hub.hello(100, 1, &a, "original").unwrap();
    assert_eq!(hub.leave(101, &a), Ok(()));
    assert!(hub.has_left(A));
    assert_eq!(hub.leave(102, &identity(A)), Err(Refusal::UnknownMachine));
    hub.machines.revoke(A, UNIX);
    assert_eq!(hub.leave(103, &a), Err(Refusal::Revoked));
    assert_eq!(hub.hello(104, 2, &a, "copy"), Err(Refusal::Revoked));
}

#[test]
fn only_the_hubs_owner_ends_a_quarantine() {
    let a = identity(A);
    let mut hub = Hub::new();
    hub.enroll("many", &a, "a").unwrap();
    for at in [0, 1000] {
        hub.fight(at, &a);
        assert_eq!(hub.leave(at + 100, &a), Ok(()));
        let refused = hub.hello(at + 101, 1, &a, "original");
        assert_eq!(refused, Err(Refusal::Duplicate));
        assert!(hub.machines.unquarantine(A));
        assert_eq!(hub.hello(at + 102, 2, &a, "original"), Ok(()));
    }
}

#[test]
fn a_machine_that_left_keeps_no_name() {
    let (a, b) = (identity(A), identity(B));
    let mut hub = Hub::new();
    hub.enroll("many", &a, "laptop").unwrap();
    hub.leave(0, &a).unwrap();
    assert_eq!(hub.enroll("many", &b, "laptop"), Ok("laptop".to_owned()));
    // A home that still is the first one comes back.
    hub.hello(1, 1, &a, "copy").unwrap();
    assert_eq!(hub.machines.record(A).unwrap().name, "laptop-2");
}

/// What a machine says of a time counts from the moment it says it, and what is said of it from the moment that is.
#[test]
fn times_are_told_by_nobodys_clock() {
    let a = identity(A);
    let mut hub = Hub::new();
    hub.enroll("many", &a, "a").unwrap();
    let status = Status {
        retires_in: Some(7200),
        ..Status::default()
    };
    let now = hub.now(0);
    let hello = hub
        .machines
        .hello(now, 1, &a, "run", names("a"), status.clone());
    hello.unwrap();
    let seen = |hub: &Hub, at: u64| match hub.machines.view(A, UNIX + at) {
        Some(HubFrame::Peer(peer)) => (peer.status.retires_in, peer.seen_ago),
        other => panic!("{other:?}"),
    };
    assert_eq!(seen(&hub, 200), (Some(7000), None));
    hub.machines.take_outcome();
    // It says the same, a while later.
    let later = Status {
        retires_in: Some(6200),
        ..Status::default()
    };
    hub.machines.status(A, 1, UNIX + 1000, later);
    assert!(hub.machines.take_outcome().changed.is_empty());
    hub.machines.closed(A, 1, hub.start + seconds(1000));
    hub.tick(1100);
    let hub = hub.restart(&[A]);
    assert_eq!(seen(&hub, 7300), (Some(-100), Some(6300)));
}

#[test]
fn the_log_says_what_happened_once_and_only_counts_strangers() {
    let mut log = Log::default();
    let start = Instant::now();
    let whose = File::Machine(A.to_owned());
    let refused = |log: &mut Log| log.refused(&whose, "a", Refusal::Revoked);
    assert!(refused(&mut log).unwrap().contains("revoked"));
    assert_eq!(refused(&mut log), None);
    log.forget(&whose);
    assert!(refused(&mut log).is_some());
    let line = log.happened(A, "a", Event::Quarantined).unwrap();
    assert!(line.contains(&format!("unquarantine {A}")), "{line}");
    assert_eq!(log.refused(&whose, "a", Refusal::Duplicate), None);
    assert_eq!(log.count(start), None);
    let mut lines = Vec::new();
    for second in 0..3600 {
        (0..100).for_each(|_| log.stranger("bad_frame"));
        lines.extend(log.count(start + seconds(second)));
    }
    assert_eq!(lines.len(), 6);
    assert!(lines[1].ends_with(": 60000 bad_frame"), "{}", lines[1]);
}

#[test]
fn a_revoked_machine_stays_out_until_it_enrolls_with_another_key() {
    let (a, new) = (identity(A), identity(A));
    let mut hub = Hub::new();
    hub.enroll("many", &a, "a").unwrap();
    hub.hello(0, 1, &a, "run").unwrap();
    hub.machines.take_outcome();
    assert!(hub.machines.revoke(A, UNIX) && !hub.machines.revoke(A, UNIX));
    assert_eq!(hub.closing(), [(1, Refusal::Revoked)]);
    let mut hub = hub.restart(&[A]);
    assert_eq!(hub.hello(1, 2, &a, "run"), Err(Refusal::Revoked));
    assert_eq!(hub.enroll("many", &a, "a"), Err(Refusal::IdentityRevoked));
    assert!(matches!(hub.machines.view(A, UNIX), Some(HubFrame::Tombstone(it)) if it.ago == 0));
    assert_eq!(hub.enroll("many", &new, "a"), Ok("a".to_owned()));
    assert_eq!(hub.hello(2, 3, &a, "run"), Err(Refusal::UnknownMachine));
    assert_eq!(hub.hello(2, 4, &new, "run"), Ok(()));
    assert_eq!(hub.enroll("many", &a, "a"), Err(Refusal::AlreadyEnrolled));
}

/// Else whoever has the token could enroll once more.
#[test]
fn enrolling_again_gives_no_token_back() {
    let mut hub = Hub::new();
    hub.machines.add_token(token("one", 1));
    hub.enroll("one", &identity(A), "a").unwrap();
    hub.machines.revoke(A, UNIX);
    hub.enroll("many", &identity(A), "a").unwrap();
    assert_eq!(
        hub.enroll("one", &identity(B), "b"),
        Err(Refusal::TokenUsed)
    );
}

#[test]
fn tombstones_and_expired_tokens_go_after_a_while() {
    let mut hub = Hub::new();
    hub.enroll("many", &identity(A), "a").unwrap();
    hub.machines.revoke(A, UNIX);
    hub.machines.take_outcome();
    hub.tick(DAY);
    assert!(hub.machines.take_outcome().unsaved.is_empty());
    hub.tick(2 * DAY);
    let token = File::Token(Hash::of(b"many"));
    assert!(hub.machines.take_outcome().unsaved.contains(&token));
    assert_eq!(
        hub.enroll("many", &identity(B), "b"),
        Err(Refusal::TokenUnknown)
    );
    assert!(hub.machines.view(A, UNIX).is_some());
    hub.tick(30 * DAY);
    let unsaved = hub.machines.take_outcome().unsaved;
    assert!(unsaved.contains(&File::Machine(A.to_owned())) && hub.machines.view(A, UNIX).is_none());
}

/// Both clocks, which go on together unless the machine sleeps.
struct Clock(Now);

impl Clock {
    fn new() -> Self {
        Self(Now {
            instant: Instant::now(),
            wall: SystemTime::now(),
        })
    }

    fn pass(&mut self, time: Duration) -> Now {
        self.0.instant += time;
        self.0.wall += time;
        self.0
    }

    /// As on Linux and macOS, where only one clock goes on.
    fn sleep(&mut self, time: Duration) -> Now {
        self.0.wall += time;
        self.0
    }
}

/// What it does next besides sleeping, and how long that took.
fn next(retry: &mut Retry, clock: &mut Clock, heard: Instant) -> (Step, Duration) {
    let begun = clock.0.instant;
    loop {
        match retry.step(clock.0, heard) {
            Step::Sleep(time) => {
                assert!(time > Duration::ZERO && time <= seconds(5), "{time:?}");
                clock.pass(time);
            }
            step => return (step, clock.0.instant - begun),
        }
        assert!(clock.0.instant - begun < seconds(3600));
    }
}

#[test]
fn a_machine_dials_again_for_ever_and_never_less_than_twice_a_minute() {
    let mut clock = Clock::new();
    let (mut retry, heard) = (Retry::new(clock.0), clock.0.instant);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Dial, Duration::ZERO)
    );
    for wait in [1, 2, 4, 8, 16, 30, 30, 30] {
        retry.failed(clock.0, false, 1.0);
        assert_eq!(
            next(&mut retry, &mut clock, heard),
            (Step::Dial, seconds(wait))
        );
    }
    retry.failed(clock.0, false, 0.5);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Dial, seconds(15))
    );
    // A hub that lets it in and ends it at once is no better than one that is away.
    retry.connected(clock.0);
    retry.failed(clock.0, false, 1.0);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Dial, seconds(30))
    );
    retry.connected(clock.0);
    clock.pass(seconds(30));
    retry.failed(clock.0, false, 1.0);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Dial, seconds(1))
    );
}

#[test]
fn a_refused_machine_tries_seldom_unless_someone_asks() {
    let mut clock = Clock::new();
    let (mut retry, heard) = (Retry::new(clock.0), clock.0.instant);
    next(&mut retry, &mut clock, heard);
    retry.failed(clock.0, true, 0.0);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Dial, seconds(300))
    );
    retry.failed(clock.0, true, 0.0);
    retry.again(clock.0);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Dial, Duration::ZERO)
    );
}

#[test]
fn a_dead_connection_is_dropped_and_dialed_again() {
    let mut clock = Clock::new();
    let (mut retry, heard) = (Retry::new(clock.0), clock.0.instant);
    next(&mut retry, &mut clock, heard);
    clock.pass(seconds(3));
    retry.connected(clock.0);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Ping, seconds(15))
    );
    let heard = clock.pass(seconds(9)).instant;
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Ping, seconds(6))
    );
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Drop, seconds(10))
    );
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Dial, Duration::ZERO)
    );
}

/// The hub goes by what it hears, however much it has to say itself.
#[test]
fn a_machine_that_only_listens_keeps_its_lease() {
    let mut clock = Clock::new();
    let mut retry = Retry::new(clock.0);
    retry.connected(clock.0);
    let mut sent = clock.0.instant;
    for _ in 0..600 {
        let now = clock.pass(seconds(1));
        match retry.step(now, now.instant) {
            Step::Ping => sent = now.instant,
            Step::Sleep(_) => {}
            step => panic!("{step:?}"),
        }
        assert!(now.instant - sent < LEASE / 2);
    }
}

#[test]
fn waking_up_is_noticed() {
    let mut clock = Clock::new();
    let (mut retry, heard) = (Retry::new(clock.0), clock.0.instant);
    next(&mut retry, &mut clock, heard);
    retry.failed(clock.0, true, 0.0);
    clock.sleep(seconds(16));
    assert_eq!(retry.step(clock.0, heard), Step::Dial);
    retry.connected(clock.0);
    // The hub may still have it, or not any more.
    let heard = clock.0.instant;
    clock.sleep(seconds(20));
    assert_eq!(retry.step(clock.0, heard), Step::Ping);
    assert_eq!(
        next(&mut retry, &mut clock, heard),
        (Step::Drop, seconds(10))
    );
    assert_eq!(retry.step(clock.0, heard), Step::Dial);
    retry.connected(clock.0);
    clock.sleep(LEASE);
    assert_eq!(retry.step(clock.0, heard), Step::Drop);
    assert_eq!(retry.step(clock.0, heard), Step::Dial);
    // The clock was set back.
    retry.connected(clock.0);
    clock.0.wall -= seconds(3600);
    assert!(matches!(
        retry.step(clock.0, clock.0.instant),
        Step::Sleep(_)
    ));
}
