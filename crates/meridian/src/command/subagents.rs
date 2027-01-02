//! `spawn subagents`. Mars knows the agents and what each would run on now. This asks it in the command's own process, and the daemon only
//! which agent asks.

use super::args::Args;
use super::{Action, Common, DONE, Entry, Reply, action, say_warnings};
use crate::client::{Client, program};
use meridian::config::load::{load, resolve_project_root};
use meridian::config::schema::ReadBy;
use meridian::limits::{Audience, Claim, PROJECT_VARIABLE};
use meridian::mars::{for_caller, harnesses_that, refusal};
use meridian::transport::{Home, error};
use meridian_engine::adapter::HarnessKind;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

pub const COMMANDS: &[Entry] = &[Entry {
    name: "spawn subagents",
    summary: "list the agents you may start, and their models",
    usage: "\
usage:
  meridian-next spawn subagents [--all]
  meridian-next spawn subagents <agent> ...

  Which agents you may start, what each is for, and its models: what it runs on now, its backups, and when to pick which. Start
  one with `meridian-next spawn --agent <agent>`, and with --model to have it run on another model this time. A person, and an
  agent whose profile names none, gets all but those that are only for when somebody asks for them.
  --all        every agent installed in this project, also those that your profile doesn't name
  <agent>      one agent, with every model that its profile lists and why one can't run",
    parse,
}];

/// A model as Mars picked it, or as it stands in an agent's list. Mars gives more, and the JSON here has what this names.
#[derive(Debug, Deserialize, Serialize)]
struct Model {
    model: Option<String>,
    model_id: Option<String>,
    harness: Option<String>,
    effort: Option<String>,
    description: Option<String>,
    note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    /// Of the one that is picked: the file that says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decided_by: Option<DecidedBy>,
    /// The default that it stands in for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fell_back_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fell_back_message: Option<String>,
    /// Why nothing can run it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Reason {
    code: String,
    message: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct DecidedBy {
    layer: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Agent {
    name: String,
    #[serde(default)]
    description: Option<String>,
    mode: String,
    #[serde(rename(deserialize = "model-invocable"))]
    model_invocable: bool,
    #[serde(default)]
    subagents: Vec<String>,
    default: Option<Model>,
    #[serde(default)]
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Agents {
    agents: Vec<Agent>,
    #[serde(default)]
    warnings: Vec<String>,
}

fn parse(mut args: Args, common: &mut Common) -> Result<Action, String> {
    if common.machine.is_some() {
        return Err("the agents of another machine are listed there".to_owned());
    }
    let all = args.flag("--all");
    let names = args.words()?;
    // With a name `--all` adds nothing, and some give both.
    Ok(action(async move |client, json| {
        let own = match all || !names.is_empty() {
            true => None,
            false => asking(client).await?,
        };
        if let Some(own) = own.as_ref().filter(|it| !it.may_spawn) {
            let text = match json {
                true => {
                    json!({ "agents": [], "agent": own.agent, "empty": "cannot_spawn" }).to_string()
                }
                false => format!(
                    "This session may not spawn. To see the installed agents: {} spawn subagents --all",
                    program()
                ),
            };
            return Ok(Reply::new(text, json, DONE));
        }
        let Agents {
            mut agents,
            warnings,
        } = installed(client).await?;
        agents.sort_by(|a, b| a.name.cmp(&b.name));
        let warnings = say_warnings(client, &warnings, json);
        let text = if names.is_empty() {
            if !all {
                offer(&mut agents, own.as_ref());
            }
            match json {
                true => json!({ "agents": agents }).to_string(),
                false => list(&agents),
            }
        } else {
            let named = names.iter().map(|name| {
                let found = agents.iter().find(|it| it.name == *name);
                found.ok_or_else(|| {
                    let how = format!("`{} spawn subagents --all` lists them", program());
                    let problem = format!("no agent {name} is installed here. {how}");
                    error(io::ErrorKind::NotFound, problem)
                })
            });
            let named = named.collect::<io::Result<Vec<_>>>()?;
            match (json, &named[..]) {
                (true, [one]) => one_json(one).to_string(),
                (true, all) => all
                    .iter()
                    .map(|it| one_json(it))
                    .collect::<serde_json::Value>()
                    .to_string(),
                (false, all) => all
                    .iter()
                    .map(|it| one_text(it))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            }
        };
        Ok(Reply::new(warnings + &text, json, DONE))
    }))
}

struct Asking {
    agent: Option<String>,
    may_spawn: bool,
    subagents: Option<Vec<String>>,
}

/// The session that asks, if one of Meridian's does. Only the daemon knows that: a CLI's tool server has the variables of the conversation
/// that it was started in.
async fn asking(client: &Client) -> io::Result<Option<Asking>> {
    let Claim::Token(_) = client.origin.claim else {
        return Ok(None);
    };
    let own = client.show("", None).await?;
    Ok(Some(Asking {
        may_spawn: own.may_spawn != Some(false),
        agent: own.agent,
        subagents: own.subagents,
    }))
}

/// Those that the session may start, or all model-invocable ones where none were named.
/// A session from before this build has nothing recorded, so take its profile's list.
fn offer(agents: &mut Vec<Agent>, own: Option<&Asking>) {
    let named = match own {
        Some(Asking {
            subagents: Some(recorded),
            ..
        }) => recorded.clone(),
        Some(Asking {
            agent,
            subagents: None,
            ..
        }) => agents
            .iter()
            .find(|it| Some(&*it.name) == agent.as_deref())
            .map_or(Vec::new(), |it| it.subagents.clone()),
        None => Vec::new(),
    };
    agents.retain(|it| it.model_invocable && (named.is_empty() || named.contains(&it.name)));
}

/// Every agent, with what a spawn of it started now would run on.
async fn installed(client: &Client) -> io::Result<Agents> {
    let variable = |name: &str| std::env::var(name).ok();
    let here = std::env::current_dir()?;
    // What an agent starts belongs to the project of its session, wherever its shell is.
    let is_agent = matches!(client.origin.claim, Claim::Token(_));
    let own = variable(PROJECT_VARIABLE).filter(|it| is_agent && !it.is_empty());
    let project = own
        .map(PathBuf::from)
        .or_else(|| resolve_project_root(&here));
    let config = load(&Home::environment_root()?, project.as_deref(), None);
    let config = config.map_err(|why| error(io::ErrorKind::InvalidData, why.to_string()))?;
    let config = Arc::new(config).with_variables(ReadBy::Launch, !is_agent, variable);
    let config = config.map_err(|why| error(io::ErrorKind::InvalidInput, why.to_string()))?;
    let spawn = &config.effective_config.spawn;
    let is_out = |name: &str| HarnessKind::named(name).is_none() || spawn.denies_headless(name);

    let mut mars = for_caller();
    mars.arg("--root").arg(project.unwrap_or(here));
    mars.args(["agents", "list", "--json"]);
    for harness in harnesses_that(is_out) {
        mars.args(["--exclude-harness", &harness]);
    }
    let mut mars = tokio::process::Command::from(mars);
    let output = mars.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = output.output().await.map_err(|why| match why.kind() {
        io::ErrorKind::NotFound => error(
            why.kind(),
            meridian::mars::MarsError::NotInstalled.to_string(),
        ),
        _ => why,
    })?;
    let said = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let why = refusal(&said, &String::from_utf8_lossy(&output.stderr));
        return Err(io::Error::other(format!(
            "mars can't list the agents: {why}"
        )));
    }
    serde_json::from_str(&said).map_err(|why| {
        let problem = format!("what mars says of the agents can't be read: {why}");
        error(io::ErrorKind::InvalidData, problem)
    })
}

impl Model {
    fn name(&self) -> &str {
        self.model.as_deref().unwrap_or("(harness default)")
    }

    fn can_run(&self) -> bool {
        self.runs == Some(true)
    }

    fn has_role(&self, role: &str) -> bool {
        self.role.as_deref() == Some(role)
    }

    /// What it is like on any agent.
    fn about(&self) -> String {
        let parts = [&self.description, &self.note].into_iter().flatten();
        parts.map(String::as_str).collect::<Vec<_>>().join(" ")
    }
}

impl Agent {
    /// What a spawn of it gets now.
    fn running(&self) -> Option<&Model> {
        self.default.as_ref().filter(|it| it.harness.is_some())
    }

    /// Mars took the first that runs, so what is left comes after it.
    fn backups(&self) -> impl Iterator<Item = &Model> {
        let running = self.running();
        let models = self.models.iter().filter(move |_| running.is_some());
        models.filter(move |it| {
            it.has_role("backup")
                && it.can_run()
                && it.model != running.and_then(|it| it.model.clone())
        })
    }

    /// Those that somebody wrote down when to pick.
    fn noted(&self) -> impl Iterator<Item = (&Model, &str)> {
        let models = self.models.iter().filter(|it| it.can_run());
        models.filter_map(|it| Some((it, it.when.as_deref()?)))
    }

    fn line(&self) -> String {
        let models = match (self.running(), &self.default) {
            (Some(it), _) => {
                let model = match &it.fell_back_from {
                    Some(from) => format!("{from} → {}", it.name()),
                    None => it.name().to_owned(),
                };
                let backups: Vec<_> = self.backups().map(Model::name).collect();
                match backups.len() {
                    0 => model,
                    1 => format!("{model}; backup {}", backups[0]),
                    _ => format!("{model}; backups {}", backups.join(", ")),
                }
            }
            (None, Some(it)) => format!("{} · can't run", it.name()),
            (None, None) => "can't run".to_owned(),
        };
        let mut marks = Vec::new();
        if self.mode == "primary" {
            marks.push("primary");
        }
        if !self.model_invocable {
            marks.push("only when asked for");
        }
        let marks = match marks.is_empty() {
            true => String::new(),
            false => format!(" ({})", marks.join("; ")),
        };
        let about = self.description.as_deref().unwrap_or_default().trim();
        format!("- {} [{models}]{marks}: {about}", self.name)
    }
}

fn list(agents: &[Agent]) -> String {
    if agents.is_empty() {
        let program = program();
        return format!("No agent is installed here. `{program} mars -h` has how to add some.");
    }
    let mut lines = Vec::new();
    let mut aliases = BTreeMap::new();
    for agent in agents {
        lines.push(agent.line());
        for (model, when) in agent.noted() {
            let mark = if model.has_role("on-request") {
                " (on request)"
            } else {
                ""
            };
            lines.push(format!("  {}{mark}: {when}", model.name()));
        }
        let running = agent.running();
        let running = agent
            .models
            .iter()
            .filter(|it| running.is_some_and(|own| own.model == it.model));
        let noted = agent.noted().map(|it| it.0);
        for model in running.take(1).chain(agent.backups()).chain(noted) {
            aliases.insert(model.name(), model.about());
        }
    }
    aliases.retain(|_, about| !about.is_empty());
    if !aliases.is_empty() {
        lines.push("What each model is for:".to_owned());
        lines.extend(
            aliases
                .iter()
                .map(|(name, about)| format!("  {name}: {about}")),
        );
    }
    if agents.iter().any(|it| it.mode == "primary") {
        lines.push("A primary leads work of its own in a chat with the user. Spawn one only when nobody will steer it.".to_owned());
    }
    lines.push(
        "In brackets: the model that a spawn runs on now (after an arrow, in place of its default), then its backups in their order. \
         One marked (on request) runs only with --model."
            .to_owned(),
    );
    lines.push(format!(
        "One agent with all of its models, and why one can't run: {0} spawn subagents <agent>. Every installed agent: {0} spawn subagents --all",
        program()
    ));
    lines.join("\n")
}

fn one_json(agent: &Agent) -> serde_json::Value {
    let mut value = json!(agent);
    // As Mars and Python Meridian call it where one agent is shown.
    value["selected"] = value["default"].take();
    if let Some(fields) = value.as_object_mut() {
        fields.remove("default");
    }
    value
}

fn one_text(agent: &Agent) -> String {
    let name = &agent.name;
    let mut lines = Vec::new();
    lines.push(match (agent.running(), &agent.default) {
        (Some(it), _) => {
            let id = it
                .model_id
                .as_ref()
                .filter(|id| Some(*id) != it.model.as_ref());
            let id = id.map_or(String::new(), |it| format!(" ({it})"));
            let harness = it.harness.as_deref().unwrap_or_default();
            let instead = it.fell_back_from.as_ref();
            let instead = instead.map_or(String::new(), |it| {
                format!(", in place of its default {it}")
            });
            format!("{name} runs on {}{id} · {harness}{instead}", it.name())
        }
        (None, it) => {
            let why = it.as_ref().and_then(|it| it.error.as_deref());
            format!(
                "{name} can't run: {}",
                why.unwrap_or("no harness can run it")
            )
        }
    });
    if let Some(it) = &agent.default {
        let by = it.decided_by.as_ref();
        let by = by.and_then(|by| {
            by.path
                .as_ref()
                .map(|it| it.display().to_string())
                .or(by.layer.clone())
        });
        lines[0] += &by.map_or(String::new(), |it| format!("   [{it}]"));
        lines.extend(it.fell_back_message.clone());
    }
    if agent.mode == "primary" {
        let program = Audience::Person.program();
        lines.push(format!("It is a primary: the user starts it with `{program} -a {name}`. Spawn it only when nobody will steer it."));
    }
    lines.extend(agent.description.iter().map(|it| it.trim().to_owned()));
    if !agent.models.is_empty() {
        lines.push("To change it for one spawn, --model with:".to_owned());
        let role = |it: &Model| it.role.as_deref().unwrap_or_default().replace('-', " ");
        let widest = |of: &dyn Fn(&Model) -> usize| agent.models.iter().map(of).max().unwrap_or(0);
        let names = widest(&|it| it.name().chars().count());
        let roles = widest(&|it| role(it).len());
        for it in &agent.models {
            let why = it.reason.as_ref().map(|why| match &*why.code {
                // Mars blames an option that nobody gave.
                "excluded_by_caller" => "`spawn.deny_headless` rules out its harness",
                _ => &*why.message,
            });
            let about = match why {
                Some(why) if it.can_run() => why.to_owned(),
                Some(why) => format!("can't run: {why}"),
                None => [it.when.clone().unwrap_or_default(), it.about()]
                    .join(" ")
                    .trim()
                    .to_owned(),
            };
            let line = format!("  {:names$}  {:roles$}  {about}", it.name(), role(it));
            lines.push(line.trim_end().to_owned());
        }
    }
    lines.push(format!(
        "--model takes any other model that a harness here runs too: `{} mars models aliases`.",
        program()
    ));
    lines.join("\n")
}
