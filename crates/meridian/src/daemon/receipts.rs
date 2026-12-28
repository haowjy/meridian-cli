//! What became of each report that a thread is owed, folded from its own journal: one entry for each report, across
//! all of its processes and assignments.
//!
//! **An intent says which reports go together, and is fixed once journaled.** It is known here by its ID and by what
//! became of it, and not by how it is carried: a message is one way, an answered `spawn wait` another.

use super::state::Debt;
use std::collections::{BTreeMap, BTreeSet};

/// How often a report is sent when nobody can tell whether it arrived. It is not sent a third time.
const MOST_UNKNOWN: u8 = 2;

/// What became of an intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Arrived,
    /// It is proved that it didn't.
    NotArrived,
    Unknown,
}

#[derive(Debug, Default)]
struct Receipt {
    /// By which intent it is on its way.
    reserved: Option<String>,
    /// How often nobody could tell.
    unknown: u8,
    /// It has arrived, or was let go of.
    is_over: bool,
}

#[derive(Debug, Default)]
pub struct Receipts {
    debts: BTreeMap<Debt, Receipt>,
    intents: BTreeMap<String, Vec<Debt>>,
    /// Those whose fate isn't known yet.
    open: BTreeSet<String>,
}

impl Receipts {
    pub fn intend(&mut self, intent: &str, debts: &[Debt]) {
        for debt in debts {
            let receipt = self.debts.entry(debt.clone()).or_default();
            receipt.reserved = Some(intent.to_owned());
        }
        self.intents.insert(intent.to_owned(), debts.to_vec());
        self.open.insert(intent.to_owned());
    }

    /// Once for each intent, but that it arrived may still be learned after nobody could tell.
    pub fn settle(&mut self, intent: &str, fate: Fate) {
        if !self.open.remove(intent) && fate != Fate::Arrived {
            return;
        }
        for debt in self.intents.get(intent).into_iter().flatten() {
            let receipt = self.debts.entry(debt.clone()).or_default();
            if receipt.reserved.as_deref() == Some(intent) {
                receipt.reserved = None;
            }
            match fate {
                Fate::Arrived => receipt.is_over = true,
                Fate::NotArrived => {}
                Fate::Unknown => receipt.unknown += 1,
            }
        }
    }

    pub fn let_go(&mut self, debts: Vec<Debt>) {
        for debt in debts {
            self.debts.entry(debt).or_default().is_over = true;
        }
    }

    pub fn is_open(&self, intent: &str) -> bool {
        self.open.contains(intent)
    }

    pub fn open_intents(&self) -> impl Iterator<Item = &str> {
        self.open.iter().map(String::as_str)
    }

    pub fn debts_of(&self, intent: &str) -> &[Debt] {
        self.intents.get(intent).map_or(&[], Vec::as_slice)
    }

    /// Whether it keeps an assignment open: a report whose fate stays unknown doesn't.
    pub fn is_held(&self, debt: &Debt) -> bool {
        let is_held = |it: &Receipt| !it.is_over && it.unknown < MOST_UNKNOWN;
        self.debts.get(debt).is_none_or(is_held)
    }

    /// Whether a wait can still take it.
    pub fn is_free(&self, debt: &Debt) -> bool {
        let is_free = |it: &Receipt| !it.is_over && it.reserved.is_none();
        self.debts.get(debt).is_none_or(is_free)
    }

    pub fn is_on_its_way(&self, debt: &Debt) -> bool {
        let receipt = self.debts.get(debt);
        receipt.is_some_and(|it| !it.is_over && it.reserved.is_some())
    }

    /// It was sent before, and may have arrived.
    pub fn may_have_arrived(&self, debt: &Debt) -> bool {
        self.debts.get(debt).is_some_and(|it| it.unknown > 0)
    }

    /// Those that aren't sent again though nobody can tell whether they arrived.
    pub fn uncertain(&self) -> impl Iterator<Item = &Debt> {
        let is_uncertain = |it: &Receipt| !it.is_over && it.unknown >= MOST_UNKNOWN;
        let debts = self.debts.iter();
        debts.filter(move |(_, it)| is_uncertain(it)).map(|it| it.0)
    }
}
