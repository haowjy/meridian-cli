//! As much of `mars build launch-bundle` as a launch reads. An agent's instructions are what the file `agent.md` in the
//! project's root holds at that moment, and `policy.json` beside it, if it is there, says what it may do. The sandbox that
//! `mars.toml` names for the agent goes before that, as with the real one. An agent has the fake harness, and `tester` a
//! model too. What is inherited goes before that only where the rank says so.

use serde_json::{Value, json};
use std::path::Path;

pub fn launch_bundle(value: impl Fn(&str) -> Option<String>) -> Value {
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
    let told = std::fs::read_to_string(Path::new(&root).join("agent.md")).unwrap();
    let nothing: [Value; 0] = [];
    let mut bundle = json!({
        "version": 5,
        "root": { "kind": "project", "path": root },
        "agent": value("--agent"),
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
        "skills": { "loaded": nothing, "available": nothing, "missing": nothing },
        "subagents": nothing,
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
