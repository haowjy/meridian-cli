//! Replays the recorded Claude logs (`fixtures/claude/*/log.txt`, see its README) through
//! the machine, as a daemon would: each input line the fixture recorded becomes the intent
//! that would have produced it, and the line the machine asks the holder to write is
//! what goes into the log.

mod launch;
mod replay;

use meridian_harness::claude::Machine;
use meridian_harness::{
    AskId, Control, Decision, Exit, HarnessEvent, HolderAction, Input, Intent, IntentId, IntentRef,
    IntentState, LogRecord, Output, StdioMachine,
};
use serde_json::Value;

#[derive(Debug, Clone)]
pub enum Step {
    Out(String),
    In(String),
    Record(LogRecord),
}

pub fn fixture(name: &str) -> Vec<Step> {
    let path = format!(
        "{}/tests/fixtures/claude/{name}/log.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    text.lines()
        .map(|line| {
            if let Some(rest) = line.strip_prefix("< ") {
                Step::Out(rest.into())
            } else if let Some(rest) = line.strip_prefix("> ") {
                Step::In(rest.into())
            } else if let Some(code) = line.strip_prefix("!exit ") {
                Step::Record(LogRecord::Exit(Exit {
                    code: Some(code.parse().unwrap()),
                    signal: None,
                    incomplete_cleanup: false,
                }))
            } else if let Some(signal) = line.strip_prefix("!signal ") {
                Step::Record(LogRecord::Control(Control::Signal {
                    signal: signal.parse().unwrap(),
                }))
            } else if line == "!stop" {
                Step::Record(LogRecord::Control(Control::Stop))
            } else {
                panic!("{path}: unreadable line {line}")
            }
        })
        .collect()
}

pub const FIXTURES: [&str; 8] = [
    "late-answer",
    "interrupt-control",
    "sigint",
    "deny",
    "holder-daemon-restart",
    "midturn",
    "resume",
    "flow-partial-stream",
];

/// The intent a recorded input line stands for; `None` for a line Meridian never sends.
pub fn intent_for(line: &str) -> Option<Intent> {
    let value: Value = serde_json::from_str(line).unwrap();
    let text = |v: &Value| v.as_str().unwrap().to_string();
    match value["type"].as_str()? {
        "user" => Some(Intent::SendTurn {
            id: IntentId(text(&value["uuid"])),
            text: text(&value["message"]["content"]),
        }),
        "control_request" if value["request"]["subtype"] == "interrupt" => {
            Some(Intent::Interrupt {
                id: IntentId(text(&value["request_id"])),
            })
        }
        "control_response" => {
            let response = &value["response"]["response"];
            let decision = match response["behavior"].as_str()? {
                // The recorded answers repeat the asked input; `None` exercises that default.
                "allow" => Decision::Allow {
                    updated_input: None,
                },
                _ => Decision::Deny {
                    message: text(&response["message"]),
                },
            };
            Some(Intent::Answer {
                ask: AskId(text(&value["response"]["request_id"])),
                decision,
            })
        }
        _ => None,
    }
}

fn intent_ref(intent: &Intent) -> Option<IntentRef> {
    match intent {
        Intent::SendTurn { id, .. } => Some(IntentRef::Turn(id.clone())),
        Intent::Interrupt { id } => Some(IntentRef::Interrupt(id.clone())),
        Intent::Answer { ask, .. } => Some(IntentRef::Answer(ask.clone())),
        Intent::End => None,
    }
}

/// A daemon driving one machine, keeping the holder's log as the holder would.
#[derive(Default)]
pub struct Daemon {
    pub machine: Machine,
    pub log: Vec<LogRecord>,
    pub outputs: Vec<Output>,
    pub journaled: Vec<IntentRef>,
}

impl Daemon {
    pub fn feed(&mut self, input: Input) -> Vec<Output> {
        let (machine, outputs) = std::mem::take(&mut self.machine).step(input);
        self.machine = machine;
        self.outputs.extend(outputs.iter().cloned());
        outputs
    }

    pub fn record(&mut self, record: LogRecord) {
        self.log.push(record.clone());
        self.feed(Input::Log(record));
    }

    /// Hands the intent to the machine and logs the line it asks for, if any.
    pub fn intend(&mut self, intent: Intent) -> Option<String> {
        self.journaled.extend(intent_ref(&intent));
        let line = self
            .feed(Input::Intent(intent))
            .into_iter()
            .find_map(|o| match o {
                Output::Holder(HolderAction::WriteLine(line)) => Some(line),
                _ => None,
            });
        if let Some(line) = &line {
            self.record(LogRecord::Input(line.clone()));
        }
        line
    }

    pub fn step(&mut self, step: &Step) {
        match step {
            Step::Out(line) => self.record(LogRecord::Stdout(line.clone())),
            Step::In(line) => match intent_for(line) {
                Some(intent) => {
                    self.intend(intent);
                }
                None => self.record(LogRecord::Input(line.clone())),
            },
            Step::Record(record) => self.record(record.clone()),
        }
    }

    /// A new daemon after this one died: replay the whole log, then reconcile the intents
    /// it journaled and had not seen settle.
    pub fn restarted(&self) -> Daemon {
        let mut next = Daemon {
            journaled: self.journaled.clone(),
            ..Daemon::default()
        };
        for record in &self.log {
            next.record(record.clone());
        }
        let settled: Vec<&IntentRef> = self
            .outputs
            .iter()
            .filter_map(|o| match o {
                Output::Intent { intent, state } if *state != IntentState::Sent => Some(intent),
                _ => None,
            })
            .collect();
        let pending = (self.journaled.iter())
            .filter(|i| !settled.contains(i))
            .cloned()
            .collect();
        next.feed(Input::Restarted { pending });
        next
    }
}

pub fn play(steps: &[Step]) -> Daemon {
    let mut daemon = Daemon::default();
    for step in steps {
        daemon.step(step);
    }
    daemon
}

/// One short line per output, to compare against an expected list.
pub fn show(output: &Output) -> String {
    match output {
        Output::Event(event) => {
            let name = serde_json::to_value(event).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_string();
            let detail = match event {
                HarnessEvent::TurnStarted { intent } => {
                    intent.as_ref().map(|i| i.0.clone()).unwrap_or_default()
                }
                HarnessEvent::Phase { phase } => format!("{phase:?}"),
                HarnessEvent::Stream { kind, text } => {
                    format!("{kind:?} {}", text.chars().take(24).collect::<String>())
                }
                HarnessEvent::ToolStart { name, .. } => name.clone(),
                HarnessEvent::ToolEnd { is_error, .. } => {
                    (if *is_error { "error" } else { "ok" }).into()
                }
                HarnessEvent::AskOpened { ask } => ask.tool_name.clone(),
                HarnessEvent::AskClosed { reason, .. } => format!("{reason:?}"),
                HarnessEvent::TurnEnded {
                    outcome, intents, ..
                } => {
                    let ids: Vec<&str> = intents.iter().map(|i| i.0.as_str()).collect();
                    format!("{outcome:?} {}", ids.join(","))
                }
                HarnessEvent::HarnessExited { exit } => format!("{:?}", exit.code),
                HarnessEvent::NativeBound { .. }
                | HarnessEvent::ModelsDiscovered { .. }
                | HarnessEvent::ResponseCompleted { .. } => String::new(),
            };
            format!("{name} {detail}").trim_end().to_string()
        }
        Output::Holder(HolderAction::WriteLine(line)) => {
            let value: Value = serde_json::from_str(line).unwrap();
            format!("write {}", value["type"].as_str().unwrap())
        }
        Output::Holder(HolderAction::Control(control)) => format!("holder {control:?}"),
        Output::Intent { intent, state } => {
            let name = match intent {
                IntentRef::Turn(id) => format!("turn {}", id.0),
                IntentRef::Interrupt(id) => format!("interrupt {}", id.0),
                IntentRef::Answer(_) => "answer".into(),
            };
            format!("{name} {state:?}")
        }
    }
}

pub fn shown(outputs: &[Output]) -> Vec<String> {
    outputs.iter().map(show).collect()
}
