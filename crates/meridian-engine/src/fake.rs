//! The fake CLI that tests drive: it takes [`FakeLine`]s and prints the engine's own events.

use crate::LaunchMode;
use crate::contract::{
    AdapterStep, ChatClient, CliAdapter, Harness, HarnessCapabilities, LaunchError, LaunchPlan,
    LaunchRequest, NewInstructions, SessionMode, Surroundings,
};
use crate::events::HarnessEvent;
use crate::policy::{Approval, Policy};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

const HOME: &str = "FAKE_HOME";

pub(crate) struct Fake;

impl Harness for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn session_variable(&self) -> Option<&'static str> {
        None
    }

    fn store(&self, cli: Surroundings) -> Option<PathBuf> {
        Some(cli.set(HOME).unwrap_or_else(|| cli.home().join(".fake")))
    }

    fn store_variables(&self) -> &'static [&'static str] {
        &[HOME]
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: false,
            can_join_mid_execution: true,
            supports_permissions: true,
            reports_background: true,
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            needs_whole_session_id: false,
            late_results_follow_the_screen: false,
            chat_client: ChatClient::InTheTui,
            closing_check: false,
            default_cache_lifetime_secs: None,
            min_version: "0",
            new_instructions: NewInstructions::Taken,
        }
    }

    /// Nothing that it does needs any leave.
    fn holds(&self, _: Approval) -> bool {
        true
    }

    fn leaves_open(&self, _: &Policy, _: LaunchMode) -> Vec<String> {
        Vec::new()
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let args = match &request.mode {
            SessionMode::Resume(id) => vec!["--resume".into(), id.into()],
            SessionMode::Fork(id) => vec!["--fork".into(), id.into()],
            SessionMode::Fresh => Vec::new(),
        };
        LaunchPlan::new(self, request, "fake_agent", args, Some(HOME))
    }

    fn adapter(&self, _: &LaunchRequest) -> Box<dyn CliAdapter> {
        Box::new(FakeAdapter)
    }
}

/// What the fake CLI is told.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FakeLine {
    Message {
        id: String,
        text: String,
        join: bool,
    },
    Answer {
        id: String,
        allow: bool,
    },
    Interrupt,
}

struct FakeAdapter;

fn tell_fake(line: &FakeLine) -> AdapterStep {
    AdapterStep {
        lines_to_write: vec![json!(line).to_string()],
        ..Default::default()
    }
}

impl CliAdapter for FakeAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        Fake.capabilities()
    }

    fn on_stdout_line(&mut self, line: &str) -> AdapterStep {
        let event = serde_json::from_str(line)
            .unwrap_or_else(|_| HarnessEvent::unknown("unreadable", &json!(line)));
        AdapterStep {
            events: vec![event],
            ..Default::default()
        }
    }

    fn on_send_message(&mut self, id: &str, text: &str, join: bool) -> AdapterStep {
        let (id, text) = (id.to_owned(), text.to_owned());
        tell_fake(&FakeLine::Message { id, text, join })
    }

    fn on_answer_permission(&mut self, id: &str, allow: bool, _: Option<&str>) -> AdapterStep {
        let id = id.to_owned();
        tell_fake(&FakeLine::Answer { id, allow })
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        tell_fake(&FakeLine::Interrupt)
    }

    fn on_tick(&mut self, _: u64) -> AdapterStep {
        AdapterStep::default()
    }
}
