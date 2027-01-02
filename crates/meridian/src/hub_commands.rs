//! `meridian-next hub`: running a hub and what its owner asks of it, in `own.rs` a machine's own place at one, and
//! in `trust.rs` whom it trusts there.

mod own;
mod trust;

use crate::client::{Client, Preferences};
use crate::command::{Args, Reply, absolute};
use meridian::hub::admin::{AdminRequest, AdminResponse, ask};
use meridian::hub::keys::Kind;
use meridian::hub::presence::{Meant, Standing};
use meridian::hub::server::{self, Options, Ready};
use meridian::limits::Claim;
use meridian::transport::Home;
use serde_json::json;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

const SERVER_USAGE: &str = "\
\x20 meridian-next hub serve [options]
      Run a hub, where your machines find each other. It runs here until it is ended, and can be started
      again at any time. It prints its address and ID.
      --listen <address>:<port>    by default 127.0.0.1:7447, for a proxy with TLS on this machine, such as
                                   `tailscale serve` or Caddy. Any other address needs the next two
      --tls-cert <path>            its certificate and those above it, in PEM. Read again when renewed
      --tls-key <path>             the certificate's key, in PEM
  meridian-next hub token create [--kind <machine|sandbox>] [--ttl <time>] [--uses <number>]
      Print a token that lets a machine join. By default for one machine, within 15m. Whoever has it can
      join in its place. So paste it where `hub join` asks for it, or send it there without showing it:
      meridian-next hub token create | ssh <machine> meridian-next hub join <address>
      --ttl <time>                 a number and s, m, h or d
      --uses <number>              how many machines it lets in
  meridian-next hub revoke <machine>
      Never connect this machine again, given by its name or ID. A name that more than one machine has, or
      had before it left or was revoked, does nothing but list them: then give the ID. Use it for a machine that was stolen, and
      for a home you gave away or can't reach: only this ends its key. `hub leave` doesn't, as the machine
      needs it to join again. When a revoked one joins again, with a new token, it gets a new key. The machines
      that trust the old one still have to remove it themselves.
  meridian-next hub unquarantine <machine>
      Let a machine, named as for `revoke`, connect again that was shut out because two copies of it ran. Run `hub leave` on the
      copy first. The other comes back by itself.
  These four take --data-dir <path>, where the hub keeps its key, machines and tokens: by default
  hub-server in Meridian's home. Only your own user may have access to it. An agent can't use the last three.
";

pub use own::{AGENT_USAGE, Command as OwnCommand};

pub fn usage() -> String {
    format!(
        "Your machines in a hub:\n{}\nThe hub itself, on the machine that runs it:\n{SERVER_USAGE}",
        own::USAGE
    )
}

const DEFAULT_LISTEN: &str = "127.0.0.1:7447";
const DEFAULT_TTL: &str = "15m";

pub enum Command {
    Own(own::Command),
    Hub {
        action: Action,
        data_dir: Option<PathBuf>,
        json: bool,
    },
}

/// Of the hub itself.
pub enum Action {
    Serve {
        listen: SocketAddr,
        tls: Option<(PathBuf, PathBuf)>,
    },
    Ask(AdminRequest),
}

fn parse_kind(name: &str) -> Result<Kind, String> {
    match name {
        "machine" => Ok(Kind::Machine),
        "sandbox" => Ok(Kind::Sandbox),
        other => Err(format!("--kind is machine or sandbox, not {other}")),
    }
}

fn parse_ttl(text: &str) -> Option<u64> {
    let (number, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
    let seconds = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 24 * 3600,
        _ => return None,
    };
    let number: u64 = number.parse().ok()?;
    number.checked_mul(seconds).filter(|it| *it > 0)
}

impl Command {
    /// What follows `hub`.
    pub fn parse(mut args: Vec<String>, preferences: &Preferences) -> Result<Self, String> {
        if args.first().is_some_and(|it| own::NAMES.contains(&&**it)) {
            return own::Command::parse(args, preferences).map(Self::Own);
        }
        let words: Vec<&str> = args.iter().map(String::as_str).take(2).collect();
        let (name, length) = match words[..] {
            ["token", "create"] => ("token create", 2),
            ["serve", ..] => ("serve", 1),
            ["revoke", ..] => ("revoke", 1),
            ["unquarantine", ..] => ("unquarantine", 1),
            _ => {
                return Err(
                    "hub needs join, leave, status, list, trust, drain or reconnect; or serve, token create, \
                     revoke or unquarantine"
                        .to_owned(),
                );
            }
        };
        let mut args = Args::new(args.split_off(length));
        let json = args.flag("--json") || preferences.json;
        let data_dir = args.value("--data-dir")?.map(absolute).transpose()?;
        let action = match name {
            "serve" => {
                let listen = args.value("--listen")?;
                let listen = listen.unwrap_or_else(|| DEFAULT_LISTEN.to_owned());
                let listen = listen.parse();
                let listen =
                    listen.map_err(|_| "--listen needs an IP address and a port".to_owned())?;
                let certificate = args.value("--tls-cert")?.map(absolute).transpose()?;
                let tls = match (certificate, args.value("--tls-key")?) {
                    (Some(certificate), Some(key)) => Some((certificate, absolute(key)?)),
                    (None, None) => None,
                    _ => return Err("--tls-cert and --tls-key go together".to_owned()),
                };
                let [] = args.positional("only options")?;
                Action::Serve { listen, tls }
            }
            "token create" => {
                let kind = args.value("--kind")?;
                let kind = kind.map_or(Ok(Kind::Machine), |it| parse_kind(&it))?;
                let ttl = args.value("--ttl")?;
                let ttl = parse_ttl(ttl.as_deref().unwrap_or(DEFAULT_TTL));
                let ttl_seconds = ttl.ok_or("--ttl needs a time such as 15m or 2h")?;
                let uses = args.value("--uses")?.map_or(Ok(1), |it| it.parse());
                let uses = uses.ok().filter(|it| *it > 0);
                let uses = uses.ok_or("--uses needs a whole number from 1")?;
                let [] = args.positional("only options")?;
                Action::Ask(AdminRequest::CreateToken {
                    kind,
                    ttl_seconds,
                    uses,
                })
            }
            name => {
                let [machine] = args.positional("one machine")?;
                Action::Ask(match name {
                    "revoke" => AdminRequest::Revoke { machine },
                    _ => AdminRequest::Unquarantine { machine },
                })
            }
        };
        Ok(Self::Hub {
            action,
            data_dir,
            json,
        })
    }

    pub fn json(&self) -> bool {
        match self {
            Self::Own(command) => command.json,
            Self::Hub { json, .. } => *json,
        }
    }

    /// The hub has a runtime of its own.
    pub fn run(self) -> io::Result<ExitCode> {
        let in_runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
        };
        let (action, data_dir, json) = match self {
            Self::Own(command) => {
                let client = Client::from_environment()?;
                let Reply { text, code, .. } = in_runtime()?.block_on(command.perform(&client))?;
                println!("{text}");
                return Ok(code.into());
            }
            Self::Hub {
                action,
                data_dir,
                json,
            } => (action, data_dir, json),
        };
        let data_dir = match data_dir {
            Some(path) => path,
            None => Home::from_environment()?.root.join("hub-server"),
        };
        match action {
            Action::Serve { listen, tls } => {
                let options = Options {
                    listen,
                    data_dir,
                    tls,
                };
                server::run(options, |Ready { listen, hub_id }| {
                    // Its reader may have what it wanted and be gone.
                    let _ = match json {
                        true => writeln!(
                            io::stdout(),
                            "{}",
                            json!({"listen": listen, "hub_id": hub_id})
                        ),
                        false => writeln!(io::stdout(), "Hub {hub_id} listens on {listen}"),
                    };
                })?;
            }
            Action::Ask(request) => {
                // The hub can't tell: it hears only of its own user.
                if !matches!(Claim::from_environment()?, Claim::Owner) {
                    return Err(io::Error::other(
                        "only this machine's owner, at a shell, says which machines its hub lets in",
                    ));
                }
                let response = in_runtime()?.block_on(ask(&data_dir, &request))?;
                println!("{}", describe(&request, &response, json)?);
                if let (AdminRequest::CreateToken { ttl_seconds, .. }, false) = (&request, json) {
                    // Apart from the token, which may go on to another program.
                    let _ = writeln!(
                        io::stderr(),
                        "It is good for {}. On the machine that is to join, run `meridian-next hub join <address>` and \
                         paste it there when asked: as an argument, others on that machine could read it.",
                        meridian::wire::duration(*ttl_seconds)
                    );
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

/// A command as an agent gives it through its tool, where nobody can be asked anything.
pub fn parse_for_agent(
    args: Vec<String>,
    preferences: &Preferences,
) -> Result<own::Command, String> {
    let is_own = args.first().is_some_and(|it| own::NAMES.contains(&&**it));
    let command = is_own.then(|| own::Command::parse(args, preferences));
    let command = command.transpose()?.filter(own::Command::is_for_agents);
    command.ok_or_else(|| "only this machine's owner, at a shell, may do that".to_owned())
}

fn describe(request: &AdminRequest, response: &AdminResponse, json: bool) -> io::Result<String> {
    let text = match (request, response) {
        (
            _,
            AdminResponse::Token {
                token,
                kind,
                uses,
                expires_at,
            },
        ) => match json {
            true => json!({"token": token, "kind": kind, "uses": uses, "expires_at": expires_at})
                .to_string(),
            false => token.clone(),
        },
        (
            request,
            AdminResponse::Machine {
                machine_id,
                name,
                changed,
            },
        ) => {
            let revokes = matches!(request, AdminRequest::Revoke { .. });
            let still = "Each machine that trusted it still has to remove it itself";
            if json {
                let state = if revokes { "revoked" } else { "allowed" };
                let mut value = json!({
                    "machine_id": machine_id, "name": name, "state": state, "changed": changed,
                });
                if revokes {
                    value["note"] = json!(still);
                }
                return Ok(value.to_string());
            }
            match (revokes, changed) {
                (true, true) => format!(
                    "Revoked {name} ({machine_id}): this hub no longer connects it.\n{still}: a hub can't take \
                     back trust. There, run `meridian-next hub trust --remove {machine_id}`."
                ),
                (true, false) => format!("{name} ({machine_id}) was revoked before.\n{still}."),
                (false, true) => format!(
                    "{name} ({machine_id}) may connect again, and does so by itself within half a minute.\nIf the copy \
                     hasn't left yet, the two are soon shut out again: run `meridian-next hub leave` on that computer, then \
                     this again."
                ),
                (false, false) => format!("{name} ({machine_id}) was not in quarantine."),
            }
        }
        (_, AdminResponse::Several { name, machines }) => {
            return Err(io::Error::other(describe_several(name, machines)));
        }
        (_, AdminResponse::Error { message }) => return Err(io::Error::other(message.clone())),
    };
    Ok(text)
}

fn describe_several(name: &str, machines: &[Meant]) -> String {
    let mut lines = vec![format!(
        "{} machines have or had the name {name} in this hub, so nothing was changed. Give the ID of the one you mean:",
        machines.len()
    )];
    lines.extend(machines.iter().map(|it| {
        let standing = match it.standing {
            Standing::Online => "online",
            Standing::Offline => "offline, last seen",
            Standing::Left => "left",
            Standing::Revoked => "revoked",
        };
        let at = match (it.standing, it.at) {
            (Standing::Online, _) => String::new(),
            (_, Some(at)) => format!(" {}", meridian::wire::ago(at)),
            (_, None) => " never".to_owned(),
        };
        let quarantined = if it.quarantined {
            ", in quarantine"
        } else {
            ""
        };
        format!(
            "  {}  {standing}{at}{quarantined}, fingerprint {}",
            it.machine_id,
            trust::grouped(&it.fingerprint.to_string())
        )
    }));
    lines.join("\n")
}
