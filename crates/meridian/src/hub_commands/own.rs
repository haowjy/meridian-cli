//! `meridian-next hub`, for this machine's own place at a hub: the daemon does it, and this asks and explains.

use crate::client::{Client, Preferences, unexpected};
use crate::command::{Args, Reply, absolute};
use meridian::ShimLock;
use meridian::hub::keys::{Hash, Kind};
use meridian::image::Image;
use meridian::service::{self, Description};
use meridian::transport::{Home, error};
use meridian::wire::{
    ClientRequest, ClientResponse, HubAdmission, HubCandidate, HubChange, HubConnection,
    HubEnrolled, HubLeft, HubMachine, HubMachines, HubPlace, HubPresence, HubProblem, HubStatus,
    HubTrust, unix,
};
use serde::Serialize;
use serde_json::json;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::time::sleep;

pub const USAGE: &str = "\
\x20 meridian-next hub join <address> [--token <token>] [--ca-cert <path>] [--no-service]
      Join the hub at this address, such as wss://hub.example.com, or ws://127.0.0.1:7447 for one on this
      machine. `hub token create` makes the token, on the hub's machine. It is asked for here, without
      showing it, or read as one line of standard input. If this is cut off, run it again.
      Meridian's daemon becomes a service of yours, which the system starts, so that this machine stays
      connected. A sandbox gets none, as it goes away with its container: that is a machine whose config.toml
      says so in hub.kind.
      --token <token>              the token, where nobody else on this machine can see the arguments of
                                   programs
      --ca-cert <path>             trust this certificate too, in PEM, for a hub with one of its own
      --no-service                 don't: the daemon then runs from the next `meridian-next` command on
  meridian-next hub leave
      Leave the hub, delete this machine's key and remove the service. It works without the hub too. The
      machines trusted here stay trusted. On a copy of another machine's home, this ends only the copy.
  meridian-next hub status
      How the connection stands, what is wrong and what to do about it, and this machine's fingerprint.
  meridian-next hub list
      The other machines: whether each is there, and whether it is trusted.
  meridian-next hub trust <machine> [--fingerprint <fingerprint>]
      Trust another machine, given by its name or ID, once you have compared its fingerprint with what
      `hub status` shows there. In this build machines only see each other, and none can ask another for
      anything yet.
      --fingerprint <fingerprint>  the one `hub status` shows there, instead of comparing here. Needed
                                   without a terminal
      --replace                    trust its new key in place of the old one, after it has joined again.
                                   With --fingerprint this works without the hub
  meridian-next hub trust --all
      Trust every machine the hub shows now, without comparing. This believes the hub, this once.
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
        with_service: bool,
    },
    Leave,
    Ask(Box<ClientRequest>),
    /// Show the fingerprint, and ask the person whether it is the same there.
    Compare {
        machine: String,
        replace: bool,
    },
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
            eprintln!("meridian-next: waiting until {who} is done");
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
        () = sleep(MOMENT) => eprintln!("meridian-next: {what}"),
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

/// The service comes between the two halves, so that the daemon that stays is the one that connects.
async fn join(
    client: &Client,
    home: &Home,
    url: String,
    token: String,
    ca_cert: Option<PathBuf>,
    with_service: bool,
) -> io::Result<Standing> {
    let _turn = turn(home, "join").await?;
    let enroll = ClientRequest::HubEnroll {
        url: url.clone(),
        token,
        ca_cert: ca_cert.clone(),
    };
    let HubEnrolled {
        hub_id,
        kind,
        supervised,
    } = match patiently(&format!("waiting for the hub at {url}"), client.ask(enroll)).await? {
        ClientResponse::HubEnrolled(enrolled) => enrolled,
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
    let join = ClientRequest::HubJoin {
        url,
        hub_id,
        ca_cert,
    };
    let mut standing = patiently(&waits, standing(client, home, join)).await?;
    standing.status.problems.extend(no_service);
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
                let [url] = args.positional("one address")?;
                let action = Action::Join {
                    url,
                    token,
                    ca_cert,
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
                ClientRequest::HubStatus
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
            _ => return Self::parse_trust(args, json),
        };
        Ok(Self {
            action: Action::Ask(Box::new(request)),
            json,
        })
    }

    fn parse_trust(mut args: Args, json: bool) -> Result<Self, String> {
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
        let action = if all {
            let [] = args.positional("no machine with --all")?;
            Action::Ask(Box::new(ClientRequest::HubTrustAll))
        } else {
            let [machine] = args.positional("one machine, or --all")?;
            match fingerprint {
                _ if remove => Action::Ask(Box::new(ClientRequest::HubDistrust { machine })),
                None => Action::Compare { machine, replace },
                Some(fingerprint) => Action::Ask(Box::new(ClientRequest::HubTrust {
                    machine,
                    fingerprint,
                    replace,
                })),
            }
        };
        Ok(Self { action, json })
    }

    /// The daemon refuses an agent the others too. This says so before anything is asked of a person.
    pub fn is_for_agents(&self) -> bool {
        let Action::Ask(request) = &self.action else {
            return false;
        };
        matches!(**request, ClientRequest::HubStatus | ClientRequest::HubList)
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
                with_service,
            } => {
                let token = token.map_or_else(ask_for_token, Ok)?;
                let joined = join(client, &home, url, token, ca_cert, with_service).await?;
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
                    ClientRequest::HubStatus | ClientRequest::HubReconnect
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
            Action::Ask(request) => {
                let is_all = matches!(*request, ClientRequest::HubTrustAll);
                match client.ask(*request).await? {
                    // Of draining, which has nothing to do with the service.
                    ClientResponse::HubStatus { status, .. } => {
                        either(json, &status, |it| describe_admission(it))
                    }
                    ClientResponse::HubMachines(machines) => {
                        either(json, &machines, describe_machines)
                    }
                    ClientResponse::HubTrust(trust) => {
                        either(json, &trust, |it| describe_trust(is_all, it))
                    }
                    other => return Err(unexpected(&other)),
                }
            }
            Action::Compare { machine, replace } => {
                match compare(client, machine, replace).await? {
                    Some(request) => match client.ask(request).await? {
                        ClientResponse::HubTrust(trust) => {
                            either(json, &trust, |it| describe_trust(false, it))
                        }
                        other => return Err(unexpected(&other)),
                    },
                    None => {
                        code = 1;
                        let nothing = json!({"machines": [], "skipped": []});
                        either(json, &nothing, |_| "Nothing was changed.".to_owned())
                    }
                }
            }
        };
        Ok(Reply { text, code })
    }
}

fn either<T: Serialize>(json: bool, answer: &T, describe: impl FnOnce(&T) -> String) -> String {
    match json {
        true => json!(answer).to_string(),
        false => describe(answer),
    }
}

/// `None` when the person says that it isn't the same.
async fn compare(
    client: &Client,
    machine: String,
    replace: bool,
) -> io::Result<Option<ClientRequest>> {
    let request = ClientRequest::HubCandidate {
        machine: machine.clone(),
    };
    let answer = client.ask(request).await?;
    let ClientResponse::HubCandidate(HubCandidate {
        machine_id,
        name,
        kind,
        fingerprint,
        trusted_fingerprint,
    }) = answer
    else {
        return Err(unexpected(&answer));
    };
    // Nothing to compare, or nothing that this may change: the daemon says which.
    let is_new = trusted_fingerprint.is_none();
    if trusted_fingerprint.as_ref() == Some(&fingerprint) || is_new == replace {
        return Ok(Some(ClientRequest::HubTrust {
            machine,
            fingerprint,
            replace,
        }));
    }
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        let option = if replace { " --replace" } else { "" };
        return Err(io::Error::other(format!(
            "without a terminal nobody can compare fingerprints here. Run `meridian-next hub status` on {name}, and \
             give what it shows: `meridian-next hub trust{option} {machine} --fingerprint <fingerprint>`"
        )));
    }
    let mut out = io::stderr();
    writeln!(out, "{name} ({} {machine_id})", kind.name())?;
    if let Some(old) = &trusted_fingerprint {
        writeln!(out, "Trusted until now: {}", grouped(old))?;
    }
    writeln!(out, "Fingerprint:       {}", grouped(&fingerprint))?;
    write!(
        out,
        "\nThe hub passed this on, and could have passed on another machine's. Run `meridian-next hub status`\n\
         on {name} itself and compare the whole fingerprint with the one it shows there.\n\
         Is it the same? Type yes to trust it: "
    )?;
    out.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let is_same = answer.trim().eq_ignore_ascii_case("yes");
    Ok(is_same.then_some(ClientRequest::HubTrust {
        // The name could mean another one by now.
        machine: machine_id,
        fingerprint,
        replace,
    }))
}

/// In groups that people can compare, and still one word to copy.
fn grouped(fingerprint: &str) -> String {
    let groups = fingerprint.as_bytes().chunks(4);
    let groups: Vec<_> = groups.map(String::from_utf8_lossy).collect();
    groups.join("-")
}

pub fn span(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
        _ => format!("{}d {}h", seconds / 86_400, seconds / 3600 % 24),
    }
}

fn ago(at: u64) -> String {
    format!("{} ago", span(unix().saturating_sub(at)))
}

/// Of something that is about to happen, however late it is.
fn from_now(at: u64) -> String {
    match at.checked_sub(unix()) {
        Some(left @ 2..) => format!("in {}", span(left)),
        _ => "now".to_owned(),
    }
}

fn add_problem(lines: &mut Vec<String>, problem: &HubProblem) {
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
                span(left)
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
        "Next, on this machine and the others: `meridian-next hub list`, then `meridian-next hub trust <machine>`."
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
        HubConnection::Unusable => format!("Not connected to {url}: [hub] can't be used."),
        HubConnection::Connecting => format!("Connecting to {url}, which goes on by itself."),
        HubConnection::Connected => {
            let since = status.connected_since.unwrap_or_else(unix);
            let since = span(unix().saturating_sub(since));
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
        if left.was_unfinished {
            lines.push(format!(
                "A join was cut off here, and its key is deleted. If the hub took this machine in all the same, it still \
                 lists it: `meridian-next hub revoke {id}` on the hub's computer ends that."
            ));
        }
        lines.extend(service);
        return lines.join("\n");
    }
    if matches!(left.place, Some(HubPlace::Kept | HubPlace::ShutOut)) {
        let mut lines = vec![
            "Another home is this machine too, by a copy. So only this one has left: the key and the ID that both had are \
             deleted here, and when this one joins it gets its own."
                .to_owned(),
        ];
        lines.push(match left.place {
            Some(HubPlace::ShutOut) => format!(
                "The other keeps its key and its place, but is still shut out. On the hub's computer, run \
                 `meridian-next hub unquarantine {id}`: it then connects by itself within half a minute."
            ),
            _ => "The other keeps its key and its place, and connects by itself within half a minute."
                .to_owned(),
        });
        lines.extend(service);
        return lines.join("\n");
    }
    let mut lines = vec!["Left the hub, and deleted this machine's key.".to_owned()];
    if let Some(why) = &left.hub_not_told {
        lines.push(format!("The hub couldn't be told: {why}."));
        lines.push(format!(
            "It goes on listing this machine as {id}, but this home no longer has that ID. To take it off the list, run \
             `meridian-next hub revoke {id}` on the hub's computer, unless this home was copied: the other one still \
             needs that place."
        ));
    }
    if left.trusted.is_none_or(|it| it > 0) {
        lines.push(
            "The machines trusted here stay trusted, for when it joins again. `meridian-next hub trust --remove` ends \
             that."
                .to_owned(),
        );
    }
    let again = match left.hub_not_told {
        Some(_) => {
            "When it joins again it is a new machine to the others, and those that trusted it need `meridian-next hub trust` \
             anew."
        }
        None => {
            "Machines that trust this one keep the key it had. When it joins again it has another, and each needs \
             `meridian-next hub trust --replace`."
        }
    };
    lines.push(again.to_owned());
    lines.extend(service);
    lines.join("\n")
}

fn describe_presence(machine: &HubMachine) -> String {
    let last_seen = |what: &str| match machine.last_seen {
        Some(at) => format!("{what} {}", ago(at)),
        None => what.to_owned(),
    };
    let presence = match machine.presence {
        HubPresence::Online => "online".to_owned(),
        HubPresence::Offline => match machine.last_seen {
            Some(at) => format!("offline, last seen {}", ago(at)),
            None => "offline".to_owned(),
        },
        HubPresence::Revoked => last_seen("revoked on the hub"),
        HubPresence::Left => last_seen("left the hub"),
        HubPresence::Absent => "not in this hub".to_owned(),
        HubPresence::Unknown => "unknown".to_owned(),
    };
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
                Some(left) => format!(", goes away in {}", span(left)),
                None => format!(", was to go away {}", ago(at)),
            });
            let at = at.unwrap_or_default();
            format!("{presence}, {admission}{at}")
        }
        _ => presence,
    }
}

fn describe_machines(list: &HubMachines) -> String {
    let mut lines = Vec::new();
    match list.connection {
        HubConnection::Connected => {}
        HubConnection::NotJoined => lines.push(
            "This machine is in no hub. `meridian-next hub join <address>` joins one."
                .to_owned(),
        ),
        HubConnection::Connecting => lines.push(
            "The connection to the hub is only being made, so nobody can say yet who is there. Ask again in a moment."
                .to_owned(),
        ),
        HubConnection::Waiting | HubConnection::Unusable => lines.push(
            "There is no connection to the hub, so nobody can say who is there. `meridian-next hub status` says why."
                .to_owned(),
        ),
    }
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
    let (names, presences) = (width(&name), width(&describe_presence));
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
            describe_presence(machine),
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
        lines.push("To trust one: meridian-next hub trust <machine>".to_owned());
    }
    lines.join("\n")
}

fn describe_trust(is_all: bool, trust: &HubTrust) -> String {
    let mut lines = Vec::new();
    for machine in &trust.machines {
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
    if is_all {
        lines.push(match trust.machines.is_empty() {
            true => "There was no other machine to trust.".to_owned(),
            false => {
                "This believed the hub, this once, that each key is that machine's. To check one, compare its \
                 fingerprint with what `meridian-next hub status` shows there."
                    .to_owned()
            }
        });
    }
    trust
        .skipped
        .iter()
        .for_each(|it| add_problem(&mut lines, it));
    if trust
        .machines
        .iter()
        .any(|it| matches!(it.change, HubChange::Trusted | HubChange::Replaced))
    {
        lines.push(
            "Trust goes one way. If you haven't yet, trust this machine on the other one too."
                .to_owned(),
        );
    }
    lines.join("\n")
}
