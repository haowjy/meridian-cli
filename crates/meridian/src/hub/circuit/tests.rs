use super::*;
use proptest::prelude::*;

const IDS: [&str; 3] = ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc"];

/// Bytes of a circuit in one direction. The first four say which it is.
fn byte(circuit: u32, is_back: bool, at: usize) -> u8 {
    match at {
        0..4 => circuit.to_be_bytes()[at],
        _ => (at * 7 + (at >> 8) + circuit as usize * 31 + usize::from(is_back)) as u8,
    }
}

/// One side's hold on a circuit, and what came of it.
struct Hand {
    machine: usize,
    number: u32,
    /// Known to whoever opened it, and to the other once it has read four bytes.
    circuit: Option<u32>,
    is_opener: bool,
    head: Vec<u8>,
    written: usize,
    read: usize,
    has_ended: bool,
}

#[derive(Default)]
struct Machine {
    conn: Conn,
    ends: Ends,
    up: VecDeque<Said<MachineFrame>>,
    down: VecDeque<Said<HubFrame>>,
}

/// Three machines and a hub, whose connections pass one message at a time.
struct World {
    relay: Relay,
    machines: Vec<Machine>,
    hands: Vec<Hand>,
    /// By circuit and direction: written, and read.
    sent: BTreeMap<(u32, bool), usize>,
    /// Ended by something other than `done`.
    broken: BTreeSet<u32>,
    last: u32,
}

impl World {
    fn new() -> Self {
        let mut world = Self {
            relay: Relay::default(),
            machines: Vec::new(),
            hands: Vec::new(),
            sent: BTreeMap::new(),
            broken: BTreeSet::new(),
            last: 0,
        };
        for at in 0..IDS.len() {
            world.machines.push(Machine::default());
            world.connect(at);
        }
        world
    }

    fn connect(&mut self, at: usize) {
        let conn = self.machines[at].conn + 10 + at as Conn;
        self.machines[at] = Machine {
            conn,
            ..Machine::default()
        };
        self.relay.join(conn, IDS[at]);
    }

    fn disconnect(&mut self, at: usize) {
        self.relay.leave(self.machines[at].conn);
        self.machines[at].ends.end_all();
        for hand in self.hands.extract_if(.., |hand| hand.machine == at) {
            self.machines[at].ends.leave(hand.number, CircuitEnd::Done);
        }
        assert!(self.machines[at].ends.circuits.is_empty());
        // Whoever is at the other end finds out by itself.
        self.broken.extend(1..=self.last);
        self.connect(at);
    }

    fn open(&mut self, from: usize, to: usize) {
        let number = self.machines[from].ends.open(IDS[to]).unwrap();
        self.last += 1;
        self.hands.push(Hand {
            machine: from,
            number,
            circuit: Some(self.last),
            is_opener: true,
            head: Vec::new(),
            written: 0,
            read: 0,
            has_ended: false,
        });
        let hand = self.hands.len() - 1;
        self.write(hand, 4);
    }

    fn write(&mut self, hand: usize, length: usize) {
        let hand = &mut self.hands[hand];
        let Some(circuit) = hand.circuit else { return };
        let is_back = !hand.is_opener;
        let bytes: Vec<u8> = (hand.written..hand.written + length)
            .map(|at| byte(circuit, is_back, at))
            .collect();
        if let Ok(written) = self.machines[hand.machine].ends.write(hand.number, &bytes) {
            hand.written += written;
            self.sent.insert((circuit, is_back), hand.written);
        }
    }

    fn read(&mut self, hand: usize, length: usize) -> bool {
        let hand = &mut self.hands[hand];
        let mut room = vec![0; length];
        let ends = &mut self.machines[hand.machine].ends;
        let read = match ends.read(hand.number, &mut room) {
            Ok(Some(0)) | Err(_) => {
                hand.has_ended = true;
                0
            }
            Ok(read) => read.unwrap_or(0),
        };
        for found in &room[..read] {
            if hand.read < 4 && !hand.is_opener {
                hand.head.push(*found);
                if let Ok(head) = <[u8; 4]>::try_from(&hand.head[..]) {
                    hand.circuit = Some(u32::from_be_bytes(head));
                }
            } else {
                let circuit = hand.circuit.unwrap();
                assert_eq!(*found, byte(circuit, hand.is_opener, hand.read));
            }
            hand.read += 1;
        }
        read > 0
    }

    fn leave(&mut self, hand: usize, reason: CircuitEnd) {
        let hand = self.hands.swap_remove(hand);
        if reason != CircuitEnd::Done {
            match hand.circuit {
                Some(circuit) => self.broken.extend([circuit]),
                None => self.broken.extend(1..=self.last),
            }
        }
        let ends = &mut self.machines[hand.machine].ends;
        ends.leave(hand.number, reason);
    }

    /// The machine's connection takes one message, and the hub one that it took before.
    fn up(&mut self, at: usize) -> bool {
        let machine = &mut self.machines[at];
        let next = machine.ends.next_message();
        let is_more = next.is_some();
        machine.up.extend(next);
        if machine.up.len() > 3 || !is_more {
            let Some(said) = machine.up.pop_front() else {
                return is_more;
            };
            self.hear(at, said).expect("the machine keeps to the rules");
            self.check();
            return true;
        }
        is_more
    }

    fn hear(&mut self, at: usize, said: Said<MachineFrame>) -> Result<(), Refusal> {
        let (relay, conn) = (&mut self.relay, self.machines[at].conn);
        match said {
            Said::Data(message) => {
                let (circuit, bytes) = super::super::frame::decode_data(&message).unwrap();
                relay.data(conn, circuit, bytes)
            }
            Said::Frame(MachineFrame::CircuitOpen { circuit, to }) => {
                relay.open(conn, circuit, &to, IDS.contains(&to.as_str()))
            }
            Said::Frame(MachineFrame::CircuitWindow { circuit, bytes }) => {
                relay.window(conn, circuit, bytes)
            }
            Said::Frame(MachineFrame::CircuitClose { circuit, reason }) => {
                relay.close(conn, circuit, reason)
            }
            Said::Frame(_) => unreachable!(),
        }
    }

    fn next_for(&mut self, conn: Conn) -> Option<Said<HubFrame>> {
        let first = self.relay.next_first(conn).map(Said::Frame);
        first.or_else(|| self.relay.next_turn(conn))
    }

    fn down(&mut self, at: usize) -> bool {
        let next = self.next_for(self.machines[at].conn);
        let is_more = next.is_some();
        self.check();
        let machine = &mut self.machines[at];
        machine.down.extend(next);
        if machine.down.len() <= 3 && is_more {
            return true;
        }
        let taken = match machine.down.pop_front() {
            None => return is_more,
            Some(Said::Frame(frame)) => machine.ends.take(frame).map(drop),
            Some(Said::Data(message)) => {
                let (circuit, bytes) = super::super::frame::decode_data(&message).unwrap();
                machine.ends.data(circuit, bytes)
            }
        };
        taken.expect("the hub keeps to the rules");
        while let Some((number, from)) = machine.ends.accept() {
            assert_ne!(from, IDS[at]);
            self.hands.push(Hand {
                machine: at,
                number,
                circuit: None,
                is_opener: false,
                head: Vec::new(),
                written: 0,
                read: 0,
                has_ended: false,
            });
        }
        true
    }

    /// The machine wants nothing more to do with this other one.
    fn cut(&mut self, at: usize, other: usize) {
        self.machines[at].ends.cut(IDS[other]);
        self.broken.extend(1..=self.last);
    }

    /// What must always hold.
    fn check(&self) {
        for circuit in self.relay.circuits.values() {
            let [one, two] = &circuit.ends;
            assert!(one.waiting() + two.window <= WINDOW);
            assert!(two.waiting() + one.window <= WINDOW);
        }
        for (conn, port) in &self.relay.ports {
            let counts = |circuit: &&Circuit| {
                let mut ends = circuit.ends.iter();
                ends.any(|end| end.conn == *conn && !end.is_gone)
            };
            let count = self.relay.circuits.values().filter(counts).count();
            assert_eq!(port.circuits.len(), count);
            assert!(port.first.len() <= count && port.turns.len() <= count);
        }
    }

    /// Until nothing moves, with everyone reading.
    fn finish(&mut self) {
        let mut moves = true;
        while moves {
            moves = false;
            for at in 0..self.machines.len() {
                moves |= self.up(at) | self.down(at);
            }
            for hand in 0..self.hands.len() {
                moves |= self.read(hand, WINDOW);
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Act {
    Open(usize, usize),
    Write(usize, usize),
    Read(usize, usize),
    Leave(usize, bool),
    Up(usize),
    Down(usize),
    Disconnect(usize),
    Cut(usize, usize),
}

fn act() -> impl Strategy<Value = Act> {
    let length = prop_oneof![1..200_usize, Just(DATA_CUT), 1..WINDOW];
    let machine = 0..IDS.len();
    prop_oneof![
        4 => (machine.clone(), 1..IDS.len()).prop_map(|(from, by)| Act::Open(from, (from + by) % 3)),
        20 => (any::<usize>(), length.clone()).prop_map(|(hand, length)| Act::Write(hand, length)),
        20 => (any::<usize>(), length).prop_map(|(hand, length)| Act::Read(hand, length)),
        3 => (any::<usize>(), prop::bool::weighted(0.9)).prop_map(|(hand, done)| Act::Leave(hand, done)),
        40 => machine.clone().prop_map(Act::Up),
        40 => machine.clone().prop_map(Act::Down),
        1 => prop::option::weighted(0.1, machine).prop_map(|at| at.map_or(Act::Up(0), Act::Disconnect)),
        1 => (0..IDS.len(), 1..IDS.len()).prop_map(|(at, by)| Act::Cut(at, (at + by) % 3)),
    ]
}

proptest! {
    /// No byte is lost, repeated or moved, nobody who keeps to the rules is let go, and nothing stays behind.
    #[test]
    fn a_circuit_is_a_stream_of_bytes(acts in prop::collection::vec(act(), 1..400)) {
        let mut world = World::new();
        for act in acts {
            let hands = world.hands.len();
            match act {
                Act::Open(from, to) => world.open(from, to),
                Act::Write(hand, length) if hands > 0 => world.write(hand % hands, length),
                Act::Read(hand, length) if hands > 0 => { world.read(hand % hands, length); }
                Act::Leave(hand, is_done) if hands > 0 => {
                    let reason = [CircuitEnd::Refused, CircuitEnd::Done][usize::from(is_done)];
                    world.leave(hand % hands, reason);
                }
                Act::Up(at) => { world.up(at); }
                Act::Down(at) => { world.down(at); }
                Act::Disconnect(at) => world.disconnect(at),
                Act::Cut(at, other) => world.cut(at, other),
                Act::Write(..) | Act::Read(..) | Act::Leave(..) => {}
            }
        }
        world.finish();
        for hand in &world.hands {
            let Some(circuit) = hand.circuit else { continue };
            let sent = world.sent.get(&(circuit, hand.is_opener)).copied().unwrap_or(0);
            prop_assert!(hand.read <= sent);
            if !world.broken.contains(&circuit) {
                prop_assert_eq!(hand.read, sent);
            }
        }
        while !world.hands.is_empty() {
            world.leave(0, CircuitEnd::Done);
        }
        world.finish();
        prop_assert!(world.hands.is_empty() && world.relay.circuits.is_empty());
        for port in world.relay.ports.values() {
            prop_assert!(port.circuits.is_empty() && port.first.is_empty() && port.turns.is_empty());
        }
        for machine in &world.machines {
            prop_assert!(machine.ends.circuits.is_empty());
        }
    }
}

/// What anybody may say, whether or not it makes sense.
#[derive(Debug, Clone)]
enum Word {
    Open(u32, usize),
    Data(u32, usize),
    Window(u32, u32),
    Close(u32, bool),
    /// The other side takes this many messages.
    Hear(usize),
}

fn word() -> impl Strategy<Value = Word> {
    let number = || 0..12_u32;
    let bytes = prop_oneof![
        1..40_000_u32,
        Just(DATA_CUT as u32),
        Just(0),
        Just(u32::MAX)
    ];
    prop_oneof![
        3 => (number(), 0..4_usize).prop_map(|(circuit, to)| Word::Open(circuit, to)),
        4 => (number(), 1..60_000_usize).prop_map(|(circuit, length)| Word::Data(circuit, length)),
        3 => (number(), bytes).prop_map(|(circuit, bytes)| Word::Window(circuit, bytes)),
        2 => (number(), any::<bool>()).prop_map(|(circuit, done)| Word::Close(circuit, done)),
        4 => (1..9_usize).prop_map(Word::Hear),
    ]
}

fn reason(is_done: bool) -> CircuitEnd {
    [CircuitEnd::Refused, CircuitEnd::Done][usize::from(is_done)]
}

proptest! {
    /// Whoever talks nonsense is let go, and nobody gets the hub to hold more than a window.
    #[test]
    fn a_hub_bears_any_machine(words in prop::collection::vec((0..3_usize, word()), 1..300)) {
        let mut relay = Relay::default();
        let mut conns = [1, 2, 3];
        for (conn, id) in conns.into_iter().zip(IDS) {
            relay.join(conn, id);
        }
        for (at, word) in words {
            let conn = conns[at];
            let said = match word {
                Word::Open(circuit, to) => {
                    let to = IDS.get(to).copied().unwrap_or("dddddddddddd");
                    relay.open(conn, circuit, to, IDS.contains(&to))
                }
                Word::Data(circuit, length) => relay.data(conn, circuit, &vec![7; length]),
                Word::Window(circuit, bytes) => relay.window(conn, circuit, bytes),
                Word::Close(circuit, is_done) => relay.close(conn, circuit, reason(is_done)),
                Word::Hear(count) => {
                    (0..count).for_each(|_| drop(next(&mut relay, conn)));
                    Ok(())
                }
            };
            if said.is_err() {
                relay.leave(conn);
                conns[at] += 10;
                relay.join(conns[at], IDS[at]);
            }
            for circuit in relay.circuits.values() {
                let [one, two] = &circuit.ends;
                prop_assert!(one.waiting() + two.window <= WINDOW);
                prop_assert!(two.waiting() + one.window <= WINDOW);
            }
        }
        for conn in conns {
            relay.leave(conn);
        }
        prop_assert!(relay.circuits.is_empty() && relay.ports.is_empty() && relay.present.is_empty());
    }

    /// The same of a machine, whatever its hub says.
    #[test]
    fn a_machine_bears_any_hub(words in prop::collection::vec((any::<bool>(), word()), 1..300)) {
        let mut ends = Ends::default();
        let mut held = Vec::new();
        for (is_own, word) in words {
            if is_own {
                match word {
                    Word::Open(_, to) => held.extend(ends.open(IDS[to % 3])),
                    Word::Hear(count) => (0..count).for_each(|_| drop(ends.next_message())),
                    Word::Data(at, length) if !held.is_empty() => {
                        let _ = ends.write(held[at as usize % held.len()], &vec![7; length]);
                    }
                    Word::Window(at, length) if !held.is_empty() => {
                        let mut room = vec![0; length as usize % WINDOW + 1];
                        let _ = ends.read(held[at as usize % held.len()], &mut room);
                    }
                    Word::Close(at, is_done) if !held.is_empty() => {
                        ends.leave(held.swap_remove(at as usize % held.len()), reason(is_done));
                    }
                    Word::Window(at, _) => ends.cut(IDS[at as usize % 3]),
                    _ => {}
                }
            } else {
                let said = match word {
                    Word::Open(circuit, from) => {
                        let from = IDS.get(from).copied().unwrap_or("nonsense").to_owned();
                        ends.take(HubFrame::CircuitOpen { circuit, from }).map(drop)
                    }
                    Word::Data(circuit, length) => ends.data(circuit, &vec![7; length]),
                    Word::Window(circuit, bytes) => {
                        ends.take(HubFrame::CircuitWindow { circuit, bytes }).map(drop)
                    }
                    Word::Close(circuit, is_done) => {
                        let reason = reason(is_done);
                        ends.take(HubFrame::CircuitClose { circuit, reason }).map(drop)
                    }
                    Word::Hear(_) => {
                        held.extend(ends.accept().map(|(number, _)| number));
                        Ok(())
                    }
                };
                if said.is_err() {
                    break;
                }
            }
            for own in ends.circuits.values() {
                prop_assert!(own.unread.len() <= WINDOW && own.unsent.len() <= MOST_UNSENT);
            }
        }
        ends.end_all();
        for number in held {
            ends.leave(number, CircuitEnd::Done);
        }
        prop_assert!(ends.circuits.is_empty());
    }
}

const A: Conn = 1;
const B: Conn = 2;
const C: Conn = 3;

fn relay() -> Relay {
    let mut relay = Relay::default();
    for (conn, id) in [A, B, C].into_iter().zip(IDS) {
        relay.join(conn, id);
    }
    relay
}

fn next(relay: &mut Relay, conn: Conn) -> Option<Said<HubFrame>> {
    let first = relay.next_first(conn).map(Said::Frame);
    first.or_else(|| relay.next_turn(conn))
}

fn close(circuit: u32, reason: CircuitEnd) -> Option<Said<HubFrame>> {
    Some(Said::Frame(HubFrame::CircuitClose { circuit, reason }))
}

fn open_to_b(circuit: u32) -> Option<Said<HubFrame>> {
    let from = IDS[0].to_owned();
    Some(Said::Frame(HubFrame::CircuitOpen { circuit, from }))
}

fn data(circuit: u32, length: usize) -> Option<Said<HubFrame>> {
    let bytes = [&circuit.to_be_bytes()[..], &vec![7; length]].concat();
    Some(Said::Data(bytes))
}

/// The other machine says all it has to before it reads what is still to come.
#[test]
fn whoever_leaves_doesnt_block_the_one_who_talks_first() {
    let mut world = World::new();
    let pass_on =
        |world: &mut World| while world.up(0) | world.down(0) | world.up(1) | world.down(1) {};
    world.open(0, 1);
    pass_on(&mut world);
    world.read(1, 4);
    let all = WINDOW + MOST_UNSENT;
    while world.hands[0].written < all {
        world.write(0, all - world.hands[0].written);
        pass_on(&mut world);
    }
    world.leave(0, CircuitEnd::Done);
    for _ in 0..100 {
        world.write(0, DATA_CUT);
        pass_on(&mut world);
    }
    assert_eq!(world.hands[0].written, 100 * DATA_CUT);
    world.finish();
    assert_eq!(world.hands[0].read, all);
}

#[test]
fn whoever_passes_a_window_is_let_go() {
    let mut relay = relay();
    relay.open(A, 1, IDS[1], true).unwrap();
    for _ in 0..4 {
        relay.data(A, 1, &[7; WINDOW / 4]).unwrap();
    }
    assert_eq!(relay.data(A, 1, &[7]), Err(Refusal::BadFrame));
    // The reader grants only what it was sent.
    assert_eq!(relay.window(B, 2, 1), Err(Refusal::BadFrame));
    assert_eq!(next(&mut relay, B), open_to_b(2));
    assert_eq!(next(&mut relay, B), data(2, DATA_CUT));
    let more = DATA_CUT as u32 + 1;
    assert_eq!(relay.window(B, 2, more), Err(Refusal::BadFrame));
    relay.window(B, 2, more - 1).unwrap();
    // Numbers that were never given, or are the hub's to give.
    assert_eq!(relay.data(A, 3, &[7]), Err(Refusal::BadFrame));
    assert_eq!(relay.data(B, 4, &[7]), Err(Refusal::BadFrame));
    let taken = [
        relay.open(A, 4, IDS[1], true),
        relay.open(A, 1, IDS[1], true),
    ];
    assert_eq!(taken, [Err(Refusal::BadFrame); 2]);

    let mut ends = Ends::default();
    let from = IDS[1].to_owned();
    ends.take(HubFrame::CircuitOpen { circuit: 2, from })
        .unwrap();
    ends.data(2, &[7; WINDOW]).unwrap();
    assert_eq!(ends.data(2, &[7]), Err(Refusal::BadFrame));
    let window = HubFrame::CircuitWindow {
        circuit: 2,
        bytes: 1,
    };
    assert_eq!(ends.take(window), Err(Refusal::BadFrame));
}

#[test]
fn each_circuit_has_its_turn_and_a_sudden_end_waits_for_none() {
    let mut relay = relay();
    for circuit in [1, 3, 5] {
        relay.open(A, circuit, IDS[1], true).unwrap();
    }
    for circuit in [2, 4, 6] {
        assert_eq!(next(&mut relay, B), open_to_b(circuit));
    }
    relay.data(A, 1, &[7; WINDOW]).unwrap();
    relay.data(A, 5, &[7; WINDOW]).unwrap();
    assert_eq!(next(&mut relay, B), data(2, DATA_CUT));
    relay.data(A, 3, &[7; 10]).unwrap();
    assert_eq!(next(&mut relay, B), data(6, DATA_CUT));
    assert_eq!(next(&mut relay, B), data(2, DATA_CUT));
    assert_eq!(next(&mut relay, B), data(4, 10));
    relay.close(A, 5, CircuitEnd::Refused).unwrap();
    assert_eq!(next(&mut relay, B), close(6, CircuitEnd::Refused));
    // This one waits for its own bytes, and for no others.
    relay.close(A, 3, CircuitEnd::Done).unwrap();
    assert_eq!(next(&mut relay, B), data(2, DATA_CUT));
    assert_eq!(next(&mut relay, B), close(4, CircuitEnd::Done));
}

#[test]
fn circuits_end_at_once_with_the_connection_of_either_machine() {
    let mut relay = relay();
    relay.open(A, 1, IDS[1], true).unwrap();
    relay.open(C, 1, IDS[0], true).unwrap();
    relay.open(A, 3, IDS[1], true).unwrap();
    for conn in [A, B, B] {
        next(&mut relay, conn).unwrap();
    }
    relay.data(A, 1, &[7; 100]).unwrap();
    relay.data(A, 3, &[7; 100]).unwrap();
    relay.close(A, 3, CircuitEnd::Done).unwrap();
    relay.leave(A);
    let gone = CircuitEnd::MachineGone;
    assert_eq!(next(&mut relay, C), close(1, gone));
    assert_eq!(next(&mut relay, B), close(2, gone));
    // It had ended before, and what was sent before that arrives.
    assert_eq!(next(&mut relay, B), data(4, 100));
    assert_eq!(next(&mut relay, B), close(4, CircuitEnd::Done));
    assert!(relay.circuits.is_empty());
    // What is still under way counts for nothing, and a new connection has none of the old circuits.
    relay.data(A, 1, &[7]).unwrap();
    relay.join(4, IDS[0]);
    assert_eq!(relay.data(4, 1, &[7]), Err(Refusal::BadFrame));
}

#[test]
fn a_circuit_that_cant_be_says_why() {
    let mut relay = relay();
    relay.leave(C);
    let unknown = CircuitEnd::UnknownMachine;
    for (circuit, to, is_known, reason) in [
        (1, IDS[2], true, CircuitEnd::Offline),
        (3, "dddddddddddd", false, unknown),
        (5, IDS[0], true, unknown),
    ] {
        relay.open(A, circuit, to, is_known).unwrap();
        // It can't know yet.
        relay.data(A, circuit, &[7; WINDOW]).unwrap();
        assert_eq!(next(&mut relay, A), close(circuit, reason));
    }
    assert!(relay.circuits.is_empty());
}

#[test]
fn one_machine_cant_use_up_another_or_the_hub() {
    let mut relay = relay();
    let count = u32::try_from(MOST_CIRCUITS).unwrap();
    let mut numbers = (1..).step_by(2);
    for _ in 0..count / 2 {
        let circuit = numbers.next().unwrap();
        relay.open(A, circuit, IDS[1], true).unwrap();
        // It counts for the other one for as long as the hub holds anything for that.
        relay.data(A, circuit, &[7]).unwrap();
        relay.close(A, circuit, CircuitEnd::Done).unwrap();
    }
    let circuit = numbers.next().unwrap();
    relay.open(A, circuit, IDS[1], true).unwrap();
    assert_eq!(next(&mut relay, A), close(circuit, CircuitEnd::TooMany));
    // The others still reach it.
    relay.open(C, 1, IDS[1], true).unwrap();
    assert_eq!(next(&mut relay, C), None);
    // Nor does it get the hub to remember refusals without end.
    let refused = numbers.find_map(|circuit| {
        relay
            .open(A, circuit, IDS[1], true)
            .err()
            .map(|it| (it, circuit))
    });
    let (refusal, circuit) = refused.unwrap();
    assert_eq!(refusal, Refusal::TooSlow);
    assert!(relay.ports[&A].circuits.len() == MOST_UNHEARD && circuit < 6 * count);
}

/// It opens one after the other and reads nothing, and the other one refuses each at once.
#[test]
fn whoever_is_called_without_end_can_still_call_and_be_called() {
    let mut relay = relay();
    let mut numbers = (1..).step_by(2);
    let refusal = loop {
        if let Err(refusal) = relay.open(A, numbers.next().unwrap(), IDS[1], true) {
            break refusal;
        }
        while let Some(said) = next(&mut relay, B) {
            if let Said::Frame(HubFrame::CircuitOpen { circuit, .. }) = said {
                relay.close(B, circuit, CircuitEnd::Refused).unwrap();
            }
        }
        assert!(relay.ports[&B].circuits.is_empty());
    };
    assert_eq!(refusal, Refusal::TooSlow);
    for (conn, to) in [(B, 2), (C, 1)] {
        relay.open(conn, 1, IDS[to], true).unwrap();
        let refused = |said| matches!(said, Said::Frame(HubFrame::CircuitClose { .. }));
        assert!(!std::iter::from_fn(|| next(&mut relay, conn)).any(refused));
    }
}

#[test]
fn a_connection_that_is_over_reaches_nobody_and_takes_nothing_from_the_next() {
    let mut relay = relay();
    relay.leave(A);
    relay.open(A, 1, IDS[1], true).unwrap();
    relay.join(4, IDS[0]);
    relay.open(A, 3, IDS[1], true).unwrap();
    assert_eq!(next(&mut relay, B), None);
    relay.open(B, 1, IDS[0], true).unwrap();
    let from = IDS[1].to_owned();
    let open = HubFrame::CircuitOpen { circuit: 2, from };
    assert_eq!(next(&mut relay, 4), Some(Said::Frame(open)));
}

#[test]
fn a_connection_without_numbers_left_is_called_no_more() {
    let mut relay = relay();
    relay.ports.get_mut(&B).unwrap().given = u32::MAX - 1;
    relay.open(A, 1, IDS[1], true).unwrap();
    assert_eq!(next(&mut relay, A), close(1, CircuitEnd::TooMany));
}

#[test]
fn whoever_is_no_longer_trusted_loses_every_circuit_at_once() {
    let mut ends = Ends::default();
    let come = |ends: &mut Ends, circuit, from: usize| {
        let from = IDS[from].to_owned();
        ends.take(HubFrame::CircuitOpen { circuit, from }).unwrap();
    };
    come(&mut ends, 2, 1);
    ends.data(2, &[7; 100]).unwrap();
    assert_eq!(ends.accept(), Some((2, IDS[1].to_owned())));
    // One that nobody has accepted yet, one that is left with something to send, and another machine's.
    let (own, left) = (ends.open(IDS[1]).unwrap(), ends.open(IDS[1]).unwrap());
    ends.write(left, &[7; 100]).unwrap();
    ends.leave(left, CircuitEnd::Done);
    while ends.next_message().is_some() {}
    come(&mut ends, 4, 1);
    come(&mut ends, 6, 2);
    ends.write(own, &[7; 100]).unwrap();
    ends.cut(IDS[1]);
    let refused = Err(CircuitEnd::Refused);
    assert_eq!(ends.read(2, &mut [0; 200]), refused);
    assert_eq!(ends.write(own, &[7]), Err(CircuitEnd::Refused));
    assert_eq!(ends.accept(), Some((6, IDS[2].to_owned())));
    let told: Vec<_> = std::iter::from_fn(|| ends.next_message()).collect();
    let reason = CircuitEnd::Refused;
    let close = |circuit| Said::Frame(MachineFrame::CircuitClose { circuit, reason });
    assert_eq!(told, [close(own), close(2), close(4)]);
    // Some of it was under way.
    ends.data(2, &[7; 100]).unwrap();
    for circuit in [2, own, 6] {
        ends.leave(circuit, CircuitEnd::Done);
    }
    while ends.next_message().is_some() {}
    assert!(ends.circuits.is_empty());
}
