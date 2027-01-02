//! `meridian-next hub`, for this machine's own place at a hub: the daemon does it, and this asks and explains.
//!
//! **`run/hub.lock` is held by the command line for the whole of `join` or `leave`** (`turn` in
//! `hub_commands/own.rs`), as the service is put in and removed outside the daemon. It must not be the service's own
//! lock (`Home::service_turn`), which the daemon that is waited for needs.
//!
//! **`hub join` installs the service and `hub leave` removes it from here**, because the daemon that answers is
//! stopped for the service's. Joining succeeds without a service, and says why there is none.

use super::trust::{Trust, grouped, why_unknown};
use crate::client::{Client, Preferences, unexpected};
use crate::command::{Args, Reply, absolute};
use crate::listing::describe_presence;
use meridian::ShimLock;
use meridian::hub::keys::{Hash, Kind};
use meridian::image::Image;
use meridian::plain::aside;
use meridian::service::{self, Description};
use meridian::transport::{Home, error};
use meridian::wire::{
    ClientRequest, ClientResponse, HubAdmission, HubConnection, HubJoined, HubLeft, HubMachine,
    HubMachines, HubPresence, HubProblem, HubStatus, ago, duration, unix,
};
use serde::Serialize;
use serde_json::json;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::time::sleep;

pub const USAGE: &str = "\
\x20 meridian-next hub join <address> [--token <token>] [--kind <machine|sandbox>] [--ca-cert <path>]
                         [--no-service]
      Join the hub at this address, such as wss://hub.example.com, or ws://127.0.0.1:7447 for one on this
      machine. `hub token create` makes the token, on the hub's machine. It is asked for here, without
      showing it, or read as one line of standard input. If this is cut off, run it again.
      Meridian's daemon becomes a service of yours, which the system starts, so that this machine stays
      connected.
      --token <token>              the token, where nobody else on this machine can see the arguments of
                                   programs
      --kind <machine|sandbox>     what this machine joins as. A sandbox goes away with its container: it gets
                                   no service, and its agents start nothing elsewhere unless allowed to
                                   there. By default what it joined as before, or else a machine. To change
                                   it, run `hub leave` here and `hub revoke` on the hub's computer, then
                                   join again with the new one
      --ca-cert <path>             trust this certificate too, in PEM, for a hub with one of its own. It is
                                   copied, so join again when the hub gets another
      --no-service                 don't: the daemon then runs from the next `meridian-next` command on
  meridian-next hub leave
      Leave the hub, and remove the service. It works without the hub too. This machine keeps its ID and its
      key, and the machines trusted here stay trusted: when it joins again, it is the machine that the others
      know and trust. When nobody is to use that key again, because this machine was stolen or you give this
      home away, run `hub revoke` on the hub's computer.
  meridian-next hub status
      How the connection stands, what is wrong and what to do about it, and this machine's fingerprint.
  meridian-next hub list
      The other machines: whether each is there, and whether it is trusted.
  meridian-next hub trust <machine>... [--replace]
  meridian-next hub trust <machine> --fingerprint <fingerprint> [--replace]
      Trust other machines, given by name or ID, once you have compared the fingerprint of each with what
      `hub status` shows there. You are asked about each on its own, and a no leaves the others. Whoever
      controls a machine that you trust can then have agents run here as you. A person there can do here what
      you can: start agents, and follow, message and end any that run here. An agent there can start agents
      here in a project that both machines have, and follow, message and end those. It can look at all others
      and send them notes. You can do all this there once it trusts this one.
      From a machine that joined as a sandbox only its agents can ask. They can look and send notes, but
      start nothing here, unless you set `sandbox_may_spawn = true` under [hub] in config.toml.
      `hub.remote_access` in the same file limits every machine: read-only lets others only look, and off
      lets them ask for nothing new.
      --fingerprint <fingerprint>  the one `hub status` shows there, instead of comparing here. For one
                                   machine, and needed without a terminal
      --replace                    trust its new key in place of the old one, which was revoked or lost.
                                   With --fingerprint this works without the hub
  meridian-next hub trust --all
      Trust every machine the hub shows now, without comparing. This believes the hub, this once: whoever
      controls it could show a machine of their own, which could then start agents here as you. It shows them
      and asks once whether you are sure, so it needs a terminal. Prefer to name the machines.
  meridian-next hub trust --remove <machine>
      Trust it no longer. It works without the hub, and for a machine the hub no longer knows.
  meridian-next hub drain [--retire-at <time>]
      Take no new work: no new spawns or chats, and no ended one is started again. What runs goes on. It
      stays so until --cancel, also after a restart.
      --retire-at <time>           tell the other machines when this one goes away: a time from now, such as
                                   2h, or seconds since 1970. Nothing happens here at that time: nothing is
                                   ended, and the machine isn't turned off
      --cancel                     take new work again
  meridian-next hub reconnect
      Drop the connection to the hub and dial at once, instead of waiting for the next try.
  Only you, at a shell, can use these. An agent can use `hub status` and `hub list`.
";

/// What the `meridian` tool has of these.
pub const AGENT_USAGE: &str = "\
\x20 meridian-next hub status
      How this machine's connection to its hub stands.
  meridian-next hub list
      The other machines there, and whether each is trusted. Only this machine's owner can change that.";

pub const NAMES: [&str; 7] = [
    "join",
    "leave",
    "status",
    "list",
    "trust",
    "drain",
    "reconnect",
];

enum Action {
    Join {
        url: String,
        /// Without it, it is asked for.
        token: Option<String>,
        ca_cert: Option<PathBuf>,
        kind: Option<Kind>,
        with_service: bool,
    },
    Leave,
    Ask(Box<ClientRequest>),
    Trust(Trust),
}

pub struct Command {
    action: Action,
    pub json: bool,
}

/// What the daemon says of this machine, and what only its system knows.
#[derive(Serialize)]
struct Standing {
    #[serde(flatten)]
    status: HubStatus,
    service: Option<Description>,
}

#[derive(Serialize)]
struct Departure {
    #[serde(flatten)]
    left: HubLeft,
    /// Why the service is still there, if it is.
    service_not_removed: Option<String>,
}

/// Held for the whole of joining or leaving, the service included: with two at once, the end of one could be
/// followed by the middle of the other. It isn't what guards starting the service, which the daemon that is waited
/// for here needs.
async fn turn(home: &Home, command: &str) -> io::Result<ShimLock> {
    const MOMENT: Duration = Duration::from_secs(1);
    let path = home.run("hub.lock");
    let begun = Instant::now();
    let mut is_said = false;
    loop {
        if let Some(turn) = ShimLock::try_acquire(&path)? {
            let who = format!(
                "`meridian-next hub {command}` (process {})",
                std::process::id()
            );
            std::fs::write(&path, who)?;
            return Ok(turn);
        }
        if !is_said && begun.elapsed() > MOMENT {
            let who = std::fs::read_to_string(&path).unwrap_or_default();
            aside(&format!("meridian-next: waiting until {who} is done"));
            is_said = true;
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// Without an echo at a terminal, and otherwise from whatever program made it.
fn ask_for_token() -> io::Result<String> {
    let mut token = String::new();
    match io::stdin().is_terminal() {
        true => token = rpassword::prompt_password("Token (it isn't shown): ")?,
        false => drop(io::stdin().read_line(&mut token)?),
    }
    match token.trim() {
        "" => Err(error(
            io::ErrorKind::InvalidInput,
            "joining needs a token: `meridian-next hub token create` on the hub's machine prints one. Give it here on \
             standard input, or with --token",
        )),
        token => Ok(token.to_owned()),
    }
}

/// Say what is waited for, if it takes long enough to wonder.
async fn patiently<T>(what: &str, work: impl Future<Output = T>) -> T {
    const MOMENT: Duration = Duration::from_millis(1500);
    tokio::pin!(work);
    tokio::select! {
        done = &mut work => return done,
        () = sleep(MOMENT) => aside(&format!("meridian-next: {what}")),
    }
    work.await
}

/// Have the system keep the daemon running. A machine that enrolled can be in the hub whether or not this works.
async fn serve(home: &Home, supervised: bool) -> Option<HubProblem> {
    if supervised
        && let Ok(Some(service)) = service::describe(home, supervised).await
        && service.known_to_system
    {
        return None;
    }
    let installed = async {
        let program = Image::own(home)?.path;
        service::install(home, &program).await
    };
    let problem = installed.await.err()?;
    Some(HubProblem {
        code: "no_service".to_owned(),
        message: format!("Meridian's daemon doesn't run as a service: {problem}"),
        next_step: "This machine joined all the same. To try again, run the same command again: the token still works \
                    for this machine. With --no-service it isn't tried."
            .to_owned(),
    })
}

/// The service comes before waiting for the connection, as the daemon that answers may be stopped for it.
async fn join(
    client: &Client,
    home: &Home,
    join: ClientRequest,
    url: &str,
    with_service: bool,
) -> io::Result<Standing> {
    let _turn = turn(home, "join").await?;
    let waits = format!("waiting for the hub at {url}");
    let HubJoined {
        kind,
        supervised,
        key_replaced,
    } = match patiently(&waits, client.ask(join)).await? {
        ClientResponse::HubJoined(joined) => joined,
        other => return Err(unexpected(&other)),
    };
    let no_service = match with_service && kind == Kind::Machine {
        true => {
            let serve = serve(home, supervised);
            patiently("waiting for the system to start the service", serve).await
        }
        false => None,
    };
    let waits = format!("waiting until {url} has named the other machines");
    let settled = ClientRequest::HubStatus { settled: true };
    let mut standing = patiently(&waits, standing(client, home, settled)).await?;
    standing.status.problems.extend(no_service);
    standing.status.problems.extend(key_replaced.then(|| HubProblem {
        code: "key_replaced".to_owned(),
        message: "this machine has a new key, as the old one was revoked or was for another --kind".to_owned(),
        next_step: "Those that trusted it have to trust the new one: `meridian-next hub trust --replace` there, after comparing \
                    fingerprints."
            .to_owned(),
    }));
    Ok(standing)
}

async fn leave(client: &Client, home: &Home) -> io::Result<Departure> {
    let _turn = turn(home, "leave").await?;
    let ask = client.ask(ClientRequest::HubLeave);
    let what =
        "telling the hub. Without an answer this machine leaves all the same, in a few seconds";
    let left = match patiently(what, ask).await? {
        ClientResponse::HubLeft(left) => left,
        other => return Err(unexpected(&other)),
    };
    // Also when there was no hub to leave: what an interrupted one left goes too.
    let service_not_removed = patiently("removing the service", service::remove(home))
        .await
        .err();
    Ok(Departure {
        left,
        service_not_removed: service_not_removed.map(|it| it.to_string()),
    })
}

/// What such a request comes to, with what the system says of the service.
async fn standing(client: &Client, home: &Home, request: ClientRequest) -> io::Result<Standing> {
    match client.ask(request).await? {
        ClientResponse::HubStatus { status, supervised } => Ok(Standing {
            status: *status,
            service: service::describe(home, supervised).await?,
        }),
        other => Err(unexpected(&other)),
    }
}

fn parse_time(text: &str) -> Option<u64> {
    let from_now = super::parse_ttl(text).map(|it| unix().saturating_add(it));
    from_now.or_else(|| text.parse().ok())
}

impl Command {
    /// What follows `hub`, which begins with one of [`NAMES`].
    pub fn parse(mut args: Vec<String>, preferences: &Preferences) -> Result<Self, String> {
        let name = args.remove(0);
        let mut args = Args::new(args);
        let json = args.flag("--json") || preferences.json;
        let nothing = |args: Args| args.positional("only options").map(|[]| ());
        let request = match name.as_str() {
            "join" => {
                let with_service = !args.flag("--no-service");
                let token = args.value("--token")?;
                let ca_cert: Option<PathBuf> =
                    args.value("--ca-cert")?.map(absolute).transpose()?;
                let kind = args.value("--kind")?;
                let kind = kind.map(|it| super::parse_kind(&it)).transpose()?;
                let [url] = args.positional("one address")?;
                let action = Action::Join {
                    url,
                    token,
                    ca_cert,
                    kind,
                    with_service,
                };
                return Ok(Self { action, json });
            }
            "leave" => {
                nothing(args)?;
                let action = Action::Leave;
                return Ok(Self { action, json });
            }
            "status" => {
                nothing(args)?;
                ClientRequest::HubStatus { settled: false }
            }
            "list" => {
                nothing(args)?;
                ClientRequest::HubList
            }
            "reconnect" => {
                nothing(args)?;
                ClientRequest::HubReconnect
            }
            "drain" => {
                let is_cancel = args.flag("--cancel");
                let retire_at = args.value("--retire-at")?;
                nothing(args)?;
                match (is_cancel, retire_at) {
                    (true, None) => ClientRequest::HubCancelDrain,
                    (true, Some(_)) => {
                        return Err("--cancel and --retire-at don't go together".to_owned());
                    }
                    (false, at) => {
                        let retire_at = at.map(|text| {
                            parse_time(&text)
                                .ok_or("--retire-at needs a time such as 2h, or seconds since 1970")
                        });
                        ClientRequest::HubDrain {
                            retire_at: retire_at.transpose()?,
                        }
                    }
                }
            }
            _ => {
                let action = Action::Trust(Trust::parse(args)?);
                return Ok(Self { action, json });
            }
        };
        Ok(Self {
            action: Action::Ask(Box::new(request)),
            json,
        })
    }

    /// The daemon refuses an agent the others too. This says so before anything is asked of a person.
    pub fn is_for_agents(&self) -> bool {
        let Action::Ask(request) = &self.action else {
            return false;
        };
        matches!(
            **request,
            ClientRequest::HubStatus { .. } | ClientRequest::HubList
        )
    }

    pub async fn perform(self, client: &Client) -> io::Result<Reply> {
        let json = self.json;
        let home = Home::from_environment()?;
        let mut code = 0;
        let text = match self.action {
            Action::Join {
                url,
                token,
                ca_cert,
                kind,
                with_service,
            } => {
                let token = token.map_or_else(ask_for_token, Ok)?;
                let request = ClientRequest::HubJoin {
                    url: url.clone(),
                    token,
                    ca_cert,
                    kind,
                };
                let joined = join(client, &home, request, &url, with_service).await?;
                either(json, &joined, describe_joined)
            }
            Action::Leave => {
                let departure = leave(client, &home).await?;
                code = departure.service_not_removed.is_some().into();
                either(json, &departure, describe_left)
            }
            Action::Ask(request)
                if matches!(
                    *request,
                    ClientRequest::HubStatus { .. } | ClientRequest::HubReconnect
                ) =>
            {
                let must_be_there = matches!(*request, ClientRequest::HubReconnect);
                let ask = standing(client, &home, *request);
                let who = match must_be_there {
                    true => "waiting for the hub",
                    false => "waiting for Meridian's daemon",
                };
                let standing = patiently(who, ask).await?;
                let is_there = standing.status.connection == HubConnection::Connected;
                code = (must_be_there && !is_there).into();
                either(json, &standing, |it| describe_status(it).join("\n"))
            }
            Action::Ask(request) => match client.ask(*request).await? {
                // Of draining, which has nothing to do with the service.
                ClientResponse::HubStatus { status, .. } => {
                    either(json, &status, |it| describe_admission(it))
                }
                ClientResponse::HubMachines(machines) => either(json, &machines, describe_machines),
                other => return Err(unexpected(&other)),
            },
            Action::Trust(trust) => return trust.perform(client, json).await,
        };
        Ok(Reply::new(text, json, code))
    }
}

fn either<T: Serialize>(json: bool, answer: &T, describe: impl FnOnce(&T) -> String) -> String {
    match json {
        true => json!(answer).to_string(),
        false => describe(answer),
    }
}

/// Of something that is about to happen, however late it is.
fn from_now(at: u64) -> String {
    match at.checked_sub(unix()) {
        Some(left @ 2..) => format!("in {}", duration(left)),
        _ => "now".to_owned(),
    }
}

pub fn add_problem(lines: &mut Vec<String>, problem: &HubProblem) {
    lines.push(format!("Problem: {}", problem.message));
    if !problem.next_step.is_empty() {
        lines.push(format!("  {}", problem.next_step));
    }
}

fn describe_admission(status: &HubStatus) -> String {
    let running = match status.running {
        1 => "1 spawn or chat still runs".to_owned(),
        running => format!("{running} spawns and chats still run"),
    };
    let mut text = match status.admission {
        HubAdmission::Accepting => return "It takes new work.".to_owned(),
        HubAdmission::Drained => "It takes no new work, and nothing runs any more.".to_owned(),
        HubAdmission::Draining => format!("It takes no new work. {running}."),
    };
    if let Some(at) = status.retire_at {
        text += &match at.checked_sub(unix()) {
            Some(left) => format!(
                "\nThe other machines are told that it goes away in {}. Nothing is ended or turned off here at that \
                 time.",
                duration(left)
            ),
            None => format!(
                "\nIt was to go away {}. Nothing was ended or turned off here because of that.",
                ago(at)
            ),
        };
    }
    text + "\nTo take new work again: meridian-next hub drain --cancel"
}

fn describe_joined(standing: &Standing) -> String {
    let Standing { status, service } = standing;
    let url = status.url.as_deref().unwrap_or_default();
    let mut lines = vec![format!("Joined the hub at {url} as {}.", status.name)];
    lines.extend(describe_status(standing));
    lines.push(String::new());
    lines.push(match service {
        Some(service) => format!(
            "Meridian's daemon is a service of yours now, so this machine stays connected.\n{}",
            service.starts
        ),
        None => "It stays connected as long as Meridian's daemon runs. After a reboot or an upgrade that is from \
                 the next\n`meridian-next` command on, as each of them starts it."
            .to_owned(),
    });
    lines.push(
        "Next, on this machine and the others: `meridian-next hub list`, then `meridian-next hub trust <machine>...`."
            .to_owned(),
    );
    lines.join("\n")
}

fn describe_status(standing: &Standing) -> Vec<String> {
    let Standing { status, service } = standing;
    let mut lines = Vec::new();
    // An agent isn't told the address.
    let url = status.url.as_deref().unwrap_or("its hub");
    let hub = status.hub_id.as_deref().unwrap_or_default();
    lines.push(match status.connection {
        HubConnection::NotJoined => {
            "Not in a hub. `meridian-next hub join <address>` joins one.".to_owned()
        }
        HubConnection::Unusable => {
            "Not connected: which hub this machine is in can't be read.".to_owned()
        }
        HubConnection::Connecting => format!("Connecting to {url}, which goes on by itself."),
        HubConnection::Connected => {
            let since = status.connected_since.unwrap_or_else(unix);
            let since = duration(unix().saturating_sub(since));
            format!("Connected to {url} for {since}.")
        }
        HubConnection::Waiting => {
            let at = status.next_try.unwrap_or_default();
            format!("Not connected to {url}. Next try {}.", from_now(at))
        }
    });
    status
        .problems
        .iter()
        .for_each(|it| add_problem(&mut lines, it));
    if Hash::parse(hub).is_some() {
        lines.push(format!("Hub ID:       {hub}"));
    }
    lines.push(format!(
        "This machine: {} ({} {})",
        status.name,
        status.kind.name(),
        status.machine_id
    ));
    if let Some(fingerprint) = &status.fingerprint {
        lines.push(format!("Fingerprint:  {}", grouped(fingerprint)));
    }
    lines.push(match status.trusted {
        None => "Trusts:       unknown".to_owned(),
        Some(0) => "Trusts:       no other machine".to_owned(),
        Some(1) => "Trusts:       1 machine".to_owned(),
        Some(trusted) => format!("Trusts:       {trusted} machines"),
    });
    lines.push(match service {
        None => {
            "Service:      none, so the daemon runs from a `meridian-next` command on".to_owned()
        }
        Some(it) if !it.known_to_system => {
            format!(
                "Service:      {} is gone from the system; join again to repair it",
                it.name
            )
        }
        Some(it) if !it.running => format!("Service:      {}, but another daemon runs", it.name),
        Some(it) => format!("Service:      {}", it.name),
    });
    lines.push(describe_admission(status));
    lines
}

fn describe_left(departure: &Departure) -> String {
    let Departure {
        left,
        service_not_removed,
    } = departure;
    let service = service_not_removed.as_ref().map(|why| {
        format!(
            "Problem: the service of Meridian's daemon couldn't be removed: {why}\n  Run `meridian-next hub leave` again."
        )
    });
    let id = &left.machine_id;
    if !left.was_joined {
        let mut lines = vec!["This machine is in no hub.".to_owned()];
        lines.extend(service);
        return lines.join("\n");
    }
    let mut lines = vec!["Left the hub.".to_owned()];
    if let Some(why) = &left.hub_not_told {
        lines.push(format!(
            "The hub couldn't be told, so it goes on listing this machine: {why}."
        ));
    }
    lines.push(format!(
        "This machine keeps its ID and its key: when it joins again, the others know and trust it as before. If nobody is to \
         use that key again, run `meridian-next hub revoke {id}` on the hub's computer."
    ));
    if left.trusted.is_none_or(|it| it > 0) {
        lines.push(
            "The machines trusted here stay trusted, for when it joins again. `meridian-next hub trust --remove` ends \
             that."
                .to_owned(),
        );
    }
    lines.extend(service);
    lines.join("\n")
}

fn describe_standing(machine: &HubMachine) -> String {
    let presence = describe_presence(machine.presence, machine.last_seen);
    match (machine.presence, machine.admission) {
        (
            HubPresence::Online,
            Some(admission @ (HubAdmission::Draining | HubAdmission::Drained)),
        ) => {
            let admission = match admission {
                HubAdmission::Drained => "drained",
                _ => "draining",
            };
            let at = machine.retire_at.map(|at| match at.checked_sub(unix()) {
                Some(left) => format!(", goes away in {}", duration(left)),
                None => format!(", was to go away {}", ago(at)),
            });
            let at = at.unwrap_or_default();
            format!("{presence}, {admission}{at}")
        }
        _ => presence,
    }
}

fn describe_machines(list: &HubMachines) -> String {
    let mut lines: Vec<_> = why_unknown(list.connection).into_iter().collect();
    if list.machines.is_empty() {
        if list.connection == HubConnection::Connected {
            lines.push(
                "No other machine has joined yet. `meridian-next hub token create` on the hub's machine lets one in."
                    .to_owned(),
            );
        }
        return lines.join("\n");
    }
    let name = |it: &HubMachine| it.name.clone().unwrap_or_else(|| it.machine_id.clone());
    let width = |cells: &dyn Fn(&HubMachine) -> String| {
        let widths = list.machines.iter().map(|it| cells(it).chars().count());
        widths.max().unwrap_or(0)
    };
    let (names, presences) = (width(&name), width(&describe_standing));
    for machine in &list.machines {
        let trust = if machine.trusted {
            "trusted"
        } else {
            "untrusted"
        };
        let mut about = vec![format!("ID {}", machine.machine_id)];
        if machine.kind == Some(Kind::Sandbox) {
            about.push("sandbox".to_owned());
        }
        if let (Some(os), Some(arch)) = (&machine.os, &machine.arch) {
            about.push(format!("{os} {arch}"));
        }
        about.extend(machine.tags.iter().map(|it| format!("#{it}")));
        if let (Some(hub_name), None) = (&machine.hub_name, &machine.problem) {
            about.push(format!("the hub calls it {hub_name}"));
        }
        lines.push(format!(
            "{:names$}  {trust:9}  {:presences$}  {}",
            name(machine),
            describe_standing(machine),
            about.join(", ")
        ));
    }
    let problems = list.machines.iter().filter_map(|it| it.problem.as_ref());
    problems.for_each(|it| add_problem(&mut lines, it));
    if list
        .machines
        .iter()
        .any(|it| !it.trusted && it.problem.is_none())
    {
        lines.push("To trust some: meridian-next hub trust <machine>...".to_owned());
    }
    lines.join("\n")
}
