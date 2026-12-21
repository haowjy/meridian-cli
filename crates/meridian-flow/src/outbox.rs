//! Bounded durable normalized per-turn JSONL outbox + 75 ms delta coalescer.
//!
//! Each turn's normalized `RunnerRuntimeEvent` stream is persisted to
//! `<home>/outbox/<turnId>.jsonl` before it is sent over WSS, so reconnects within
//! the server grace window replay strictly after `ackedSeq` with zero gaps.
//!
//! The outbox also owns the live WSS sender. Flow's event sink drops any `seq` at or
//! below the highest one it applied, so a frame sent ahead of an earlier one loses
//! the earlier one for good: assigning a `seq` and sending it happen under the same
//! lock, and the live sender is attached only after the reconnect replay is queued.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    protocol::{
        ActiveTurnRef, ProtocolV1, RunnerClientFrame, RunnerRuntimeEvent, RunnerStreamEvent,
    },
    workspace::safe_path_segment,
};

pub const DEFAULT_MAX_TURN_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_millis(75);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxEntry {
    pub thread_id: String,
    pub seq: u64,
    pub event: RunnerRuntimeEvent,
}

impl OutboxEntry {
    fn into_frame(self, turn_id: &str) -> RunnerClientFrame {
        RunnerClientFrame::Event {
            v: ProtocolV1,
            thread_id: self.thread_id,
            turn_id: turn_id.to_owned(),
            seq: self.seq,
            event: Box::new(self.event),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct TurnState {
    thread_id: String,
    last_seq: u64,
    acked_seq: u64,
    bytes: usize,
    terminal: bool,
}

pub struct TurnOutbox {
    dir: PathBuf,
    max_turn_bytes: usize,
    turns: HashMap<String, TurnState>,
    live: Option<UnboundedSender<RunnerClientFrame>>,
}

impl TurnOutbox {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with_cap(dir, DEFAULT_MAX_TURN_BYTES)
    }

    pub fn open_with_cap(dir: impl Into<PathBuf>, max_turn_bytes: usize) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let mut turns = HashMap::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(turn_id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let state = scan_turn_file(&path)?;
            if state.last_seq == 0 {
                // Nothing readable survived; there is nothing to replay.
                let _ = fs::remove_file(&path);
                continue;
            }
            turns.insert(turn_id.to_owned(), state);
        }
        Ok(Self {
            dir,
            max_turn_bytes,
            turns,
            live: None,
        })
    }

    fn path_for(&self, turn_id: &str) -> Result<PathBuf> {
        let segment = safe_path_segment(turn_id).context("invalid turnId for outbox path")?;
        Ok(self.dir.join(format!("{segment}.jsonl")))
    }

    /// Assigns the next `seq`, appends durably to `<dir>/<turnId>.jsonl`, and sends the
    /// frame when a connection is attached. Returns `Ok(None)` when a stream delta would
    /// exceed the per-turn byte cap; structural events are always kept so the turn can settle.
    pub fn append(
        &mut self,
        thread_id: &str,
        turn_id: &str,
        event: RunnerRuntimeEvent,
    ) -> Result<Option<u64>> {
        let path = self.path_for(turn_id)?;
        let state = self.turns.entry(turn_id.to_owned()).or_default();
        if state.thread_id.is_empty() {
            state.thread_id = thread_id.to_owned();
        }
        let is_terminal = event.is_terminal();
        let droppable = matches!(event, RunnerRuntimeEvent::Stream { .. });

        let next_seq = state.last_seq + 1;
        let entry = OutboxEntry {
            thread_id: state.thread_id.clone(),
            seq: next_seq,
            event,
        };
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');

        if droppable && state.bytes.saturating_add(line.len()) > self.max_turn_bytes {
            return Ok(None);
        }

        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        file.write_all(&line)?;
        file.flush()?;

        state.last_seq = next_seq;
        state.bytes = state.bytes.saturating_add(line.len());
        if is_terminal {
            state.terminal = true;
        }
        if let Some(live) = &self.live {
            let _ = live.send(entry.into_frame(turn_id));
        }
        Ok(Some(next_seq))
    }

    /// Applies `hello.ack`: drops turns the server settled, compacts to the server's
    /// cursors, queues every remaining entry on `live` in `seq` order, and only then
    /// sends new events live. Turns the server did not list replay from their start;
    /// the server drops anything it already applied.
    pub fn attach(
        &mut self,
        live: UnboundedSender<RunnerClientFrame>,
        cursors: &BTreeMap<String, u64>,
        terminal_turn_ids: &[String],
    ) -> Result<()> {
        self.discard(terminal_turn_ids);
        for (turn_id, acked_seq) in cursors {
            self.ack(turn_id, *acked_seq)?;
        }
        let mut turn_ids: Vec<String> = self.turns.keys().cloned().collect();
        turn_ids.sort();
        for turn_id in turn_ids {
            let after = cursors.get(&turn_id).copied().unwrap_or(0);
            for entry in self.replay_after(&turn_id, after)? {
                let _ = live.send(entry.into_frame(&turn_id));
            }
        }
        self.live = Some(live);
        Ok(())
    }

    /// Stops live sends; events keep accumulating on disk until the next `attach`.
    pub fn detach(&mut self) {
        self.live = None;
    }

    /// Compacts acknowledged entries (`seq <= acked_seq`) and deletes the file once terminal and fully acked.
    pub fn ack(&mut self, turn_id: &str, acked_seq: u64) -> Result<()> {
        let path = self.path_for(turn_id)?;
        let Some(state) = self.turns.get_mut(turn_id) else {
            return Ok(());
        };
        if acked_seq <= state.acked_seq {
            return Ok(());
        }
        state.acked_seq = acked_seq;
        if state.terminal && state.acked_seq >= state.last_seq {
            let _ = fs::remove_file(&path);
            self.turns.remove(turn_id);
            return Ok(());
        }
        if !path.exists() {
            return Ok(());
        }

        let remaining = read_entries_after(&path, state.acked_seq)?;
        let tmp = self.dir.join(format!(".{turn_id}.jsonl.tmp"));
        let mut new_bytes = 0usize;
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp)?;
            for item in &remaining {
                let mut line = serde_json::to_vec(item)?;
                line.push(b'\n');
                file.write_all(&line)?;
                new_bytes += line.len();
            }
            file.flush()?;
        }
        fs::rename(&tmp, &path)?;
        state.bytes = new_bytes;
        Ok(())
    }

    /// Deletes outbox files for turns the server has settled (`hello.ack.terminalTurnIds`,
    /// or a Stop the server settles on its own).
    pub fn discard(&mut self, turn_ids: &[String]) {
        for turn_id in turn_ids {
            if let Ok(path) = self.path_for(turn_id) {
                let _ = fs::remove_file(&path);
            }
            self.turns.remove(turn_id);
        }
    }

    /// Yields all durable entries for `turn_id` with `seq > acked_seq` in order.
    pub fn replay_after(&self, turn_id: &str, acked_seq: u64) -> Result<Vec<OutboxEntry>> {
        let path = self.path_for(turn_id)?;
        if !path.exists() {
            return Ok(Vec::new());
        }
        read_entries_after(&path, acked_seq)
    }

    /// Every turn this outbox still holds, for `register.activeTurns`: a turn that ended
    /// while disconnected (or before a daemon restart) must still be reported so the
    /// server can return its cursor and receive the tail.
    pub fn turns(&self) -> Vec<ActiveTurnRef> {
        self.turns
            .iter()
            .map(|(turn_id, state)| ActiveTurnRef {
                thread_id: state.thread_id.clone(),
                turn_id: turn_id.clone(),
                last_seq: state.last_seq,
            })
            .collect()
    }
}

fn scan_turn_file(path: &Path) -> Result<TurnState> {
    let file = File::open(path)?;
    let bytes = file.metadata()?.len() as usize;
    let reader = BufReader::new(file);
    let mut state = TurnState {
        bytes,
        ..Default::default()
    };
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        // Tolerate a truncated trailing line after a mid-write crash.
        let Ok(entry) = serde_json::from_str::<OutboxEntry>(&line) else {
            break;
        };
        if entry.seq > state.last_seq {
            state.last_seq = entry.seq;
        }
        state.thread_id = entry.thread_id;
        if entry.event.is_terminal() {
            state.terminal = true;
        }
    }
    Ok(state)
}

fn read_entries_after(path: &Path, acked_seq: u64) -> Result<Vec<OutboxEntry>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<OutboxEntry>(&line) else {
            break;
        };
        if entry.seq > acked_seq {
            out.push(entry);
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeltaKind {
    Text,
    Reasoning,
}

#[derive(Debug, Clone)]
struct PendingDelta {
    kind: DeltaKind,
    part_index: Option<u64>,
    text: String,
    started_at: Instant,
}

/// Coalesces adjacent `text.delta` and `reasoning.delta` events within a 75 ms window.
pub struct DeltaCoalescer {
    window: Duration,
    pending: Option<PendingDelta>,
}

impl Default for DeltaCoalescer {
    fn default() -> Self {
        Self::new(DEFAULT_COALESCE_WINDOW)
    }
}

impl DeltaCoalescer {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            pending: None,
        }
    }

    pub fn push(&mut self, event: RunnerRuntimeEvent, now: Instant) -> Vec<RunnerRuntimeEvent> {
        match event {
            RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::TextDelta { text, part_index },
            } => self.push_delta(DeltaKind::Text, part_index, text, now),
            RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::ReasoningDelta { text, part_index },
            } => self.push_delta(DeltaKind::Reasoning, part_index, text, now),
            other => {
                let mut out = Vec::with_capacity(2);
                if let Some(flushed) = self.flush() {
                    out.push(flushed);
                }
                out.push(other);
                out
            }
        }
    }

    fn push_delta(
        &mut self,
        kind: DeltaKind,
        part_index: Option<u64>,
        text: String,
        now: Instant,
    ) -> Vec<RunnerRuntimeEvent> {
        let mut out = Vec::new();
        if let Some(pending) = &mut self.pending {
            if pending.kind == kind && pending.part_index == part_index {
                pending.text.push_str(&text);
                if now.saturating_duration_since(pending.started_at) >= self.window
                    && let Some(flushed) = self.flush()
                {
                    out.push(flushed);
                }
                return out;
            }
            if let Some(flushed) = self.flush() {
                out.push(flushed);
            }
        }
        self.pending = Some(PendingDelta {
            kind,
            part_index,
            text,
            started_at: now,
        });
        out
    }

    pub fn flush_if_due(&mut self, now: Instant) -> Option<RunnerRuntimeEvent> {
        let due = self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.started_at) >= self.window);
        if due { self.flush() } else { None }
    }

    pub fn flush(&mut self) -> Option<RunnerRuntimeEvent> {
        let pending = self.pending.take()?;
        let event = match pending.kind {
            DeltaKind::Text => RunnerStreamEvent::TextDelta {
                text: pending.text,
                part_index: pending.part_index,
            },
            DeltaKind::Reasoning => RunnerStreamEvent::ReasoningDelta {
                text: pending.text,
                part_index: pending.part_index,
            },
        };
        Some(RunnerRuntimeEvent::Stream { event })
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|p| p.started_at + self.window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{RunEndedStatus, RunnerPhase};

    fn text_delta(s: &str) -> RunnerRuntimeEvent {
        RunnerRuntimeEvent::Stream {
            event: RunnerStreamEvent::TextDelta {
                text: s.into(),
                part_index: None,
            },
        }
    }

    fn reasoning_delta(s: &str) -> RunnerRuntimeEvent {
        RunnerRuntimeEvent::Stream {
            event: RunnerStreamEvent::ReasoningDelta {
                text: s.into(),
                part_index: None,
            },
        }
    }

    #[test]
    fn coalescer_merges_within_75ms_and_flushes_on_non_delta_or_deadline() {
        let mut c = DeltaCoalescer::default();
        let t0 = Instant::now();
        assert!(c.push(text_delta("Hel"), t0).is_empty());
        assert!(
            c.push(text_delta("lo "), t0 + Duration::from_millis(30))
                .is_empty()
        );
        // Switching to reasoning flushes text immediately.
        let out = c.push(reasoning_delta("hmm"), t0 + Duration::from_millis(40));
        assert_eq!(out, vec![text_delta("Hello ")]);

        // Due flush after 75 ms.
        assert!(c.flush_if_due(t0 + Duration::from_millis(100)).is_none());
        let flushed = c.flush_if_due(t0 + Duration::from_millis(120)).unwrap();
        assert_eq!(flushed, reasoning_delta("hmm"));

        // Non-delta flushes pending delta immediately.
        assert!(
            c.push(text_delta("done"), t0 + Duration::from_millis(130))
                .is_empty()
        );
        let out = c.push(
            RunnerRuntimeEvent::RunEnded {
                status: RunEndedStatus::Ok,
                finish_reason: Some("end_turn".into()),
                error: None,
            },
            t0 + Duration::from_millis(140),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], text_delta("done"));
        assert!(out[1].is_terminal());
    }

    #[test]
    fn outbox_persists_replays_acks_and_cleans_terminal_turns() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut outbox = TurnOutbox::open(dir.path()).unwrap();
            let e1 = outbox
                .append(
                    "thr_1",
                    "turn_1",
                    RunnerRuntimeEvent::Phase {
                        phase: RunnerPhase::Generating,
                    },
                )
                .unwrap()
                .unwrap();
            let e2 = outbox
                .append("thr_1", "turn_1", text_delta("abc"))
                .unwrap()
                .unwrap();
            let e3 = outbox
                .append("thr_1", "turn_1", text_delta("def"))
                .unwrap()
                .unwrap();
            assert_eq!((e1, e2, e3), (1, 2, 3));
        }

        // Reopen across simulated restart.
        let mut outbox = TurnOutbox::open(dir.path()).unwrap();
        assert_eq!(outbox.turns()[0].last_seq, 3);

        let replayed = outbox.replay_after("turn_1", 1).unwrap();
        assert_eq!(replayed.len(), 2);
        assert_eq!(replayed[0].seq, 2);
        assert_eq!(replayed[1].seq, 3);

        // Ack seq 2 truncates entries <= 2.
        outbox.ack("turn_1", 2).unwrap();
        let after_ack = outbox.replay_after("turn_1", 0).unwrap();
        assert_eq!(after_ack.len(), 1);
        assert_eq!(after_ack[0].seq, 3);

        // Append terminal event, then ack all -> file removed.
        let e4 = outbox
            .append(
                "thr_1",
                "turn_1",
                RunnerRuntimeEvent::RunEnded {
                    status: RunEndedStatus::Ok,
                    finish_reason: Some("end_turn".into()),
                    error: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(e4, 4);
        outbox.ack("turn_1", 4).unwrap();
        assert!(outbox.turns().iter().all(|t| t.turn_id != "turn_1"));
        assert!(!dir.path().join("turn_1.jsonl").exists());
    }

    #[test]
    fn attach_queues_replay_before_any_live_event() {
        let dir = tempfile::tempdir().unwrap();
        let mut outbox = TurnOutbox::open(dir.path()).unwrap();
        // Written while disconnected: stays on disk only.
        outbox.append("thr_1", "turn_1", text_delta("a")).unwrap();
        outbox.append("thr_1", "turn_1", text_delta("b")).unwrap();
        outbox
            .append("thr_2", "turn_2", text_delta("gone"))
            .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        outbox
            .attach(
                tx,
                &BTreeMap::from([("turn_1".into(), 1)]),
                &["turn_2".into()],
            )
            .unwrap();
        outbox.append("thr_1", "turn_1", text_delta("c")).unwrap();

        let mut seen = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            let RunnerClientFrame::Event {
                thread_id,
                turn_id,
                seq,
                ..
            } = frame
            else {
                panic!("expected event frame");
            };
            seen.push((thread_id, turn_id, seq));
        }
        assert_eq!(
            seen,
            vec![
                ("thr_1".into(), "turn_1".into(), 2),
                ("thr_1".into(), "turn_1".into(), 3),
            ]
        );
        assert!(outbox.turns().iter().all(|t| t.turn_id != "turn_2"));
    }

    #[test]
    fn outbox_discards_terminal_turn_ids_and_enforces_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut outbox = TurnOutbox::open_with_cap(dir.path(), 120).unwrap();
        assert!(
            outbox
                .append("thr_a", "turn_a", text_delta("first"))
                .unwrap()
                .is_some()
        );
        // Oversized non-terminal delta is dropped rather than filling disk.
        assert!(
            outbox
                .append("thr_a", "turn_a", text_delta(&"x".repeat(200)))
                .unwrap()
                .is_none()
        );
        // Terminal event is still allowed so turn settles cleanly.
        assert!(
            outbox
                .append(
                    "thr_a",
                    "turn_a",
                    RunnerRuntimeEvent::RunEnded {
                        status: RunEndedStatus::Ok,
                        finish_reason: None,
                        error: None,
                    }
                )
                .unwrap()
                .is_some()
        );

        outbox.discard(&["turn_a".into()]);
        assert!(outbox.turns().iter().all(|t| t.turn_id != "turn_a"));
        assert!(!dir.path().join("turn_a.jsonl").exists());
    }
}
