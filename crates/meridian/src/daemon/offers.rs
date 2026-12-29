//! What a person's chat was given beside its prompts, folded from the journal of the conversation that got it.
//!
//! **An offer is an intent as every other is** (`receipts.rs`), and carries held messages and permission requests as well.
//! It is journaled before it is sent, its text never. The chat's client says what became of it, and no clock does. When
//! the process that took it has ended, nobody can tell, and the next client that has the conversation is asked once more.

use super::receipts::Fate;
use super::state::Ask;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatOffer {
    /// The process that takes it, by its thread, which needn't be the conversation's own.
    pub thread: String,
    pub proc_num: u32,
    pub native_id: String,
    /// The held messages in it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<Ask>,
}

#[derive(Debug)]
struct Made {
    offer: ChatOffer,
    is_open: bool,
}

impl ChatOffer {
    pub fn is_with(&self, process: &(String, u32)) -> bool {
        (&self.thread, self.proc_num) == (&process.0, process.1)
    }
}

/// Those that a client may still say something new of.
#[derive(Debug, Default)]
pub struct Offers(BTreeMap<String, Made>);

impl Offers {
    pub fn make(&mut self, id: &str, offer: ChatOffer) {
        let is_open = true;
        self.0.insert(id.to_owned(), Made { offer, is_open });
    }

    /// Of an open one that nobody can tell of, another client may know more. What is said after that is the last word.
    pub fn settle(&mut self, id: &str, fate: Fate) {
        match self.0.get_mut(id) {
            Some(made) if made.is_open && fate == Fate::Unknown => made.is_open = false,
            _ => drop(self.0.remove(id)),
        }
    }

    pub fn get(&self, id: &str) -> Option<&ChatOffer> {
        self.0.get(id).map(|it| &it.offer)
    }

    /// Those that the client in this process may know more of than anybody here.
    pub fn unknown_to(&self, process: &(String, u32)) -> impl Iterator<Item = &str> {
        let may_know = |it: &Made| !it.is_open || it.offer.is_with(process);
        let made = self.0.iter().filter(move |(_, it)| may_know(it));
        made.map(|(id, _)| id.as_str())
    }

    /// Nobody has said yet what became of these.
    pub fn open(&self) -> impl Iterator<Item = (&str, &ChatOffer)> {
        let open = self.0.iter().filter(|(_, it)| it.is_open);
        open.map(|(id, it)| (id.as_str(), &it.offer))
    }
}
