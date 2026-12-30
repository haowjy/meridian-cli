//! As much of `mars build launch-bundle` as a launch reads. An agent's profile is the file `agent.md` in the project's root as it
//! is at that moment, a skill the file `NAME.skill.md` there, and `policy.json` beside it, if it is there, says what it may do. The sandbox that
//! `mars.toml` names for the agent goes before that, as with the real one. An agent has the fake harness, and `tester` a
//! model too. What is inherited goes before that only where the rank says so.

use serde_json::{Value, json};
use std::io::Read;
use std::path::Path;

/// Any other command. `list` says as the real one does which project it is in, and all others what they were given, and end with 7.
pub fn command() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["--json", "list"] {
        let here = std::env::current_dir().unwrap();
        let mut above = here.ancestors();
        let project = above.find(|it| it.join("mars.toml").exists());
        let kind = if project.is_some() { "project" } else { "user" };
        return println!("{}", json!({ "root": { "kind": kind, "path": project } }));
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let args: Vec<_> = args.iter().map(|it| format!("{it:?}")).collect();
    let managed = std::env::var("MERIDIAN_MANAGED").unwrap_or_default();
    println!("[{}] {input} managed={managed}", args.join(" "));
    eprintln!("mars's pid {}", std::process::id());
    std::process::exit(7);
}

pub fn launch_bundle(values: impl Fn(&str) -> Vec<String>) -> Value {
    let value = |name: &str| values(name).into_iter().next();
    let root = value("--root").unwrap();
    let is_above = value("--inherited-rank").is_some_and(|it| it == "above-profile");
    let choose = |name: &str, own: &str| {
        let inherited = value(&format!("--inherited-{name}")).filter(|_| is_above);
        match (value(&format!("--{name}")), inherited) {
            (Some(asked), _) => (asked, "cli"),
            (None, Some(inherited)) => (inherited, "inherited"),
            (None, None) => (own.to_owned(), "profile"),
        }
    };
    let (harness, harness_source) = choose("harness", "fake");
    let is_tester = value("--agent").is_some_and(|it| it == "tester");
    let own = if is_tester { "its-own" } else { "" };
    let (model, model_source) = choose("model", own);
    let read = |name: &str| std::fs::read_to_string(Path::new(&root).join(name)).ok();
    let file = value("--agent").map(|_| Path::new(&root).join("agent.md"));
    let profile = file.as_ref().map(|_| read("agent.md").unwrap());
    let mut missing = Vec::new();
    let skills = values("--skill").into_iter().filter_map(|it| {
        let found = read(&format!("{it}.skill.md"));
        found.or_else(|| {
            missing.push(it);
            None
        })
    });
    let parts = profile.into_iter().chain(skills);
    let parts: Vec<_> = parts.map(|it| mars_schema::agent::read(&it)).collect();
    let told = parts.iter().filter_map(|it| it.body.as_deref());
    let told = told.collect::<Vec<_>>().join("\n");
    let subagents = parts.into_iter().filter_map(|it| it.fields);
    let subagents: Vec<_> = subagents.flat_map(|it| it.subagents).collect();
    let nothing: [Value; 0] = [];
    let mut bundle = json!({
        "version": 5,
        "root": { "kind": "project", "path": root },
        "agent": value("--agent"),
        "agent_source_path": file,
        "routing": {
            "model": model, "model_token": model, "harness": harness, "harness_model": model,
            "provider_constraint": null, "selection_kind": "fixed", "match_evidence": "passthrough",
            "harness_model_source": "passthrough", "harness_model_confidence": "unknown",
            "candidate_slugs": nothing, "catalog_row": null,
            "route_trace": {
                "version": 3, "model_attempts": nothing, "selected": null, "outcome": "selected",
                "scope": {
                    "mode": "unrestricted", "enabled_harnesses": nothing, "excluded_harnesses": nothing,
                    "target_source": { "field": "none", "origin": "unset", "path": null },
                },
            },
        },
        "execution_policy": {
            "effort": null, "approval": null, "sandbox": null, "autocompact": null, "autocompact_pct": null,
            "timeout": null, "network": { "mode": null, "allow": nothing, "deny": nothing },
        },
        "prompt_surface": { "system_instruction": told, "supplemental_documents": nothing },
        "scaffold_slots": {
            "completion_contract": "", "context_prompt": "", "user_prompt_file": "", "context_files": "",
            "prior_session_context": "", "spawn_metadata": "",
        },
        "tools": {
            "rules": nothing, "capability_natives": {}, "allowed": nothing, "disallowed": nothing, "mcp": nothing,
        },
        "skills": { "loaded": nothing, "available": nothing, "missing": missing },
        "subagents": subagents,
        "provenance": { "harness_source": harness_source, "model_source": model_source },
        "warnings": nothing,
    });
    if let Ok(policy) = std::fs::read(Path::new(&root).join("policy.json")) {
        let policy: Value = serde_json::from_slice(&policy).unwrap();
        for (name, value) in policy.as_object().unwrap() {
            bundle["execution_policy"][name] = value.clone();
        }
    }
    let settings = std::fs::read_to_string(Path::new(&root).join("mars.toml")).unwrap_or_default();
    let settings: toml::Table = settings.parse().unwrap();
    let own = settings
        .get("agents")
        .and_then(|it| it.get(value("--agent")?));
    if let Some(sandbox) = own.and_then(|it| it.get("sandbox")) {
        bundle["execution_policy"]["sandbox"] = json!(sandbox.as_str());
    }
    bundle
}
