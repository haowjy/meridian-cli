//! `meridian-next hub trust`: what would be trusted is shown to a person, who says yes to it.
//!
//! **What was shown goes back with the yes**: the machine's ID, name and fingerprint. The hub may show something else by
//! then, and the daemon refuses that.

use super::own::add_problem;
use crate::client::{Client, code_of, program, unexpected};
use crate::command::{Args, Reply};
use meridian::limits::Claim;
use meridian::wire::{
    ClientRequest, ClientResponse, HubCandidate, HubChange, HubConnection, HubMachines, HubProblem,
    HubTrust, HubTrustChange,
};
use serde::Serialize;
use serde_json::json;
use std::io::{self, IsTerminal, Write};

pub enum Trust {
    /// Ask the person of each whether its fingerprint is the same there.
    Compare {
        machines: Vec<String>,
        replace: bool,
    },
    /// Ask once, of all that the hub shows.
    All,
    /// Nobody has to be asked: the fingerprint is there, or trust is taken away.
    Ask(Box<ClientRequest>),
}

#[derive(Default, Serialize)]
struct Outcome {
    machines: Vec<HubTrustChange>,
    /// Those that the person didn't say yes to.
    declined: Vec<HubCandidate>,
    /// Those that they weren't asked about, or that couldn't be trusted after all.
    skipped: Vec<HubProblem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    runs_here: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    runs_there: Vec<String>,
    /// Not all that the person said yes to is trusted.
    #[serde(skip)]
    failed: bool,
}

impl Outcome {
    fn add(&mut self, answer: ClientResponse) -> io::Result<()> {
        let ClientResponse::HubTrust(HubTrust {
            machine,
            runs_here,
            runs_there,
        }) = answer
        else {
            return Err(unexpected(&answer));
        };
        self.machines.push(machine);
        self.runs_here.extend(runs_here);
        self.runs_there.extend(runs_there);
        Ok(())
    }

    /// Trust it as it was shown. When that fails, the others are still to come.
    async fn trust(
        &mut self,
        client: &Client,
        shown: HubCandidate,
        replace: bool,
    ) -> io::Result<()> {
        let called = called(&shown);
        let request = ClientRequest::HubTrust {
            machine: shown.machine_id,
            name: Some(shown.name),
            fingerprint: shown.fingerprint,
            replace,
        };
        match client.ask(request).await {
            Ok(answer) => self.add(answer),
            Err(why) => {
                self.failed = true;
                self.skipped.push(HubProblem {
                    code: code_of(&why).to_owned(),
                    message: format!("{called} wasn't trusted: {why}"),
                    next_step: String::new(),
                });
                Ok(())
            }
        }
    }
}

impl Trust {
    pub fn parse(mut args: Args) -> Result<Self, String> {
        let (all, replace, remove) = (
            args.flag("--all"),
            args.flag("--replace"),
            args.flag("--remove"),
        );
        let fingerprint = args.value("--fingerprint")?;
        if [all, replace, remove].iter().filter(|it| **it).count() > 1 {
            return Err("--all, --replace and --remove don't go together".to_owned());
        }
        if (all || remove) && fingerprint.is_some() {
            return Err("--fingerprint is for trusting one machine".to_owned());
        }
        if all {
            let [] = args.positional("no machine with --all")?;
            return Ok(Self::All);
        }
        if remove {
            let [machine] = args.positional("one machine with --remove")?;
            return Ok(Self::Ask(Box::new(ClientRequest::HubDistrust { machine })));
        }
        if let Some(fingerprint) = fingerprint {
            let [machine] = args.positional("one machine with --fingerprint")?;
            return Ok(Self::Ask(Box::new(ClientRequest::HubTrust {
                machine,
                name: None,
                fingerprint,
                replace,
            })));
        }
        let machines = args.words()?;
        if machines.is_empty() {
            return Err("expected one machine or more, or --all".to_owned());
        }
        Ok(Self::Compare { machines, replace })
    }

    pub async fn perform(self, client: &Client, json: bool) -> io::Result<Reply> {
        let is_all = matches!(self, Self::All);
        let outcome = match self {
            Self::Compare { machines, replace } => compare(client, &machines, replace).await?,
            Self::All => trust_all(client).await?,
            Self::Ask(request) => {
                let mut outcome = Outcome::default();
                outcome.add(client.ask(*request).await?)?;
                outcome
            }
        };
        let code = outcome.failed || !outcome.declined.is_empty();
        let text = match json {
            true => json!(outcome).to_string(),
            false => describe(is_all, &outcome),
        };
        Ok(Reply::new(text, json, code.into()))
    }
}

/// Every name is looked up before the first question, so that a bad one changes nothing.
async fn compare(client: &Client, machines: &[String], replace: bool) -> io::Result<Outcome> {
    let mut candidates: Vec<HubCandidate> = Vec::new();
    for machine in machines {
        let request = ClientRequest::HubCandidate {
            machine: machine.clone(),
            replace,
        };
        let candidate = match client.ask(request).await? {
            ClientResponse::HubCandidate(candidate) => candidate,
            other => return Err(unexpected(&other)),
        };
        let mut others = candidates.iter();
        // By its name and by its ID.
        if others.any(|it| it.machine_id == candidate.machine_id) {
            continue;
        }
        if let Some(other) = candidates.iter().find(|it| is_mixed_up(it, &candidate)) {
            return Err(io::Error::other(format!(
                "the hub shows {} and {}, and nothing may mean two machines. Trust one of them",
                called(other),
                called(&candidate)
            )));
        }
        candidates.push(candidate);
    }
    let is_open =
        |it: &HubCandidate| it.trusted_fingerprint.as_deref() != Some(it.fingerprint.as_str());
    let open = candidates.iter().filter(|it| is_open(it)).count();
    if let Some(first) = candidates.iter().find(|it| is_open(it))
        && !has_person()
    {
        let option = if replace { " --replace" } else { "" };
        // By its ID: what a name that looks like an ID means depends on where it is given.
        let (name, id) = (&first.name, &first.machine_id);
        let each = if open > 1 { ", for each of them" } else { "" };
        return Err(io::Error::other(format!(
            "without a terminal nobody can compare fingerprints here. Run `meridian-next hub status` on {name}, and \
             give what it shows: `meridian-next hub trust{option} {id} --fingerprint <fingerprint>`{each}"
        )));
    }
    let mut outcome = Outcome::default();
    let mut asked = 0;
    for candidate in candidates {
        if is_open(&candidate) {
            asked += 1;
            let place = match open {
                1 => String::new(),
                _ => format!("{asked} of {open}: "),
            };
            if !is_same(&place, &candidate)? {
                outcome.declined.push(candidate);
                continue;
            }
        }
        outcome.trust(client, candidate, replace).await?;
    }
    Ok(outcome)
}

/// Trusting one would make it impossible to trust the other.
fn is_mixed_up(one: &HubCandidate, other: &HubCandidate) -> bool {
    one.name == other.name || one.name == other.machine_id || other.name == one.machine_id
}

fn is_same(place: &str, candidate: &HubCandidate) -> io::Result<bool> {
    let name = &candidate.name;
    let mut text = format!("{place}{}\n", described(candidate));
    if let Some(old) = &candidate.trusted_fingerprint {
        text += &format!("Trusted until now: {}\n", grouped(old));
    }
    text += &format!(
        "Fingerprint:       {}\n\n\
         The hub passed this on, and could have passed on another machine's. Run `meridian-next hub status`\n\
         on {name} itself and compare the whole fingerprint with the one it shows there.\n\
         Is it the same? Type yes to trust it: ",
        grouped(&candidate.fingerprint)
    );
    says_yes(&text)
}

async fn trust_all(client: &Client) -> io::Result<Outcome> {
    // An agent may ask for the list, and is told before anything is asked of a person.
    if !matches!(client.origin.claim, Claim::Owner) {
        return Err(io::Error::other(
            "only this machine's owner, at a shell, says whom it trusts",
        ));
    }
    let list = match client.ask(ClientRequest::HubList).await? {
        ClientResponse::HubMachines(list) => list,
        other => return Err(unexpected(&other)),
    };
    // Until then it isn't known to be all of them.
    if let Some(why) = why_unknown(list.connection) {
        return Err(io::Error::other(why));
    }
    let (candidates, skipped) = sort_out(list);
    let mut outcome = Outcome {
        skipped,
        ..Outcome::default()
    };
    if candidates.is_empty() {
        return Ok(outcome);
    }
    if !has_person() {
        return Err(io::Error::other(
            "--all asks a person whether they are sure, and there is no terminal here. Trust each machine with what \
             `meridian-next hub status` shows there: `meridian-next hub trust <machine> --fingerprint <fingerprint>`",
        ));
    }
    if !says_yes(&warning(&candidates))? {
        outcome.declined = candidates;
        return Ok(outcome);
    }
    for candidate in candidates {
        outcome.trust(client, candidate, false).await?;
    }
    Ok(outcome)
}

/// Those that can be trusted together, and what is wrong with others.
fn sort_out(list: HubMachines) -> (Vec<HubCandidate>, Vec<HubProblem>) {
    let (mut candidates, mut skipped) = (Vec::new(), Vec::new());
    for machine in list.machines {
        if let Some(problem) = machine.problem {
            skipped.push(problem);
        } else if !machine.trusted
            && let (Some(name), Some(kind), Some(fingerprint)) =
                (machine.name, machine.kind, machine.fingerprint)
        {
            candidates.push(HubCandidate {
                machine_id: machine.machine_id,
                name,
                kind,
                fingerprint,
                trusted_fingerprint: None,
            });
        }
    }
    (candidates, skipped)
}

fn warning(candidates: &[HubCandidate]) -> String {
    let mut text = "This would trust:\n".to_owned();
    for it in candidates {
        text += &format!("  {}\n    {}\n", described(it), grouped(&it.fingerprint));
    }
    let warning = "\
        WARNING: nobody has compared these fingerprints. Whoever controls the hub could have put a machine of\n\
        their own in this list. Once you trust it, it can run agents on this machine as you, and they can read\n\
        and change whatever you can.";
    let warning = match has_colour() {
        true => format!("\x1b[1;31m{warning}\x1b[0m"),
        false => warning.to_owned(),
    };
    text + &format!(
        "\n{warning}\n\n\
         `meridian-next hub trust <machine>...` compares them one by one instead.\n\
         Are you sure you want to trust everything listed here? Type yes: "
    )
}

/// On the terminal's own terms, and those of <https://no-color.org>.
fn has_colour() -> bool {
    let is_set = |name| std::env::var_os(name).is_some_and(|it| !it.is_empty());
    let is_dumb = std::env::var_os("TERM").is_some_and(|it| it == "dumb");
    io::stderr().is_terminal() && !is_set("NO_COLOR") && !is_dumb
}

fn has_person() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// The end of the input is a no.
fn says_yes(question: &str) -> io::Result<bool> {
    let mut out = io::stderr();
    write!(out, "{question}")?;
    out.flush()?;
    let mut answer = String::new();
    let length = io::stdin().read_line(&mut answer)?;
    // What follows begins a line of its own.
    writeln!(out, "{}", if length == 0 { "\n" } else { "" })?;
    Ok(answer.trim().eq_ignore_ascii_case("yes"))
}

fn called(it: &HubCandidate) -> String {
    format!("{} ({})", it.name, it.machine_id)
}

fn described(it: &HubCandidate) -> String {
    format!("{} ({} {})", it.name, it.kind.name(), it.machine_id)
}

/// In groups that people can compare, and still one word to copy.
pub fn grouped(fingerprint: &str) -> String {
    let groups = fingerprint.as_bytes().chunks(4);
    let groups: Vec<_> = groups.map(String::from_utf8_lossy).collect();
    groups.join("-")
}

/// Why a list of the hub's machines doesn't have them all, if it doesn't.
pub fn why_unknown(connection: HubConnection) -> Option<String> {
    let why = match connection {
        HubConnection::Connected => return None,
        HubConnection::NotJoined => {
            "This machine is in no hub. `meridian-next hub join <address>` joins one."
        }
        HubConnection::Connecting => {
            "The connection to the hub is only being made, so nobody can say yet who is there. Ask again in a moment."
        }
        HubConnection::Waiting | HubConnection::Unusable => {
            return Some(format!(
                "There is no connection to the hub, so nobody can say who is there. `{} hub status` says why.",
                program()
            ));
        }
    };
    Some(why.to_owned())
}

fn describe(is_all: bool, outcome: &Outcome) -> String {
    let mut lines = Vec::new();
    for machine in &outcome.machines {
        let (name, id) = (&machine.name, &machine.machine_id);
        lines.push(match machine.change {
            HubChange::Trusted if is_all => {
                format!("Trusted {name} ({id}): {}", grouped(&machine.fingerprint))
            }
            HubChange::Trusted => format!("Trusted {name} ({id})."),
            HubChange::Replaced => format!("Trusted {name} ({id}) with its new key, and no longer the old one."),
            HubChange::Removed => format!(
                "{name} ({id}) is trusted no longer. It may still trust this machine: that is up to its owner there."
            ),
            HubChange::Unchanged => format!("{name} ({id}) was trusted already, with this key."),
        });
    }
    if !outcome.runs_here.is_empty() {
        lines.push(format!(
            "Still running here for it: {}. To end one: meridian-next spawn cancel <handle>. Its report can't be sent",
            outcome.runs_here.join(", ")
        ));
    }
    if !outcome.runs_there.is_empty() {
        lines.push(format!(
            "Still running there for this machine: {}. Nothing is heard of them until it is trusted again. To end one \
             here without waiting for that: meridian-next spawn cancel <handle> --give-up",
            outcome.runs_there.join(", ")
        ));
    }
    for it in &outcome.declined {
        lines.push(match it.trusted_fingerprint {
            None => format!("Not trusted: {}, as you didn't say yes.", called(it)),
            Some(_) => format!(
                "Only the old key of {} is trusted, as you didn't say yes.",
                called(it)
            ),
        });
    }
    if is_all && !outcome.machines.is_empty() {
        lines.push(
            "This believed the hub, this once, that each key is that machine's. To check one, compare its \
             fingerprint with what `meridian-next hub status` shows there."
                .to_owned(),
        );
    }
    if is_all && outcome.machines.is_empty() && outcome.declined.is_empty() && !outcome.failed {
        lines.push("There was no other machine to trust.".to_owned());
    }
    let skipped = outcome.skipped.iter();
    skipped.for_each(|it| add_problem(&mut lines, it));
    let mut changes = outcome.machines.iter().map(|it| it.change);
    if changes.any(|it| matches!(it, HubChange::Trusted | HubChange::Replaced)) {
        lines.push(
            "Trust goes one way. If you haven't yet, trust this machine on the other one too."
                .to_owned(),
        );
    }
    lines.join("\n")
}
