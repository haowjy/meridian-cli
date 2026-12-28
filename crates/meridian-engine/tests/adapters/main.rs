//! The engine without a CLI: its core with each adapter, over recorded and made-up lines. The core by
//! itself is in `core_trace.rs`. A CLI's own tests are in its module; here are those that hold for several.

mod acp;
mod agy;
mod claude;
mod codex;
mod codex_attached;
mod opencode;
mod pi;
mod replay;

use meridian_engine::adapter::{
    AcpProgram, HarnessKind, LaunchError, LaunchRequest, SessionMode, capabilities, plan_launch,
};
use meridian_engine::events::HarnessEvent as Event;
use replay::*;
use serde_json::{Value, json};

#[test]
fn a_failed_resume_or_fork_is_an_error_and_never_a_fresh_start() {
    for (kind, recording, id) in [
        (
            HarnessKind::Claude,
            "claude/bad-resume.txt",
            "11111111-3333-4111-8111-111111111111",
        ),
        (
            HarnessKind::Codex,
            "codex/bad-resume.txt",
            "aaaaaaaa-2222-4111-8111-111111111111",
        ),
        (HarnessKind::Agy, "agy/bad-resume.txt", "a"),
        (HarnessKind::Acp, "acp/bad-resume.txt", "a"),
        (HarnessKind::OpenCode, "opencode/bad-resume.txt", "a"),
    ] {
        for (mode, expected) in [
            (SessionMode::Resume("gone".into()), "resume_failed: "),
            (SessionMode::Fork("gone".into()), "fork_failed: "),
        ] {
            let mut run = Run::new(kind, mode, false, recording);
            run.input(message(id, true));
            run.rest();
            let started = |line: &Value| {
                ["thread/start", "session/new"]
                    .contains(&line["method"].as_str().unwrap_or_default())
                    || line["path"] == "/api/session"
            };
            assert!(!run.written().iter().any(started));
            let failure = run.events.last().unwrap();
            assert!(
                matches!(failure, Event::MessageFailed { reason, .. } if reason.starts_with(expected)),
                "{failure:?}"
            );
            run.exit();
            run.expect(&[&format!("sending {id}"), &format!("failed {id}"), "exited"]);
        }
    }

    let mode = SessionMode::Resume("wanted".into());
    let mut run = Run::new(HarnessKind::Claude, mode, false, "");
    run.input(message("a", true));
    run.feed(json!({ "type": "command_lifecycle", "command_uuid": "a", "state": "started" }));
    run.feed(json!({ "type": "system", "subtype": "init", "session_id": "another" }));
    run.expect(&["sending a", "started a", "error resume_failed"]);
}

#[test]
fn a_fork_that_is_its_parent_is_never_bound() {
    let mode = SessionMode::Fork("parent".into());
    let mut run = Run::new(HarnessKind::Claude, mode.clone(), false, "");
    run.input(message("a", true));
    run.feed(json!({ "type": "command_lifecycle", "command_uuid": "a", "state": "started" }));
    run.feed(json!({ "type": "system", "subtype": "init", "session_id": "parent" }));
    run.expect(&["sending a", "started a", "error fork_failed"]);

    let mut run = Run::new(HarnessKind::Codex, mode.clone(), false, "");
    run.input(message("a", true));
    run.feed(json!({ "id": "engine:initialize", "result": {} }));
    run.feed(json!({ "id": "engine:thread", "result": { "thread": { "id": "parent" } } }));
    run.expect(&["sending a", "failed a"]);

    let mut run = Run::new(HarnessKind::OpenCode, mode, false, "");
    run.input(message("a", true));
    run.feed(json!({ "event": { "type": "server.connected" } }));
    run.feed(json!({ "reply": "open", "status": 200, "body": { "data": { "id": "parent" } } }));
    run.expect(&["sending a", "failed a"]);
}

#[test]
fn launches_say_what_was_asked() {
    let mode = SessionMode::Resume("native".into());
    let mut request = LaunchRequest::new(HarnessKind::Claude, mode, "/work".into());
    request.model = Some("haiku".into());
    request.account_dir = Some("/accounts/work".into());
    request.cli_version = Some("2.1.358 (Claude Code)".into());
    let line = |request: &LaunchRequest| {
        let plan = plan_launch(request).unwrap();
        let args: Vec<_> = plan.args.iter().map(|arg| arg.to_str().unwrap()).collect();
        (args.join(" "), plan.env)
    };
    let (args, env) = line(&request);
    assert_eq!(
        args,
        "-p --input-format stream-json --output-format stream-json --verbose \
         --include-partial-messages --permission-prompt-tool stdio --resume native --model haiku"
    );
    request.mode = SessionMode::Fork("native".into());
    let (fork, _) = line(&request);
    let resumes = "--resume native";
    assert_eq!(
        fork,
        args.replace(resumes, &format!("{resumes} --fork-session"))
    );
    assert_eq!(env, [("CLAUDE_CONFIG_DIR".into(), "/accounts/work".into())]);
    let found = "2.1.99 (Claude Code)".to_owned();
    request.cli_version = Some(found.clone());
    let oldest = capabilities(HarnessKind::Claude).min_version;
    let too_old = LaunchError::UnsupportedVersion { found, oldest };
    assert_eq!(plan_launch(&request).unwrap_err(), too_old);

    let mut request = LaunchRequest::new(HarnessKind::Codex, SessionMode::Fresh, "/work".into());
    request.cli_version = Some("codex-cli 0.180.0".into());
    assert_eq!(line(&request).0, "app-server --stdio");
    request.lockdown = true;
    let (args, _) = line(&request);
    for setting in [
        r#"-c sandbox_mode="read-only""#,
        r#"-c approvals_reviewer="user""#,
        r#"-c web_search="disabled""#,
        "--disable apps",
    ] {
        assert!(args.contains(setting), "{setting}");
    }
}

#[test]
fn a_launch_that_cannot_be_as_asked_says_which_cli_and_what() {
    let refusal = |kind, change: &dyn Fn(&mut LaunchRequest)| {
        let mut request = LaunchRequest::new(kind, SessionMode::Fresh, "/work".into());
        change(&mut request);
        plan_launch(&request).unwrap_err().to_string()
    };
    for (kind, cli) in [
        (HarnessKind::Claude, "claude"),
        (HarnessKind::Codex, "codex"),
        (HarnessKind::Agy, "agy"),
        (HarnessKind::OpenCode, "opencode"),
        (HarnessKind::Fake, "fake"),
    ] {
        let skills = refusal(kind, &|it| it.skills.push("/a/skill".into()));
        assert_eq!(skills, format!("{cli} can't take skills"));
        let extensions = refusal(kind, &|it| it.extensions.push("/an/extension".into()));
        assert_eq!(extensions, format!("{cli} can't take extensions"));
        let acp = refusal(kind, &|it| it.acp = Some(AcpProgram::default()));
        assert_eq!(acp, format!("{cli} can't take ACP settings"));
    }
    let fork = |it: &mut LaunchRequest| it.mode = SessionMode::Fork("parent".into());
    assert_eq!(
        refusal(HarnessKind::Fake, &fork),
        "fake can't fork a session"
    );
    assert_eq!(
        refusal(HarnessKind::Codex, &fork),
        "a fork in codex needs a model: it doesn't take its parent's"
    );
}
