//! Circuits, as `frame.rs` describes them, at both ends of a connection: [`Relay`] is the hub's half, and [`Ends`]
//! a machine's. They decide and do no I/O: they are told what came, and asked for the next thing to send once it
//! can go. So nothing here grows with what a slow connection still has to be told.
//!
//! Windows go from one machine to the other: the hub holds no bytes that the reader hasn't asked for, and no more
//! than a window of them. What a connection carries goes in this order: windows and sudden ends, then a turn for each
//! circuit in which it sends one frame.
//!
//! **The hub keeps what it must still say of a circuit in that circuit**, and makes the frame when it can go. Never
//! queue one: whoever opens and closes circuits without end would fill the memory for a machine that reads slowly.
//!
//! **A circuit counts for each of its two machines until it is over for that one** (`Port::circuits`). Counting what
//! the hub still holds for one machine for the other one too would let whoever reads nothing use up everybody it
//! calls.
//!
//! **A machine is in the relay from its accepted `hello` until its connection ends** (`Relay::join`, `leave`), and no
//! frame brings it back in: one that was revoked or driven out would use it.

use super::frame::{
    CircuitEnd, DATA_CUT, HubFrame, MOST_CIRCUITS, MOST_FROM_ONE, MOST_UNHEARD, MachineFrame,
    Refusal, WINDOW, WINDOW_STEP,
};
use super::presence::Conn;
use crate::machine::is_machine_id;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// What a machine keeps of one circuit beyond what may be sent, before its writer has to wait.
const MOST_UNSENT: usize = 64 << 10;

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
    /// By number, those that aren't over for this machine: all that count for it. What waits for it is in these, so
    /// their number bounds that.
    circuits: BTreeMap<u32, Id>,
    /// Those with a window or a sudden end to be told.
    first: BTreeSet<Id>,
    /// Those with anything else, the next one first.
    turns: VecDeque<Id>,
}

/// All circuits of a hub.
#[derive(Debug, Default)]
pub struct Relay {
    ports: BTreeMap<Conn, Port>,
    /// By machine ID.
    present: BTreeMap<String, Conn>,
    circuits: BTreeMap<Id, Circuit>,
    last: Id,
    woken: BTreeSet<Conn>,
}

impl Relay {
    /// The machine is let in on this connection, and takes part until [`leave`](Self::leave): there is no other way in.
    pub fn join(&mut self, conn: Conn, machine_id: &str) {
        if let Some(old) = self.present.insert(machine_id.to_owned(), conn) {
            self.leave(old);
        }
        let port = Port {
            machine_id: machine_id.to_owned(),
            opened: 0,
            given: 0,
            circuits: BTreeMap::new(),
            first: BTreeSet::new(),
            turns: VecDeque::new(),
        };
        self.ports.insert(conn, port);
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
            self.cut(id, 1 - side, CircuitEnd::MachineGone);
            self.end(id, side);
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
        if port.circuits.len() >= MOST_UNHEARD {
            return Err(Refusal::TooSlow);
        }
        let from = port.machine_id.clone();
        let is_full = port.circuits.len() >= MOST_CIRCUITS;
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
            port.circuits.insert(port.given, id);
            others = end(conn, port.given);
        }
        let ends = [own, others];
        self.circuits.insert(id, Circuit { from, ends });
        let port = self.ports.get_mut(&conn).expect("it was there just now");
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
        port.circuits.len() < MOST_CIRCUITS
            && port.circuits.values().filter(is_from).count() < MOST_FROM_ONE
            // As good as never: they last for days of nothing but openings, and a new connection has them all again.
            && port.given.checked_add(2).is_some()
    }

    pub fn data(&mut self, conn: Conn, number: u32, bytes: &[u8]) -> Result<(), Refusal> {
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
        ends[1 - side].queue.put(bytes);
        self.turn(id, 1 - side);
        Ok(())
    }

    pub fn window(&mut self, conn: Conn, number: u32, bytes: u32) -> Result<(), Refusal> {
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
        self.widen(id, 1 - side, bytes);
        Ok(())
    }

    /// A machine wants no more of it.
    pub fn close(&mut self, conn: Conn, number: u32, reason: CircuitEnd) -> Result<(), Refusal> {
        let Some((id, side)) = self.find(conn, number)? else {
            return Ok(());
        };
        if reason == CircuitEnd::Done {
            let other = &mut self.circuit(id).ends[1 - side];
            other.ending.get_or_insert(CircuitEnd::Done);
            self.turn(id, 1 - side);
        } else {
            self.cut(id, 1 - side, CircuitEnd::Refused);
        }
        self.end(id, side);
        Ok(())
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

    /// This end is to hear that it is over, before anything that still waits for it.
    fn cut(&mut self, id: Id, side: usize, reason: CircuitEnd) {
        let end = &mut self.circuit(id).ends[side];
        if end.is_gone {
            return;
        }
        // It never hears of a circuit that is over already.
        if !end.is_told {
            return self.end(id, side);
        }
        end.queue.clear();
        end.unread = 0;
        end.ending = Some(reason);
        let conn = end.conn;
        self.wake(conn, |port| {
            port.turns.retain(|it| *it != id);
            port.first.insert(id);
        });
    }

    /// It is over for this end. The circuit goes with the second.
    fn end(&mut self, id: Id, side: usize) {
        let ends = &mut self.circuit(id).ends;
        let end = &mut ends[side];
        end.is_gone = true;
        end.queue.clear();
        let (conn, number) = (end.conn, end.number);
        if ends[1 - side].is_gone {
            self.circuits.remove(&id);
        }
        if let Some(port) = self.ports.get_mut(&conn) {
            port.circuits.remove(&number);
            port.first.remove(&id);
            port.turns.retain(|it| *it != id);
        }
    }

    /// Tell this end that it is over, if nothing goes before that.
    fn ending(&mut self, id: Id, side: usize) -> Option<HubFrame> {
        let end = &mut self.circuit(id).ends[side];
        let reason = end.ending.filter(|_| end.is_told && end.queue.is_empty())?;
        let circuit = end.number;
        self.end(id, side);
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
    /// The other machine: the one it is for, or the one it comes from as the hub says.
    with: String,
    /// The hub knows of it.
    is_said: bool,
    unsent: Queue,
    /// How much more may be sent.
    window: usize,
    unread: Queue,
    /// Taken by the reader, and not granted anew yet.
    taken: usize,
    /// Nobody reads or writes it here any more, and the hub is told so once the rest is sent.
    left: Option<CircuitEnd>,
    /// As the hub says, because its connection is gone, or because this machine has cut it.
    over: Option<CircuitEnd>,
}

impl Own {
    fn new(with: String, is_said: bool) -> Self {
        Self {
            with,
            is_said,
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
            true => !self.is_said || self.left.is_some(),
            false => !self.is_said || self.window > 0,
        }
    }
}

/// The circuits of a machine, on one connection to its hub.
#[derive(Debug, Default)]
pub struct Ends {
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
        self.circuits.insert(number, Own::new(to.to_owned(), false));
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
            return Err(over);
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
            Some(CircuitEnd::Done) => Ok(Some(0)),
            Some(over) => Err(over),
        }
    }

    /// Nobody reads or writes it here any more. What was written is still sent when the reason is `done`.
    pub fn leave(&mut self, number: u32, reason: CircuitEnd) {
        let is_over = self.is_over;
        let own = self.own(number);
        if own.over.is_some() {
            if own.left.is_none() || is_over {
                return self.forget(number);
            }
            // It was cut here, and the hub is still to be told.
            own.over = None;
            return;
        }
        own.left = Some(reason);
        if reason != CircuitEnd::Done {
            own.unsent.clear();
        }
        let dropped = own.unread.clear();
        self.grant(number, dropped);
        self.turn(number);
    }

    /// Every circuit with this machine is over now, whoever opened it and whoever has it.
    pub fn cut(&mut self, machine_id: &str) {
        let live = self.circuits.iter();
        let live = live.filter(|(_, own)| own.with == machine_id && own.over.is_none());
        for number in live.map(|(number, _)| *number).collect::<Vec<_>>() {
            let before = self.arrived.len();
            self.arrived.retain(|(it, _)| *it != number);
            let has_arrived = self.arrived.len() < before;
            let own = self.own(number);
            let is_held = own.left.is_none() && !has_arrived;
            own.unsent.clear();
            own.unread.clear();
            own.left = Some(CircuitEnd::Refused);
            own.over = is_held.then_some(CircuitEnd::Refused);
            self.first.remove(&number);
            self.turn(number);
            if is_held {
                self.woken.insert(number);
            }
        }
    }

    /// What the hub says of circuits. Other frames come back.
    pub fn take(&mut self, frame: HubFrame) -> Result<Option<HubFrame>, Refusal> {
        match frame {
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
        self.circuits.insert(number, Own::new(from.clone(), true));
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
        if reason != CircuitEnd::Done {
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
                let is_said = own.is_said;
                match own.over {
                    None => self.forget(circuit),
                    // Cut, and somebody still has it.
                    Some(_) => own.left = None,
                }
                match is_said {
                    true => {
                        let close = MachineFrame::CircuitClose { circuit, reason };
                        return Some(Said::Frame(close));
                    }
                    // Nobody ever knew of it.
                    false => continue,
                }
            }
            if !std::mem::replace(&mut own.is_said, true) {
                let to = own.with.clone();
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
