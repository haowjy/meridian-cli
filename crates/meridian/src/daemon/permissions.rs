//! What a spawn asks permission for. Only the person decides, in `attach` or with `spawn answer` (`thread.answer` is
//! the owner's alone in `registry.rs`).
//!
//! **A request goes by its process and its line in that process's log** ([`Permission::id`]). A harness may give its
//! own ID again.

use super::process::ANSWER_LIMIT_MS;
use super::requests::{Asked, invalid};
use super::state::Fact;
use super::{Daemon, Shared};
use crate::wire::{ClientResponse, CommandKind, Permission, now_ms};
use std::io;

/// One that nobody answered in time may still be there: its shim can be away, or its machine.
fn is_in_time(it: &Permission) -> bool {
    now_ms() < it.opened_ms + ANSWER_LIMIT_MS
}

/// The person's answer.
pub struct Decision {
    pub handle: String,
    pub id: String,
    pub allow: bool,
    pub message: Option<String>,
}

impl Daemon {
    pub fn decide(
        &self,
        asked: &Asked,
        spawn: &Shared,
        decision: Decision,
    ) -> io::Result<ClientResponse> {
        let mut spawn = spawn.borrow_mut();
        let Decision {
            handle,
            id,
            allow,
            message,
        } = decision;
        let mut open = spawn.state.process.permissions.iter();
        let is_open = |it: &&Permission| it.id == id && is_in_time(it);
        let request = open.find(is_open).ok_or_else(|| {
            invalid(format!(
                "{handle} has no open permission request {id}. One is over once it was answered, or after 4 minutes: \
                 `{} spawn show {handle}` shows what it asks for now",
                asked.caller.program()
            ))
        })?;
        let command = CommandKind::Answer {
            request_id: request.harness_id.clone(),
            allow,
            message,
        };
        let done = ClientResponse::Done;
        spawn.record_request(vec![Fact::Command { command }], asked.record(&done)?)?;
        Ok(done)
    }
}
