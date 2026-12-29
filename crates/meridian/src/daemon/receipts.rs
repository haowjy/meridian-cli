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

#[derive(Debug)]
struct Intent {
    debts: Vec<Debt>,
    fate: Option<Fate>,
}

#[derive(Debug, Default)]
pub struct Receipts {
    debts: BTreeMap<Debt, Receipt>,
    intents: BTreeMap<String, Intent>,
    /// Those whose fate isn't known yet.
    open: BTreeSet<String>,
}

impl Receipts {
    pub fn intend(&mut self, intent: &str, debts: &[Debt]) {
        for debt in debts {
            let receipt = self.debts.entry(debt.clone()).or_default();
            receipt.reserved = Some(intent.to_owned());
        }
        let debts = debts.to_vec();
        let made = Intent { debts, fate: None };
        self.intents.insert(intent.to_owned(), made);
        self.open.insert(intent.to_owned());
    }

    /// Once for each intent, but what became of it may still be learned after nobody could tell. The same may be said again.
    pub fn settle(&mut self, intent: &str, fate: Fate) {
        self.open.remove(intent);
        let Some(it) = self.intents.get_mut(intent) else {
            return;
        };
        let is_news = match it.fate {
            None => true,
            Some(Fate::Unknown) => fate != Fate::Unknown,
            Some(Fate::NotArrived) => fate == Fate::Arrived,
            Some(Fate::Arrived) => false,
        };
        if !is_news {
            return;
        }
        let was_unknown = it.fate.replace(fate) == Some(Fate::Unknown);
        for debt in &it.debts {
            let receipt = self.debts.entry(debt.clone()).or_default();
            if receipt.reserved.as_deref() == Some(intent) {
                receipt.reserved = None;
            }
            match fate {
                Fate::Arrived => receipt.is_over = true,
                Fate::NotArrived if was_unknown => receipt.unknown -= 1,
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

    pub fn debts_of(&self, intent: &str) -> &[Debt] {
        self.intents.get(intent).map_or(&[], |it| &it.debts)
    }

    pub fn open_intents(&self) -> impl Iterator<Item = &str> {
        self.open.iter().map(String::as_str)
    }

    /// Whether it keeps an assignment open: a report whose fate stays unknown doesn't.
    pub fn keeps_open(&self, debt: &Debt) -> bool {
        let keeps_open = |it: &Receipt| !it.is_over && it.unknown < MOST_UNKNOWN;
        self.debts.get(debt).is_none_or(keeps_open)
    }

    /// Whether nothing is left to do about it, for good.
    pub fn is_over(&self, debt: &Debt) -> bool {
        self.debts.get(debt).is_some_and(|it| it.is_over)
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

    /// Those that were given before, and nobody can tell whether they arrived.
    pub fn unsure(&self) -> impl Iterator<Item = &Debt> {
        let debts = self.debts.keys();
        debts.filter(|it| self.may_have_arrived(it))
    }

    /// It was sent before, and nobody can tell whether it arrived.
    pub fn may_have_arrived(&self, debt: &Debt) -> bool {
        let is_unsure = |it: &Receipt| !it.is_over && it.unknown > 0;
        self.debts.get(debt).is_some_and(is_unsure)
    }

    /// Those that aren't sent again though nobody can tell whether they arrived.
    pub fn uncertain(&self) -> impl Iterator<Item = &Debt> {
        let is_uncertain = |it: &Receipt| !it.is_over && it.unknown >= MOST_UNKNOWN;
        let debts = self.debts.iter();
        debts.filter(move |(_, it)| is_uncertain(it)).map(|it| it.0)
    }
}

#[cfg(test)]
mod tests {
    use super::{Fate, Receipts};
    use crate::daemon::state::Debt;

    #[test]
    fn the_reports_of_one_batch_go_ways_of_their_own() {
        let [first, second] = ["p2", "p3"].map(|spawn| Debt {
            spawn: spawn.to_owned(),
            assignment: "a".to_owned(),
        });
        let mut receipts = Receipts::default();
        receipts.intend("batch", &[first.clone(), second.clone()]);
        assert!(receipts.is_on_its_way(&first) && !receipts.is_free(&second));
        receipts.settle("batch", Fate::Unknown);
        // A wait takes one of them, and the other is sent again.
        receipts.intend("wait", std::slice::from_ref(&first));
        receipts.settle("wait", Fate::Arrived);
        assert!(receipts.is_over(&first) && !receipts.keeps_open(&first));
        assert!(receipts.is_free(&second) && receipts.keeps_open(&second));
        assert_eq!(receipts.unsure().collect::<Vec<_>>(), [&second]);
        receipts.intend("again", std::slice::from_ref(&second));
        receipts.settle("again", Fate::Unknown);
        assert!(!receipts.keeps_open(&second) && !receipts.is_over(&second));
        assert_eq!(receipts.uncertain().collect::<Vec<_>>(), [&second]);
        // Proof that the first of the two arrived after all.
        receipts.settle("batch", Fate::Arrived);
        assert!(receipts.is_over(&second) && receipts.uncertain().next().is_none());
    }
}
