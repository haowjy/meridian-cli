//! Circuits, as `frame.rs` describes them, at both ends of a connection: [`Relay`] is the hub's half, and [`Ends`]
//! a machine's. They decide and do no I/O: they are told what came, and asked for the next thing to send once it
//! can go. So nothing here grows with what a slow connection still has to be told.
//!
//! Windows go from one machine to the other: the hub holds no bytes that the reader hasn't asked for, and no more
//! than a window of them. What a connection carries goes in this order: windows and sudden ends, then a turn for each
//! circuit in which it sends one frame.

use super::frame::{CircuitEnd, DATA_CUT, HubFrame, MOST_CIRCUITS, MachineFrame, Refusal, WINDOW};
use super::presence::Conn;
use crate::machine::is_machine_id;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

/// A reader that takes nothing for this long, while bytes wait for it, loses the circuit.
const SLOW: Duration = Duration::from_secs(60);
/// Of the circuits that a machine may have, those that one other machine may open to it.
const MOST_FROM_ONE: usize = MOST_CIRCUITS / 2;
/// The hub tells a sender of its window only once there is this much of it.
const WINDOW_STEP: usize = WINDOW / 4;
/// What a machine keeps of one circuit beyond what may be sent, before its writer has to wait.
const MOST_UNSENT: usize = 64 << 10;
/// What can be written after the other machine has closed the circuit, until its last bytes are read: all that a TLS
/// handshake has left to say, and little of anything else.
const MOST_LOST: usize = 16 << 10;

/// What goes in one WebSocket message.
#[derive(Debug, PartialEq)]
pub enum Said<F> {
    Frame(F),
    /// A binary message, whole.
    Data(Vec<u8>),
}

/// Bytes that wait. Kept as bytes and not as the pieces they came in, which could be of one byte each.
#[derive(Debug, Default)]
struct Queue(VecDeque<u8>);

impl Queue {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn put(&mut self, bytes: &[u8]) {
        self.0.extend(bytes);
    }

    fn take(&mut self, room: &mut [u8]) -> usize {
        let taken = room.len().min(self.len());
        // Not `read`, which stops where the ring begins again.
        let read = std::io::Read::read_exact(&mut self.0, &mut room[..taken]);
        read.expect("there are that many");
        if self.is_empty() {
            self.clear();
        }
        taken
    }

    /// As a message, for the circuit with this number.
    fn take_data(&mut self, circuit: u32, most: usize) -> Vec<u8> {
        let length = self.len().min(most).min(DATA_CUT);
        let mut message = vec![0; 4 + length];
        message[..4].copy_from_slice(&circuit.to_be_bytes());
        self.take(&mut message[4..]);
        message
    }

    /// With its memory: most circuits are idle most of the time.
    fn clear(&mut self) -> usize {
        std::mem::take(&mut self.0).len()
    }
}

fn frame_size(bytes: usize) -> u32 {
    u32::try_from(bytes).expect("no more than a window")
}

/// Never reused, unlike a circuit's numbers on two connections.
type Id = u64;

/// One of the two machines on a circuit.
#[derive(Debug)]
struct End {
    conn: Conn,
    /// Of the circuit, on this connection.
    number: u32,
    /// Nothing goes to it any more, and nothing it says counts.
    is_gone: bool,
    /// It knows of the circuit.
    is_told: bool,
    /// On their way to it.
    queue: Queue,
    /// Sent to it, and not yet granted anew.
    unread: usize,
    /// Since when it takes nothing, if there are any.
    since: Instant,
    /// What it may send more, and wasn't told yet.
    window: usize,
    /// To be told once the queue is empty.
    ending: Option<CircuitEnd>,
}

impl End {
    fn waiting(&self) -> usize {
        self.queue.len() + self.unread
    }

    /// It is about to hear of a sudden end, and may still speak of the circuit until then.
    fn is_cut(&self) -> bool {
        self.ending.is_some_and(|reason| reason != CircuitEnd::Done)
    }
}

#[derive(Debug)]
struct Circuit {
    /// Who opened it.
    from: String,
    /// The opener's end, then the other.
    ends: [End; 2],
}

/// A machine's connection.
#[derive(Debug)]
struct Port {
    machine_id: String,
    /// The last number that the machine chose, and the last that the hub did.
    opened: u32,
    given: u32,
    /// By number, those that aren't over for this machine.
    circuits: BTreeMap<u32, Id>,
    /// Those that count for it, over or not.
    count: usize,
    /// Those with a window or a sudden end to be told.
    first: BTreeSet<Id>,
    /// Those with anything else, the next one first.
    turns: VecDeque<Id>,
}

/// All circuits of a hub.
#[derive(Debug, Default)]
pub struct Relay {
    ports: BTreeMap<Conn, Port>,
    /// By machine ID, and only those that take circuits.
    present: BTreeMap<String, Conn>,
    circuits: BTreeMap<Id, Circuit>,
    last: Id,
    woken: BTreeSet<Conn>,
}

impl Relay {
    /// This machine takes circuits. False when it has said so before.
    pub fn join(&mut self, conn: Conn, machine_id: &str) -> bool {
        if self.ports.contains_key(&conn) {
            return false;
        }
        if let Some(old) = self.present.insert(machine_id.to_owned(), conn) {
            self.leave(old);
        }
        let port = Port {
            machine_id: machine_id.to_owned(),
            opened: 0,
            given: 0,
            circuits: BTreeMap::new(),
            count: 0,
            first: BTreeSet::new(),
            turns: VecDeque::new(),
        };
        self.ports.insert(conn, port);
        true
    }

    /// The connection is over, or is to be. Nothing that comes on it counts any more.
    pub fn leave(&mut self, conn: Conn) {
        let Some(port) = self.ports.remove(&conn) else {
            return;
        };
        if self.present.get(&port.machine_id) == Some(&conn) {
            self.present.remove(&port.machine_id);
        }
        for id in port.circuits.into_values() {
            let side = self.side(id, conn);
            self.circuit(id).ends[side].is_gone = true;
            self.cut(id, 1 - side, CircuitEnd::MachineGone);
            self.forget(id);
        }
    }

    /// Connections that have something to send now.
    pub fn take_woken(&mut self) -> BTreeSet<Conn> {
        std::mem::take(&mut self.woken)
    }

    fn circuit(&mut self, id: Id) -> &mut Circuit {
        self.circuits.get_mut(&id).expect("a port names no other")
    }

    fn side(&mut self, id: Id, conn: Conn) -> usize {
        usize::from(self.circuit(id).ends[0].conn != conn)
    }

    /// The circuit with this number, unless it is over.
    fn find(&mut self, conn: Conn, number: u32) -> Result<Option<(Id, usize)>, Refusal> {
        let Some(port) = self.ports.get(&conn) else {
            return Ok(None);
        };
        if let Some(id) = port.circuits.get(&number).copied() {
            return Ok(Some((id, self.side(id, conn))));
        }
        let last = [port.given, port.opened][number as usize % 2];
        match number <= last {
            true => Ok(None),
            false => Err(Refusal::BadFrame),
        }
    }

    /// `is_known` says whether the hub has that machine at all.
    pub fn open(
        &mut self,
        now: Instant,
        conn: Conn,
        number: u32,
        to: &str,
        is_known: bool,
    ) -> Result<(), Refusal> {
        let Some(port) = self.ports.get_mut(&conn) else {
            return Ok(());
        };
        if number.is_multiple_of(2) || number <= port.opened {
            return Err(Refusal::BadFrame);
        }
        port.opened = number;
        // It opens more and more, and doesn't read that it gets none.
        if port.count >= 2 * MOST_CIRCUITS {
            return Err(Refusal::TooSlow);
        }
        let from = port.machine_id.clone();
        let is_full = port.count >= MOST_CIRCUITS;
        let other = self.present.get(to).copied();
        let refused = match other {
            _ if !is_known || to == from => Some(CircuitEnd::UnknownMachine),
            None => Some(CircuitEnd::Offline),
            Some(other) if is_full || !self.has_room(other, &from) => Some(CircuitEnd::TooMany),
            Some(_) => None,
        };
        self.last += 1;
        let id = self.last;
        let end = |conn, number| End {
            conn,
            number,
            is_gone: false,
            is_told: false,
            queue: Queue::default(),
            unread: 0,
            since: now,
            window: 0,
            ending: None,
        };
        let mut own = end(conn, number);
        own.is_told = true;
        // No connection has the number 0.
        let mut others = end(0, 0);
        others.is_gone = true;
        if let Some(conn) = other.filter(|_| refused.is_none()) {
            let port = self.ports.get_mut(&conn).expect("who is present has one");
            port.given += 2;
            port.count += 1;
            port.circuits.insert(port.given, id);
            others = end(conn, port.given);
        }
        let ends = [own, others];
        self.circuits.insert(id, Circuit { from, ends });
        let port = self.ports.get_mut(&conn).expect("it was there just now");
        port.count += 1;
        port.circuits.insert(number, id);
        match refused {
            Some(reason) => self.cut(id, 0, reason),
            None => self.turn(id, 1),
        }
        Ok(())
    }

    /// For one more circuit from this machine.
    fn has_room(&self, conn: Conn, from: &str) -> bool {
        let port = &self.ports[&conn];
        let is_from = |id: &&Id| self.circuits[id].from == from;
        port.count < MOST_CIRCUITS && port.circuits.values().filter(is_from).count() < MOST_FROM_ONE
    }

    pub fn data(
        &mut self,
        now: Instant,
        conn: Conn,
        number: u32,
        bytes: &[u8],
    ) -> Result<(), Refusal> {
        let Some((id, side)) = self.find(conn, number)? else {
            return Ok(());
        };
        let ends = &mut self.circuit(id).ends;
        // It was sent before the writer hears of the end, and nobody reads it.
        if ends[1 - side].is_gone || ends[1 - side].is_cut() {
            return Ok(());
        }
        let used = ends[1 - side].waiting() + ends[side].window;
        if used + bytes.len() > WINDOW {
            return Err(Refusal::BadFrame);
        }
        let reader = &mut ends[1 - side];
        if reader.waiting() == 0 {
            reader.since = now;
        }
        reader.queue.put(bytes);
        self.turn(id, 1 - side);
        Ok(())
    }

    pub fn window(
        &mut self,
        now: Instant,
        conn: Conn,
        number: u32,
        bytes: u32,
    ) -> Result<(), Refusal> {
        let Some((id, side)) = self.find(conn, number)? else {
            return Ok(());
        };
        let bytes = bytes as usize;
        let reader = &mut self.circuit(id).ends[side];
        if reader.is_cut() {
            return Ok(());
        }
        if bytes == 0 || bytes > reader.unread {
            return Err(Refusal::BadFrame);
        }
        reader.unread -= bytes;
        reader.since = now;
        self.widen(id, 1 - side, bytes);
        Ok(())
    }

    /// A machine wants no more of it.
    pub fn close(&mut self, conn: Conn, number: u32, reason: CircuitEnd) -> Result<(), Refusal> {
        let Some((id, side)) = self.find(conn, number)? else {
            return Ok(());
        };
        let own = &mut self.circuit(id).ends[side];
        own.is_gone = true;
        own.queue.clear();
        own.unread = 0;
        let port = self.ports.get_mut(&conn).expect("it was found there");
        port.circuits.remove(&number);
        port.first.remove(&id);
        port.turns.retain(|it| *it != id);
        if reason == CircuitEnd::Done {
            let other = &mut self.circuit(id).ends[1 - side];
            other.ending.get_or_insert(CircuitEnd::Done);
            self.turn(id, 1 - side);
        } else {
            self.cut(id, 1 - side, CircuitEnd::Refused);
        }
        self.forget(id);
        Ok(())
    }

    /// Time has passed.
    pub fn tick(&mut self, now: Instant) {
        let is_slow = |end: &End| {
            !end.is_gone && end.waiting() > 0 && now.saturating_duration_since(end.since) >= SLOW
        };
        let slow = self.circuits.iter();
        let slow = slow.filter(|(_, circuit)| circuit.ends.iter().any(is_slow));
        for id in slow.map(|(id, _)| *id).collect::<Vec<_>>() {
            for side in [0, 1] {
                self.cut(id, side, CircuitEnd::SlowSubscriber);
            }
            self.forget(id);
        }
    }

    /// This end may send more.
    fn widen(&mut self, id: Id, side: usize, bytes: usize) {
        let end = &mut self.circuit(id).ends[side];
        if end.is_gone {
            return;
        }
        end.window += bytes;
        if end.window >= WINDOW_STEP {
            let conn = end.conn;
            self.wake(conn, |port| {
                port.first.insert(id);
            });
        }
    }

    /// There is something for this end that waits its turn.
    fn turn(&mut self, id: Id, side: usize) {
        let end = &self.circuit(id).ends[side];
        if end.is_gone {
            return;
        }
        let conn = end.conn;
        self.wake(conn, |port| {
            if !port.turns.contains(&id) {
                port.turns.push_back(id);
            }
        });
    }

    fn wake(&mut self, conn: Conn, what: impl FnOnce(&mut Port)) {
        if let Some(port) = self.ports.get_mut(&conn) {
            what(port);
            self.woken.insert(conn);
        }
    }

    /// It is over for this end at once, whatever still waited.
    fn cut(&mut self, id: Id, side: usize, reason: CircuitEnd) {
        let end = &mut self.circuit(id).ends[side];
        if end.is_gone {
            return;
        }
        end.queue.clear();
        end.unread = 0;
        end.ending = Some(reason);
        // It never hears of a circuit that is over already.
        end.is_gone = !end.is_told;
        let conn = end.conn;
        let is_told = end.is_told;
        self.wake(conn, |port| {
            port.turns.retain(|it| *it != id);
            if is_told {
                port.first.insert(id);
            }
        });
    }

    /// If it is over for both.
    fn forget(&mut self, id: Id) {
        if !self.circuit(id).ends.iter().all(|end| end.is_gone) {
            return;
        }
        let circuit = self.circuits.remove(&id).expect("it was there just now");
        for end in circuit.ends {
            if let Some(port) = self.ports.get_mut(&end.conn) {
                port.count -= 1;
                port.circuits.remove(&end.number);
            }
        }
    }

    /// Tell this end that it is over, if nothing goes before that.
    fn ending(&mut self, id: Id, side: usize) -> Option<HubFrame> {
        let end = &mut self.circuit(id).ends[side];
        let reason = end.ending.filter(|_| end.is_told && end.queue.is_empty())?;
        end.is_gone = true;
        let (conn, circuit) = (end.conn, end.number);
        let port = self.ports.get_mut(&conn).expect("it is asked for");
        port.circuits.remove(&circuit);
        port.first.remove(&id);
        port.turns.retain(|it| *it != id);
        self.forget(id);
        Some(HubFrame::CircuitClose { circuit, reason })
    }

    /// What goes before anything else.
    pub fn next_first(&mut self, conn: Conn) -> Option<HubFrame> {
        let id = self.ports.get_mut(&conn)?.first.pop_first()?;
        let side = self.side(id, conn);
        if let Some(ending) = self.ending(id, side) {
            return Some(ending);
        }
        let end = &mut self.circuit(id).ends[side];
        Some(HubFrame::CircuitWindow {
            circuit: end.number,
            bytes: frame_size(std::mem::take(&mut end.window)),
        })
    }

    /// What goes when nothing else does: one frame of the circuit whose turn it is.
    pub fn next_turn(&mut self, conn: Conn) -> Option<Said<HubFrame>> {
        let id = self.ports.get_mut(&conn)?.turns.pop_front()?;
        let side = self.side(id, conn);
        if let Some(ending) = self.ending(id, side) {
            return Some(Said::Frame(ending));
        }
        let end = &mut self.circuit(id).ends[side];
        let is_more = |end: &End| !end.queue.is_empty() || end.ending.is_some();
        if !end.is_told {
            end.is_told = true;
            let circuit = end.number;
            // An opening is so small that what comes with it needs no turn of its own.
            if is_more(end) {
                self.wake(conn, |port| port.turns.push_front(id));
            }
            let from = self.circuit(id).from.clone();
            return Some(Said::Frame(HubFrame::CircuitOpen { circuit, from }));
        }
        let data = end.queue.take_data(end.number, usize::MAX);
        end.unread += data.len() - 4;
        if is_more(end) {
            self.turn(id, side);
        }
        Some(Said::Data(data))
    }
}

/// What a machine has of one circuit.
#[derive(Debug)]
struct Own {
    /// The machine it is for, until the hub is told of it.
    unsaid: Option<String>,
    unsent: Queue,
    /// How much more may be sent.
    window: usize,
    unread: Queue,
    /// Taken by the reader, and not granted anew yet.
    taken: usize,
    /// Nobody reads or writes it here any more, and the hub is told so once the rest is sent.
    left: Option<CircuitEnd>,
    /// As the hub says, or because its connection is gone.
    over: Option<CircuitEnd>,
}

impl Own {
    fn new(unsaid: Option<String>) -> Self {
        Self {
            unsaid,
            unsent: Queue::default(),
            window: WINDOW,
            unread: Queue::default(),
            taken: 0,
            left: None,
            over: None,
        }
    }

    fn has_turn(&self) -> bool {
        match self.unsent.is_empty() {
            true => self.unsaid.is_some() || self.left.is_some(),
            false => self.unsaid.is_some() || self.window > 0,
        }
    }
}

/// The circuits of a machine, on one connection to its hub.
#[derive(Debug, Default)]
pub struct Ends {
    /// The hub knows circuits. Until then everything waits.
    is_ready: bool,
    is_over: bool,
    /// The last number that this machine chose, and the last that the hub did.
    opened: u32,
    given: u32,
    circuits: BTreeMap<u32, Own>,
    /// Opened by others, and accepted by nobody yet.
    arrived: VecDeque<(u32, String)>,
    /// Those with a window to be told.
    first: BTreeSet<u32>,
    turns: VecDeque<u32>,
    woken: BTreeSet<u32>,
}

impl Ends {
    pub fn is_ready(&self) -> bool {
        self.is_ready
    }

    pub fn is_over(&self) -> bool {
        self.is_over
    }

    /// Circuits whose reader or writer can go on now.
    pub fn take_woken(&mut self) -> BTreeSet<u32> {
        std::mem::take(&mut self.woken)
    }

    fn own(&mut self, number: u32) -> &mut Own {
        let own = self.circuits.get_mut(&number);
        own.expect("it is there until it is left")
    }

    fn turn(&mut self, number: u32) {
        if self.own(number).has_turn() && !self.turns.contains(&number) {
            self.turns.push_back(number);
        }
    }

    fn grant(&mut self, number: u32, bytes: usize) {
        let own = self.own(number);
        own.taken += bytes;
        if own.taken > 0 && own.over.is_none() {
            self.first.insert(number);
        }
    }

    fn forget(&mut self, number: u32) {
        self.circuits.remove(&number);
        self.first.remove(&number);
        self.turns.retain(|it| *it != number);
        self.woken.remove(&number);
    }

    /// Returns the number of the new circuit, on which can be written at once.
    pub fn open(&mut self, to: &str) -> Result<u32, CircuitEnd> {
        if self.is_over {
            return Err(CircuitEnd::HubGone);
        }
        let live = self.circuits.values().filter(|own| own.over.is_none());
        let next = match self.opened {
            0 => Some(1),
            last => last.checked_add(2),
        };
        // The hub would refuse it too, and end the connection after too many of these.
        let number = next.filter(|_| live.count() < MOST_CIRCUITS);
        let number = number.ok_or(CircuitEnd::TooMany)?;
        self.opened = number;
        self.circuits.insert(number, Own::new(Some(to.to_owned())));
        self.turn(number);
        Ok(number)
    }

    /// The next one that another machine has opened, and which one that is, as the hub says.
    pub fn accept(&mut self) -> Option<(u32, String)> {
        self.arrived.pop_front()
    }

    /// How many bytes were taken. With none, the writer has to wait.
    pub fn write(&mut self, number: u32, bytes: &[u8]) -> Result<usize, CircuitEnd> {
        let own = self.own(number);
        if let Some(over) = own.over {
            // As if it crossed with the end of the circuit: an error now could hide the reason for that end, which was
            // said before it and isn't read yet.
            let lost = bytes.len().min(own.window);
            own.window -= lost;
            return (lost > 0).then_some(lost).ok_or(over);
        }
        let taken = bytes.len().min(MOST_UNSENT - own.unsent.len());
        own.unsent.put(&bytes[..taken]);
        self.turn(number);
        Ok(taken)
    }

    /// How many bytes there were: none once the other machine has closed it, and `None` when the reader has to wait.
    pub fn read(&mut self, number: u32, room: &mut [u8]) -> Result<Option<usize>, CircuitEnd> {
        let own = self.own(number);
        if !own.unread.is_empty() {
            let read = own.unread.take(room);
            self.grant(number, read);
            return Ok(Some(read));
        }
        match own.over {
            None => Ok(None),
            Some(CircuitEnd::Done) => {
                own.window = 0;
                Ok(Some(0))
            }
            Some(over) => Err(over),
        }
    }

    /// Nobody reads or writes it here any more. What was written is still sent when the reason is `done`.
    pub fn leave(&mut self, number: u32, reason: CircuitEnd) {
        let own = self.own(number);
        if own.over.is_some() {
            return self.forget(number);
        }
        own.left = Some(reason);
        if reason != CircuitEnd::Done {
            own.unsent.clear();
        }
        let dropped = own.unread.clear();
        self.grant(number, dropped);
        self.turn(number);
    }

    /// What the hub says of circuits. Other frames come back.
    pub fn take(&mut self, frame: HubFrame) -> Result<Option<HubFrame>, Refusal> {
        match frame {
            HubFrame::Circuits => self.is_ready = true,
            HubFrame::CircuitOpen { circuit, from } => self.opened(circuit, from)?,
            HubFrame::CircuitWindow { circuit, bytes } => {
                if let Some(own) = self.find(circuit)? {
                    own.window += bytes as usize;
                    if bytes == 0 || own.window > WINDOW {
                        return Err(Refusal::BadFrame);
                    }
                    self.turn(circuit);
                }
            }
            HubFrame::CircuitClose { circuit, reason } => {
                if self.find(circuit)?.is_some() {
                    self.end(circuit, reason);
                }
            }
            other => return Ok(Some(other)),
        }
        Ok(None)
    }

    /// The circuit with this number, unless the hub has said that it is over.
    fn find(&mut self, number: u32) -> Result<Option<&mut Own>, Refusal> {
        let last = [self.given, self.opened][number as usize % 2];
        if number > last {
            return Err(Refusal::BadFrame);
        }
        let own = self.circuits.get_mut(&number);
        Ok(own.filter(|own| own.over.is_none()))
    }

    fn opened(&mut self, number: u32, from: String) -> Result<(), Refusal> {
        let others = self.circuits.iter();
        let others = others.filter(|(it, own)| **it % 2 == 0 && own.over.is_none());
        if number % 2 == 1
            || number <= self.given
            || !is_machine_id(&from)
            || others.count() >= MOST_CIRCUITS
        {
            return Err(Refusal::BadFrame);
        }
        self.given = number;
        self.circuits.insert(number, Own::new(None));
        self.arrived.push_back((number, from));
        Ok(())
    }

    pub fn data(&mut self, number: u32, bytes: &[u8]) -> Result<(), Refusal> {
        let Some(own) = self.find(number)? else {
            return Ok(());
        };
        if own.unread.len() + own.taken + bytes.len() > WINDOW {
            return Err(Refusal::BadFrame);
        }
        if own.left.is_some() {
            // Whoever sends these may read what is still to go there only once it is rid of them.
            self.grant(number, bytes.len());
            return Ok(());
        }
        own.unread.put(bytes);
        self.woken.insert(number);
        Ok(())
    }

    fn end(&mut self, number: u32, reason: CircuitEnd) {
        let own = self.own(number);
        let is_left = own.left.is_some();
        own.over = Some(reason);
        own.unsent.clear();
        if reason == CircuitEnd::Done {
            own.window = own.window.min(MOST_LOST);
        } else {
            own.window = 0;
            own.unread.clear();
        }
        let before = self.arrived.len();
        // What nobody has accepted yet takes memory only while it counts at the hub.
        self.arrived.retain(|(it, _)| *it != number);
        if is_left || self.arrived.len() < before {
            return self.forget(number);
        }
        self.first.remove(&number);
        self.turns.retain(|it| *it != number);
        self.woken.insert(number);
    }

    /// The connection to the hub is gone, and all circuits with it.
    pub fn end_all(&mut self) {
        self.is_over = true;
        let live = self.circuits.iter().filter(|(_, own)| own.over.is_none());
        for number in live.map(|(number, _)| *number).collect::<Vec<_>>() {
            self.end(number, CircuitEnd::HubGone);
        }
    }

    /// The next message for the hub: windows, then a turn for each circuit.
    pub fn next_message(&mut self) -> Option<Said<MachineFrame>> {
        if !self.is_ready {
            return None;
        }
        if let Some(circuit) = self.first.pop_first() {
            let bytes = frame_size(std::mem::take(&mut self.own(circuit).taken));
            let window = MachineFrame::CircuitWindow { circuit, bytes };
            return Some(Said::Frame(window));
        }
        loop {
            let circuit = self.turns.pop_front()?;
            let own = self.own(circuit);
            if own.unsent.is_empty()
                && let Some(reason) = own.left
            {
                let is_said = own.unsaid.is_none();
                self.forget(circuit);
                match is_said {
                    true => {
                        let close = MachineFrame::CircuitClose { circuit, reason };
                        return Some(Said::Frame(close));
                    }
                    // Nobody ever knew of it.
                    false => continue,
                }
            }
            if let Some(to) = own.unsaid.take() {
                if own.has_turn() {
                    self.turns.push_front(circuit);
                }
                return Some(Said::Frame(MachineFrame::CircuitOpen { circuit, to }));
            }
            let data = own.unsent.take_data(circuit, own.window);
            own.window -= data.len() - 4;
            self.woken.insert(circuit);
            self.turn(circuit);
            return Some(Said::Data(data));
        }
    }
}

#[cfg(test)]
mod tests;
