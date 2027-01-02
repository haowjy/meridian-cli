//! Why nothing comes from another machine now, as far as is known here, and what to do. **Everybody who says that a
//! machine can't be reached says it with this** (`Daemon::silence`), and nothing is decided by it: it ends no spawn and
//! withholds no request. What the hub says is told as the hub's word.

use super::Daemon;
use super::hub_problems::{problem, told};
use super::hub_trust::row;
use crate::hub::frame::CircuitEnd;
use crate::hub::peer::Failed;
use crate::wire::{HubPresence, HubProblem, ago};
use std::cell::RefCell;
use std::collections::HashMap;

/// Machines that are there and didn't let this one in when it last tried, each with the connection that it had to the
/// hub then: on another it may do so.
#[derive(Default)]
pub struct Unmet(RefCell<HashMap<String, (u64, HubProblem)>>);

impl Daemon {
    pub fn silence(&self, machine_id: &str) -> Option<HubProblem> {
        let name = self.machine_name(machine_id);
        if self.trusts(machine_id).is_none() {
            let message = format!("{name} isn't trusted here any more, so nothing of it is heard");
            let next_step = format!(
                "`meridian-next hub trust {machine_id}` trusts it again. What it runs for this machine goes on there."
            );
            return Some(problem("not_trusted", message, next_step));
        }
        if !self.link.is_connected() {
            return Some(told("hub_not_connected", &self.not_connected()));
        }
        let view = self.link.view();
        let row = row(machine_id, view.known.get(machine_id), true);
        let (code, message) = match row.presence {
            HubPresence::Online => {
                return self.unmet(machine_id);
            }
            HubPresence::Offline => {
                let seen = row.last_seen.map_or(String::new(), |at| {
                    format!(", and was last seen {}", ago(at))
                });
                let message = format!("{name} isn't connected to the hub{seen}");
                let next_step = "It is asked again by itself once it is back.";
                return Some(problem("machine_offline", message, next_step));
            }
            HubPresence::Left => (
                "machine_left",
                format!("the hub says that {name} has left it"),
            ),
            HubPresence::Revoked => (
                "machine_revoked",
                format!("the hub says that {name} was revoked there"),
            ),
            HubPresence::Absent => ("machine_unknown", format!("the hub knows no {name}")),
            HubPresence::Unknown => (
                "bad_record",
                format!("what the hub passes on as {name} isn't signed by its key"),
            ),
        };
        let next_step = format!(
            "`meridian-next hub list` shows what the hub knows. A machine that joins it again is a new one, from which \
             nothing comes that {name} ran for this one."
        );
        Some(problem(code, message, next_step))
    }

    /// How it went when it was last tried to reach that machine, or when it last reached this one.
    pub fn note_met(&self, machine_id: &str, failed: Option<&Failed>) {
        let why = failed.and_then(|failed| self.unmet_because(machine_id, failed));
        self.link.note_reached(machine_id, failed.is_none());
        let connection = self.link.connection_of(machine_id);
        let mut unmet = self.unmet.0.borrow_mut();
        let before = unmet.remove(machine_id);
        if let Some(both) = connection.zip(why) {
            unmet.insert(machine_id.to_owned(), both);
        }
        let is_news = before.as_ref() != unmet.get(machine_id);
        drop(unmet);
        if is_news {
            self.link.news.notify_waiters();
        }
    }

    fn unmet(&self, machine_id: &str) -> Option<HubProblem> {
        let unmet = self.unmet.0.borrow();
        let (connection, why) = unmet.get(machine_id)?;
        let is_same = self.link.connection_of(machine_id) == Some(*connection);
        is_same.then(|| why.clone())
    }

    /// Whether it was there and didn't let this one in.
    pub fn is_unmet(&self, machine_id: &str) -> bool {
        self.unmet(machine_id).is_some()
    }

    pub fn forget_unmet(&self, machine_id: &str) {
        self.unmet.0.borrow_mut().remove(machine_id);
    }

    fn unmet_because(&self, machine_id: &str, failed: &Failed) -> Option<HubProblem> {
        let name = self.machine_name(machine_id);
        let own = self
            .own_at_hub()
            .map_or_else(|_| self.own_id(), |it| it.name);
        Some(match failed {
            Failed::Circuit(CircuitEnd::Refused) => problem(
                "machine_unreachable",
                format!(
                    "the hub says that {name} is there and refuses this machine. Most likely it doesn't trust it"
                ),
                format!(
                    "On {name}: `meridian-next hub list` shows whether it trusts {own}, and `meridian-next hub trust \
                     {own}` has it do so."
                ),
            ),
            Failed::Unproven(_) => problem(
                "machine_unproven",
                format!("{name} is there, and {failed}"),
                "If one of the two has joined the hub anew, compare fingerprints (`meridian-next hub status`), then \
                     run `meridian-next hub trust --replace <machine>` on the other."
                    .to_owned(),
            ),
            // It may be over in a moment.
            _ => return None,
        })
    }
}
