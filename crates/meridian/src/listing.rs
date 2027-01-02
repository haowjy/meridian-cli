//! How lists and settings look to a person. `--json` prints the answers themselves instead.

use crate::check::{Check, Report, Severity};
use meridian::plain::plain_line;
use meridian::wire::{
    ConfigReloaded, ConfigSetting, ConfigShown, HeldUp, HubPresence, ImportReport,
    OperationSchemas, OtherMachine, ThreadList, ThreadSummary, ago, duration,
};
use meridian::works::Item;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Of a column whose text can be of any length.
const WIDEST: usize = 72;

/// Aligned, with two spaces between. The last column isn't filled up.
pub fn table<const N: usize>(heads: [&str; N], rows: Vec<[String; N]>) -> String {
    let heads = heads.map(str::to_owned);
    let rows = rows.into_iter().map(|row| row.map(|it| plain_line(&it)));
    let rows: Vec<_> = std::iter::once(heads).chain(rows).collect();
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max();
    let widths: [usize; N] = std::array::from_fn(|column| width(column).unwrap_or(0));
    let line = |row: &[String; N]| {
        let cells = row.iter().zip(widths);
        let cells: Vec<_> = cells
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        cells.join("  ").trim_end().to_owned()
    };
    rows.iter().map(line).collect::<Vec<_>>().join("\n")
}

pub fn count(count: usize, one: &str) -> String {
    let more = if count == 1 { "" } else { "s" };
    format!("{count} {one}{more}")
}

pub fn or_dash(text: Option<&str>) -> String {
    text.filter(|it| !it.is_empty()).unwrap_or("-").to_owned()
}

/// On one line, whatever an agent wrote there.
fn short(text: &str) -> String {
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(WIDEST) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text,
    }
}

pub fn describe_presence(presence: HubPresence, last_at: Option<u64>) -> String {
    let last_seen = |what: &str| match last_at {
        Some(at) => format!("{what} {}", ago(at)),
        None => what.to_owned(),
    };
    match presence {
        HubPresence::Online => "online".to_owned(),
        HubPresence::Offline if last_at.is_none() => "offline".to_owned(),
        HubPresence::Offline => last_seen("offline, last seen"),
        HubPresence::Revoked => last_seen("revoked on the hub"),
        HubPresence::Left => last_seen("left the hub"),
        HubPresence::Absent => "not in this hub".to_owned(),
        HubPresence::Unknown => "unknown".to_owned(),
    }
}

fn state(thread: &ThreadSummary) -> String {
    match thread.machine_presence {
        None | Some(HubPresence::Online) => match thread.unreachable {
            true => format!("can't be reached, was {}", state_as_said(thread)),
            false => state_as_said(thread),
        },
        Some(presence) => format!(
            "{}, was {}",
            describe_presence(presence, None),
            state_as_said(thread)
        ),
    }
}

fn state_as_said(thread: &ThreadSummary) -> String {
    let mut state = status(thread);
    let held_up = thread.chat_reports.as_ref().and_then(|it| it.held_up);
    let why = match held_up {
        Some(HeldUp::WaitsForPerson) => ", waits for its person",
        Some(HeldUp::RequestOpen) => ", something its person asked for is still running",
        Some(HeldUp::OnlyWithPrompts) => {
            ", gets reports only with its person's prompts until it is opened again"
        }
        Some(HeldUp::NotWithThisCli) => ", takes no reports or messages",
        _ => "",
    };
    if !why.is_empty() {
        state = match &thread.idle {
            Some(_) => state,
            // Whether a turn runs its client may not know.
            None if held_up == Some(HeldUp::NotWithThisCli) => "open".to_owned(),
            // It has had no turn that anybody knows the end of.
            None => "idle".to_owned(),
        } + why;
    }
    match &thread.chat_reports {
        Some(it) if !it.ready.is_empty() => {
            let how = match it.come_by_themselves {
                true => "ready",
                false => "ready, but none comes by itself",
            };
            format!("{state}, reports {how}: {}", it.ready.len())
        }
        _ => state,
    }
}

fn status(thread: &ThreadSummary) -> String {
    if thread.waiting_permission {
        return "waiting on you".to_owned();
    }
    match &thread.idle {
        // One that is over says how it went.
        Some(idle) if thread.duration_secs.is_none() => {
            let warmth = match idle.warm {
                true => "(warm)",
                false => "(COLD)",
            };
            format!("idle {} {warmth}", duration(idle.seconds))
        }
        _ if thread.may_not_have_arrived => {
            format!("{}, may not have reached you", thread.status)
        }
        _ => thread.status.clone(),
    }
}

/// Why another machine's rows aren't as it is now, where that is more than how old they are.
fn about(machine: &OtherMachine) -> Option<String> {
    let heard = machine.heard_seconds_ago.map(duration);
    let known = match &heard {
        Some(age) => format!("What it runs is from {age} ago"),
        None => "What it runs isn't known".to_owned(),
    };
    match &machine.problem {
        Some(problem) => {
            let next_step = match problem.next_step.as_str() {
                "" => String::new(),
                next_step => format!(" {next_step}"),
            };
            Some(format!("Note: {}. {known}.{next_step}", problem.message))
        }
        None if machine.being_asked && heard.is_none() => Some(format!(
            "Note: {} hasn't answered yet. {known}. Look again in a moment, or with --refresh, which waits.",
            machine.name
        )),
        None => None,
    }
}

/// Rows of every project say which one, and with those of another machine all say which machine.
pub fn threads(list: &ThreadList, details: bool) -> String {
    let project = match (&list.project_name, &list.project_id) {
        (Some(name), _) => name,
        (None, Some(id)) => id,
        (None, None) => "all projects",
    };
    let mut text = format!("{}: {project}\n", list.machine);
    let is_global = list.project_id.is_none();
    let row = |thread: &ThreadSummary| {
        let took = thread.elapsed_secs.map(|it| duration(it as u64));
        let mut desc = short(thread.desc.as_deref().unwrap_or_default());
        let mut before = Vec::new();
        if is_global {
            before.push(thread.project_name.clone().unwrap_or_default());
        }
        if let Some(machine) = &thread.started_for {
            before.push(format!("for {machine}"));
        }
        before.retain(|it| !it.is_empty());
        if !before.is_empty() {
            desc = format!("[{}] {desc}", before.join("; "));
        }
        [
            thread.handle.clone(),
            or_dash(thread.agent.as_deref().or(thread.harness.as_deref())),
            or_dash(thread.work_id.as_deref()),
            state(thread),
            or_dash(took.as_deref()),
            desc,
        ]
    };
    let heads = ["SPAWN", "AGENT", "WORK", "STATE", "DURATION", "DESC"];
    let is_of_many = list.threads.iter().any(|it| {
        let is_other = it.machine.as_ref().is_some_and(|it| *it != list.machine);
        is_other || it.cache_age_seconds.is_some()
    });
    let rows = match is_of_many {
        false => table(heads, list.threads.iter().map(row).collect()),
        true => {
            let [handle, agent, work, state, took, desc] = heads;
            let heads = [handle, "MACHINE", "HEARD", agent, work, state, took, desc];
            let row = |thread: &ThreadSummary| {
                let [handle, agent, work, state, took, desc] = row(thread);
                let machine = thread.machine.as_ref().unwrap_or(&list.machine).clone();
                // Of a spawn of this machine's its machine says by itself when something changes.
                let is_told = !thread.handle.contains('/') && !thread.unreachable;
                let heard = thread.cache_age_seconds.filter(|_| !is_told);
                let heard = match heard {
                    Some(age) => format!("{} ago", duration(age)),
                    None if thread.machine.is_some() && !is_told => "-".to_owned(),
                    None => "now".to_owned(),
                };
                [handle, machine, heard, agent, work, state, took, desc]
            };
            table(heads, list.threads.iter().map(row).collect())
        }
    };
    if list.threads.is_empty() {
        text += "\nNone.";
    } else if details {
        let mut lines = rows.lines();
        text += &format!("\n{}", lines.next().unwrap_or_default());
        for (thread, line) in list.threads.iter().zip(lines) {
            text += &format!("\n{line}");
            let path = |it: &Option<std::path::PathBuf>| it.as_deref().map(shown_path);
            let about = [
                ("harness", thread.harness.clone()),
                ("model", thread.model.clone()),
                ("started by", thread.parent.clone()),
                ("forked from", thread.forked_from.clone()),
                ("terminal", thread.terminal.clone()),
                ("works in", path(&thread.task_dir)),
                ("since", Some(thread.created_at.clone())),
            ];
            let about = about.into_iter().filter_map(|(what, it)| Some((what, it?)));
            let about: Vec<_> = about.map(|(what, it)| format!("{what} {it}")).collect();
            text += &format!("\n    {}", about.join(", "));
        }
    } else {
        text += &format!("\n{rows}");
    }
    if let Some(total) = list.total_count {
        let shown = list.threads.len();
        text += &format!("\n\n{shown} of {total}; --limit <n> shows more.");
    }
    let mut notes: Vec<_> = list.other_machines.iter().filter_map(about).collect();
    let problems = list.problems.iter();
    notes.extend(problems.map(|it| format!("Note: {}. {}", it.message, it.next_step)));
    if !notes.is_empty() {
        text += &format!("\n\n{}", notes.join("\n"));
    }
    text
}

pub fn with_warnings(mut text: String, warnings: &[String]) -> String {
    for warning in warnings {
        text += &format!("\nWarning: {warning}");
    }
    text.trim().to_owned()
}

/// A work item as `--json` has it.
#[derive(Serialize)]
pub struct WorkItem {
    pub name: String,
    pub status: String,
    pub goal: Option<String>,
    /// Empty without one, as Python Meridian has it.
    pub description: String,
    pub created_at: String,
    pub archived_at: Option<String>,
    /// The name of the one that it is part of.
    pub parent: Option<String>,
    pub work_dir: PathBuf,
}

impl WorkItem {
    pub fn new(item: &Item, work_dir: PathBuf, parent: Option<String>) -> Self {
        Self {
            name: item.name().to_owned(),
            status: item.status().to_owned(),
            goal: item.goal().map(str::to_owned),
            description: item.description().unwrap_or_default().to_owned(),
            created_at: item.created_at(),
            archived_at: item.archived_at().map(str::to_owned),
            parent,
            work_dir,
        }
    }
}

/// `depths` is how far below another each is.
pub fn work(items: &[WorkItem], depths: &[usize], warnings: &[String]) -> String {
    let rows = items.iter().zip(depths);
    let rows = rows.map(|(work, depth)| {
        let about = work.goal.as_deref().unwrap_or(&work.description);
        let below = match depth {
            0 => String::new(),
            depth => format!("{}└ ", "  ".repeat(depth - 1)),
        };
        [
            below + &work.name,
            short(&work.status),
            work.created_at.clone(),
            short(about),
        ]
    });
    let text = match items.is_empty() {
        true => "No work items.".to_owned(),
        false => table(["WORK", "STATUS", "CREATED", "GOAL"], rows.collect()),
    };
    with_warnings(text + "\n", warnings)
}

/// What an import did. What can fail for hundreds of files is only counted beyond the first few: `--json` has all of it.
pub fn import(report: &ImportReport) -> String {
    const SHOWN: usize = 10;
    let sessions = |count: usize| match count {
        1 => "1 session".to_owned(),
        count => format!("{count} sessions"),
    };
    let home = shown_path(&report.python_home);
    let mut lines = vec![format!(
        "Imported from {home}: {} new, {} updated, {} unchanged.",
        report.new, report.updated, report.unchanged
    )];
    if report.kept > 0 {
        let (stay, them) = match report.kept {
            1 => ("stays as it was", "it"),
            _ => ("stay as they were", "them"),
        };
        lines.push(format!(
            "{} {stay} imported: Python Meridian has less of {them} now, or the CLI has deleted the conversation.",
            sessions(report.kept)
        ));
    }
    if report.continued_here > 0 {
        lines.push(format!(
            "{} were continued here since they were imported, so they weren't looked at.",
            sessions(report.continued_here)
        ));
    }
    let mut list = |head: String, items: Vec<String>| {
        if items.is_empty() {
            return;
        }
        lines.push(head);
        let more = items.len().saturating_sub(SHOWN);
        lines.extend(items.into_iter().take(SHOWN).map(|it| format!("  {it}")));
        lines.extend((more > 0).then(|| format!("  and {more} more (--json lists all)")));
    };
    let skipped = report.skipped.iter();
    let skipped = skipped.map(|it| format!("{} in {}: {}", it.session, it.project, it.why));
    list(
        format!("{} skipped for now:", sessions(report.skipped.len())),
        skipped.collect(),
    );
    let new_ids = report.new_ids.iter();
    let new_ids = new_ids.map(|it| format!("{} in {} is {}", it.old, it.project, it.new));
    list(
        format!(
            "{} got a new ID, as another one has the old:",
            sessions(report.new_ids.len())
        ),
        new_ids.collect(),
    );
    list(
        "Not everything could be read:".to_owned(),
        report.problems.clone(),
    );
    if report.left_behind > 0 {
        lines.push(format!(
            "{} left behind: the CLI has deleted the conversation, and there is no record of what came of it. {} says what each was.",
            sessions(report.left_behind),
            shown_path(&report.left_behind_file)
        ));
    }
    lines.join("\n") + "\n"
}

/// As a person writes it: Windows' `\\?\` is left out where the path works without.
pub fn shown_path(path: &Path) -> String {
    meridian_engine::plain_path(path).display().to_string()
}

/// The orders that a project's people have for its agents, and the work of whoever asks.
#[derive(Serialize)]
pub struct StandingOrders {
    pub project: Option<String>,
    pub project_id: Option<String>,
    pub agent: Option<String>,
    /// Of an agent that asks: whether it may start spawns.
    pub may_spawn: Option<bool>,
    pub spawn_id: Option<String>,
    pub chat_id: Option<String>,
    pub standing: Vec<StandingFile>,
    pub warnings: Vec<String>,
    pub work: Option<WorkItem>,
}

#[derive(Serialize)]
pub struct StandingFile {
    /// `project`, or `agent` for the asking agent's own.
    pub scope: &'static str,
    pub store: &'static str,
    pub path: PathBuf,
    pub text: String,
}

pub fn standing(orders: &StandingOrders) -> String {
    let mut parts = Vec::new();
    for file in &orders.standing {
        let of = match file.scope {
            "agent" => format!("for {}", or_dash(orders.agent.as_deref())),
            _ => "for everyone".to_owned(),
        };
        let text = file.text.trim();
        parts.push(format!(
            "Standing orders {of} ({}):\n{text}",
            shown_path(&file.path)
        ));
    }
    if parts.is_empty() {
        parts.push("No standing orders.".to_owned());
    }
    if let Some(work) = &orders.work {
        let mut lines = vec![format!("Work item: {} ({})", work.name, work.status)];
        let about = [
            ("Goal", work.goal.as_deref()),
            ("Description", Some(&*work.description)),
        ];
        let about = about
            .into_iter()
            .filter_map(|(what, it)| Some((what, it.filter(|it| !it.is_empty())?)));
        lines.extend(about.map(|(what, it)| format!("{what}: {it}")));
        lines.push(format!("Directory: {}", shown_path(&work.work_dir)));
        parts.push(lines.join("\n"));
    }
    if orders.may_spawn == Some(false) {
        parts.push("This session may not start spawns.".to_owned());
    }
    with_warnings(parts.join("\n\n") + "\n", &orders.warnings)
}

fn settings<'a>(settings: impl Iterator<Item = &'a ConfigSetting>) -> String {
    let row = |setting: &ConfigSetting| {
        let value = match &setting.value {
            _ if setting.redacted => "(set; only its owner is shown it)".to_owned(),
            None => "-".to_owned(),
            Some(Value::String(text)) => text.clone(),
            Some(value) => value.to_string(),
        };
        [
            setting.key.clone(),
            short(&value),
            setting.source.clone(),
            setting.tier.clone(),
            setting.scope.clone(),
        ]
    };
    let heads = ["KEY", "VALUE", "SOURCE", "TIER", "SCOPE"];
    table(heads, settings.map(row).collect())
}

pub fn setting(setting: &ConfigSetting) -> String {
    settings(std::iter::once(setting))
}

pub fn config(shown: &ConfigShown) -> String {
    let mut lines = Vec::new();
    if let Some(problem) = &shown.last_reload_error {
        lines.push(format!(
            "NOT IN USE: the files as they are now have a mistake, so this is what was read before.\n\
             {problem}\n"
        ));
    }
    if let Some(root) = &shown.project_root {
        let id = or_dash(shown.project_id.as_deref());
        lines.push(format!("Project: {} (ID {id})", shown_path(root)));
    }
    if let Some(root) = &shown.mars_root {
        lines.push(format!("Mars: {}", shown_path(root)));
    }
    lines.push(format!("Generation: {}\n", shown.generation));
    lines.push(settings(shown.settings.iter()));
    let warnings = shown
        .warnings
        .iter()
        .map(|it| format!("{}: {}", it.key, it.message));
    with_warnings(lines.join("\n") + "\n", &warnings.collect::<Vec<_>>())
}

pub fn reloaded(done: &ConfigReloaded) -> String {
    let mut lines = vec![match done.dry_run {
        true => format!(
            "The files are valid. Generation {} stays in use.",
            done.generation
        ),
        false => format!("Read again: generation {}.", done.generation),
    }];
    if done.changed.values().all(Vec::is_empty) {
        lines.push("Nothing changed since they were last read.".to_owned());
    }
    for (tier, keys) in &done.changed {
        let when = match tier.as_str() {
            "live" => "at once",
            "next-spawn" => "to the next spawn",
            _ => "to a thread's next start",
        };
        lines.push(format!("Applies {when} ({tier}): {}", keys.join(", ")));
    }
    if !done.unconfirmed.is_empty() {
        lines.push(format!(
            "This counts only once the project's user has confirmed it, by `meridian-next config confirm`: {}",
            done.unconfirmed.join(", ")
        ));
    }
    if let Some(forced) = &done.forced {
        let what = match done.dry_run {
            true => "Would start",
            false => "Will start",
        };
        let of = |handles: &[String]| match handles.is_empty() {
            true => "none".to_owned(),
            false => handles.join(", "),
        };
        lines.push(format!(
            "{what} by the new configuration next time: {}",
            of(&forced.marked)
        ));
        if !forced.marked.is_empty() {
            lines.push(format!("Note: {}", forced.warning));
        }
        if !forced.skipped_interactive.is_empty() {
            let chats = forced.skipped_interactive.join(", ");
            lines.push(format!(
                "Open chats keep what they have until they are continued: {chats}"
            ));
        }
        if !forced.incompatible_identity.is_empty() {
            let threads = forced.incompatible_identity.join(", ");
            lines.push(format!(
                "Left alone, as their account is another one now: {threads}"
            ));
        }
    }
    let warnings = done
        .warnings
        .iter()
        .map(|it| format!("{}: {}", it.key, it.message));
    with_warnings(lines.join("\n") + "\n", &warnings.collect::<Vec<_>>())
}

pub fn operations(schemas: &OperationSchemas) -> String {
    let word = |value: Value| value.as_str().unwrap_or_default().to_owned();
    let rows = schemas.operations.iter().map(|it| {
        [
            it.name.clone(),
            or_dash(it.cli_command.as_deref()),
            it.caller_policy.clone(),
            word(json!(it.remote_scope)),
        ]
    });
    let rows = table(["OPERATION", "COMMAND", "CALLER", "REMOTE"], rows.collect());
    format!("{rows}\n\n`schema <operation>` prints what goes in and what comes out.")
}

/// The sum is the last line, which is what agents read of a long answer. `checks` are those that were asked for.
/// `in_dir` names the folder when the caller gave no path.
pub fn findings(report: &Report, checks: &[Check], in_dir: Option<&Path>) -> String {
    let all = &report.findings;
    let lines = all.iter().map(|it| {
        let severity = match it.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let line = it.line.map_or(String::new(), |it| format!(":{it}"));
        let text = format!(
            "{}{line} [{}] {}",
            it.file.display(),
            it.check.name(),
            it.message
        );
        format!("  {severity}: {}\n", plain_line(&text))
    });
    let looked_at = checks.iter().map(|it| match it {
        Check::Links => count(report.links, "link"),
        Check::Mermaid => count(report.diagrams, "diagram"),
        Check::Guides => count(report.guides, "guide"),
    });
    let looked_at: Vec<_> = std::iter::once(count(report.files, "file"))
        .chain(looked_at)
        .collect();
    let errors = all.iter().filter(|it| it.severity == Severity::Error);
    let errors = errors.count();
    let sum = match all.is_empty() {
        true => "No issues found".to_owned(),
        false => format!(
            "{}, {}",
            count(errors, "error"),
            count(all.len() - errors, "warning")
        ),
    };
    let place = in_dir.map_or(String::new(), |it| {
        format!(" in {}", plain_line(&it.display().to_string()))
    });
    format!(
        "{}{sum}{place} ({})",
        lines.collect::<String>(),
        looked_at.join(", ")
    )
}
