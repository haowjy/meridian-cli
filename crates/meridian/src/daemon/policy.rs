//! What an agent is held to, worked out here alone and at each start of its CLI: by what was chosen by hand, its profile and the settings.
//! The engine turns that into each CLI's own arguments. What whoever starts it is held to doesn't matter.
//!
//! **What a CLI can't be held to is said**, as is what of a profile isn't applied: nothing that it denies is open without a word.

use super::briefing::links_of;
use super::launch::Texts;
use super::requests::invalid;
use super::settings::Project;
use super::state::Recipe;
use crate::config::schema::Access;
use crate::git::repository_of;
use mars_schema::launch_bundle::{ExecutionPolicy, NativeStatus, ToolRuleSpec, ToolsSpec};
use mars_schema::tool_natives::opencode_v2_action;
use mars_schema::tool_policy::ToolAction;
use meridian_engine::LaunchMode;
use meridian_engine::adapter::{
    Approval, HarnessKind, OpenCodeRule, Policy, asks, holds, leaves_open, own_permissions,
};
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;

/// Of a profile, what Mars has made of it for one CLI. It is kept in `inputs/` for as long as the conversation has the profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rules {
    pub execution: ExecutionPolicy,
    pub tools: ToolsSpec,
}

/// What a launch comes to.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    pub policy: Policy,
    /// For whoever starts it.
    pub notes: Vec<String>,
}

/// Mars writes both for nothing.
pub fn chosen(name: &str) -> Option<&str> {
    Some(name).filter(|it| !matches!(*it, "auto" | "default"))
}

impl Rules {
    pub(super) fn approval(&self) -> io::Result<Option<Approval>> {
        let name = self.execution.approval.as_deref();
        let name = name.filter(|it| *it != "default");
        name.map(|it| {
            let known = Approval::named(it);
            known.ok_or_else(|| {
                invalid(format!(
                    "this build of Meridian doesn't know the approval mode {it}, which the profile names"
                ))
            })
        })
        .transpose()
    }

    /// Into the policy, what of the tools the CLI can be told, and what it can't.
    fn restrict(&self, policy: &mut Policy, harness: HarnessKind, is_chat: bool) -> Vec<String> {
        if harness == HarnessKind::OpenCode {
            return self.restrict_opencode(policy, is_chat);
        }
        let mut denied_instead = Vec::new();
        let mut open: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let mut only_some = false;
        for rule in &self.tools.rules {
            if rule.rule.action == ToolAction::Allow || rule.covered_by.is_some() {
                continue;
            }
            let (capability, pattern) = (rule.rule.capability.name(), &rule.rule.pattern);
            if capability == "*" {
                only_some = true;
                continue;
            }
            let written = match pattern {
                Some(pattern) => format!("{capability}({pattern})"),
                None => capability.to_owned(),
            };
            let is_question = rule.rule.action == ToolAction::Ask;
            if is_question && !asks(harness) {
                denied_instead.push(written.clone());
            }
            let (tools, commands) = match is_question && asks(harness) {
                true => (&mut policy.asked_tools, &mut policy.asked_commands),
                false => (&mut policy.denied_tools, &mut policy.denied_commands),
            };
            match (capability, pattern) {
                ("bash", Some(pattern)) => commands.push(pattern.clone()),
                ("bash", None) => {
                    commands.push("*".to_owned());
                    tools.extend(rule.native.iter().cloned());
                }
                _ => match tools_of(rule, harness) {
                    Some(names) => tools.extend(names.iter().cloned()),
                    None => {
                        let why = rule
                            .note
                            .as_deref()
                            .unwrap_or("nobody knows its name there");
                        open.entry(why).or_default().push(written);
                    }
                },
            }
        }
        for list in [
            &mut policy.denied_tools,
            &mut policy.denied_commands,
            &mut policy.asked_tools,
            &mut policy.asked_commands,
        ] {
            let mut seen = std::collections::BTreeSet::new();
            list.retain(|it| seen.insert(it.clone()));
        }
        let name = harness.name();
        let mut notes = Vec::new();
        if !denied_instead.is_empty() {
            notes.push(format!(
                "the profile has it ask before {}. {name} can't be held to that, so it is denied instead",
                denied_instead.join(", ")
            ));
        }
        if only_some {
            notes.push(
                "the profile allows only some tools, and this build doesn't apply that: it may use the others too".to_owned(),
            );
        }
        let open = open.into_iter().map(|(why, rules)| {
            format!(
                "{name} can't be held to what the profile says of {}: {why}",
                rules.join(", ")
            )
        });
        notes.extend(open);
        notes
    }

    /// OpenCode takes Mars's finished rule list, which includes any author overrides.
    fn restrict_opencode(&self, policy: &mut Policy, is_chat: bool) -> Vec<String> {
        let Some(rules) = &self.tools.opencode_permission else {
            return vec![
                "Mars didn't send OpenCode's permission rules, so the agent isn't held to the profile's tool rules"
                    .to_owned(),
            ];
        };
        policy.opencode_rules = rules
            .iter()
            .map(|rule| OpenCodeRule {
                action: opencode_v2_action(&rule.permission).to_owned(),
                resource: rule.pattern.clone(),
                effect: match rule.action {
                    ToolAction::Allow => "allow",
                    ToolAction::Ask => "ask",
                    ToolAction::Deny => "deny",
                }
                .to_owned(),
            })
            .collect();
        let mut open: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for rule in &self.tools.rules {
            if rule.rule.action == ToolAction::Allow
                || rule.covered_by.is_some()
                || rule.native_status != Some(NativeStatus::Unknown)
            {
                continue;
            }
            let (capability, pattern) = (rule.rule.capability.name(), &rule.rule.pattern);
            let written = match pattern {
                Some(pattern) => format!("{capability}({pattern})"),
                None => capability.to_owned(),
            };
            let why = rule
                .note
                .as_deref()
                .unwrap_or("nobody knows its name there");
            open.entry(why).or_default().push(written);
        }
        let mut notes: Vec<_> = open
            .into_iter()
            .map(|(why, rules)| {
                format!(
                    "opencode can't be held to what the profile says of {}: {why}",
                    rules.join(", ")
                )
            })
            .collect();
        // A chat has a tool for that too, which stays.
        let mut of_ours = policy.opencode_rules.iter().rev().filter(|it| {
            matches!(&*it.action, "shell" | "*")
                && (it.resource == "*" || it.resource.starts_with("meridian"))
        });
        let of_ours = of_ours.next();
        if !is_chat && of_ours.is_some_and(|it| it.action == "*" && it.effect == "deny") {
            notes.push(
                "the profile allows only some tools, and `meridian` in the shell isn't among them: all that a spawn can do there is answer"
                    .to_owned(),
            );
        }
        notes
    }

    /// Named rather than applied.
    fn ignored(&self) -> Option<String> {
        // Any other name is of one that this build can't tell from a sandbox.
        let is_open = |it: &str| matches!(it, "default" | "danger-full-access" | "full-access");
        let sandbox = self.execution.sandbox.as_deref();
        let ignored = [
            ("sandbox", sandbox.is_some_and(|it| !is_open(it))),
            ("network rules", self.execution.network.mode.is_some()),
            ("choice of MCP servers", !self.tools.mcp.is_empty()),
        ];
        let ignored = ignored.into_iter().filter(|(_, is_ignored)| *is_ignored);
        let ignored: Vec<_> = ignored.map(|(what, _)| what).collect();
        (!ignored.is_empty()).then(|| {
            format!(
                "this build doesn't apply the profile's {}",
                ignored.join(", ")
            )
        })
    }
}

/// None where the CLI has the tool and can't be told.
fn tools_of(rule: &ToolRuleSpec, harness: HarnessKind) -> Option<&[String]> {
    let permissions = rule.native_permission.as_ref();
    match permissions.filter(|it| harness == HarnessKind::Agy && !it.is_empty()) {
        // Its rules name what a skill is read by, and not a tool.
        Some(permissions) if rule.native.is_empty() => Some(permissions),
        _ if rule.native_status == Some(NativeStatus::Unknown) => None,
        _ => Some(&rule.native),
    }
}

/// What it comes to goes into the recipe and into the texts. `rules` are those of its profile.
pub fn hold(
    recipe: &mut Recipe,
    texts: &mut Texts,
    rules: Option<&Rules>,
    project: &Project,
) -> io::Result<Held> {
    let cli = recipe.harness;
    let name = cli.name();
    let is_chat = recipe.mode == LaunchMode::NativeTui;
    let config = &project.config.effective_config;
    let primary = is_chat.then_some(&config.primary);
    let mut notes = Vec::new();

    recipe.normalize_permissions();
    let named = match (recipe.approval_override, rules) {
        (None, Some(rules)) => rules.approval()?,
        (named, _) => named,
    };
    let approval = named.or(primary.and_then(|it| it.approval));
    let approval_mode = approval.unwrap_or_default();
    let by_arguments = own_permissions(cli, &recipe.permission_args);
    let mut policy = Policy {
        approval: by_arguments.is_none().then_some(approval_mode),
        allow_native_subagents: config
            .harness
            .get(name)
            .is_some_and(|it| it.allow_native_subagents),
        ..Policy::default()
    };
    if let Some(permissions) = by_arguments {
        policy.own_permissions = permissions;
        let replaced = match approval {
            Some(mode) => format!(", instead of `{mode}`"),
            None => String::new(),
        };
        notes.push(format!(
            "{name}'s own arguments say what the agent may do without asking{replaced}, so Meridian sets nothing of that and \
             doesn't know the approval mode"
        ));
    } else if !holds(cli, approval_mode) {
        policy.approval = Some(Approval::Open);
        notes.push(format!(
            "{name} can't be held to `{approval_mode}`, so it runs open"
        ));
    }

    let execution = rules.map(|it| &it.execution);
    // Mars was told of `effort_override` and a chat's settings, and names the level that the model has, or none where it takes none. `agy`
    // refuses one that isn't the one in the model's name.
    let effort = match execution {
        Some(it) => it.effort.as_deref(),
        None => (recipe.effort_override.as_deref()).or_else(|| Some(primary?.effort?.as_str())),
    };
    // A fork's parent may have been a chat, and gone by the settings for one.
    let of_parent = recipe.effort.as_deref().filter(|_| recipe.fork.is_some());
    let effort = effort.or(of_parent).and_then(chosen);
    policy.effort = effort.map(str::to_owned);
    recipe.effort.clone_from(&policy.effort);
    let compacts = execution.map(|it| (it.autocompact, it.autocompact_pct));
    let compacts = compacts.filter(|it| *it != (None, None)).or_else(|| {
        let primary = primary?;
        let tokens = primary.autocompact.and_then(|it| it.try_into().ok());
        Some((tokens, primary.autocompact_pct))
    });
    (policy.compact_tokens, policy.compact_percent) = compacts.unwrap_or_default();

    if let Some(rules) = rules {
        notes.extend(rules.restrict(&mut policy, cli, is_chat));
        notes.extend(rules.ignored());
    }
    add_folders(&mut policy, recipe, project, &mut notes);
    let open = leaves_open(cli, &policy, recipe.mode);
    let open = open.iter();
    notes.extend(open.map(|it| format!("in {name} the agent isn't held to {it}")));
    recipe.held_to_hash = Some(texts.add(serde_json::to_string(&policy)?));
    Ok(Held { policy, notes })
}

/// Where a CLI that asks lets it work without a question, and where it commits.
fn add_folders(policy: &mut Policy, recipe: &Recipe, project: &Project, notes: &mut Vec<String>) {
    let places = &recipe.places;
    if places.works_in() != places.cwd {
        policy.folders.push(places.works_in().to_owned());
    }
    for (name, folder) in &project.config.effective_config.workspace {
        let Some(path) = folder.path.as_ref().filter(|_| folder.access == Access::Rw) else {
            continue;
        };
        match path.canonicalize() {
            Ok(real) if real.is_dir() => policy.folders.push(plain_path(&real)),
            _ => notes.push(format!(
                "the folder `[workspace.{name}]` isn't there: {}",
                plain_path(path).display()
            )),
        }
    }
    // A session names files in its work item's directory by a link in the first, and the directory is in one of the others.
    policy.folders.push(plain_path(&links_of(project)));
    let (contexts, missing) = project.contexts();
    let open = contexts.iter().filter(|it| it.is_open);
    policy.folders.extend(open.map(|it| it.path.clone()));
    notes.extend(missing.iter().cloned());
    if policy.asks() {
        let all = [&places.cwd].into_iter().chain(&policy.folders);
        let mut repositories: Vec<_> = all
            .flat_map(|it| repository_of(it))
            .map(|it| plain_path(&it))
            .collect();
        repositories.sort();
        repositories.dedup();
        policy.repositories = repositories;
    }
}
