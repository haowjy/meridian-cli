//! A CLI that this build can't run, by the name that its threads have in a journal: one that a later build knows or an
//! earlier one knew, or that only Python Meridian ran. **So a name that isn't known makes no journal, and no answer of another
//! machine, unreadable.** Whatever would start it is refused (`HarnessKind::is_known`).

use crate::contract::{
    ChatClient, CliAdapter, Harness, HarnessCapabilities, LaunchError, LaunchPlan, LaunchRequest,
    NewInstructions, Unknown,
};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Kept for as long as the program runs, once for each name.
pub(crate) fn named(name: &str) -> &'static Unknown {
    static KNOWN: Mutex<BTreeMap<String, &'static Unknown>> = Mutex::new(BTreeMap::new());
    let mut known = KNOWN.lock().expect("nothing panics while it is held");
    let make = || {
        let name = Box::leak(name.to_owned().into_boxed_str());
        &*Box::leak(Box::new(Unknown { name }))
    };
    known.entry(name.to_owned()).or_insert_with(make)
}

/// As little as can be: a build that knows it may have one running.
impl Harness for Unknown {
    fn name(&self) -> &'static str {
        self.name
    }

    fn session_variable(&self) -> Option<&'static str> {
        None
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: false,
            can_join_mid_execution: false,
            supports_permissions: false,
            reports_background: false,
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

    fn plan_launch(&self, _: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let cli = self.name();
        Err(LaunchError::UnknownCli { cli })
    }

    fn adapter(&self, _: &LaunchRequest) -> Box<dyn CliAdapter> {
        unreachable!("nothing plans a launch of it")
    }
}
