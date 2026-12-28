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
            let failed = format!("failed {id}");
            // Claude has no handshake: it says so only after it got the message.
            if kind == HarnessKind::Claude {
                run.expect(&[&format!("sending {id}"), &failed, "exited"]);
            } else {
                run.expect(&[&failed, "exited"]);
            }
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
    run.expect(&["failed a"]);

    let mut run = Run::new(HarnessKind::OpenCode, mode, false, "");
    run.input(message("a", true));
    run.feed(json!({ "event": { "type": "server.connected" } }));
    run.feed(json!({ "reply": "open", "status": 200, "body": { "data": { "id": "parent" } } }));
    run.expect(&["failed a"]);
}

/// The CLIs that a message waits for, each with a recording that begins with its handshake.
const HANDSHAKES: [(HarnessKind, &str); 5] = [
    (HarnessKind::Codex, "codex/join-and-interrupt.txt"),
    (HarnessKind::Agy, "agy/reply-tool.txt"),
    (HarnessKind::Acp, "acp/grok-tools.txt"),
    (HarnessKind::OpenCode, "opencode/lost-text.txt"),
    (HarnessKind::Pi, "pi/conversation.txt"),
];

fn wrote(run: &Run, text: &str) -> bool {
    run.written
        .iter()
        .any(|line| line.to_string().contains(text))
}

/// How many lines the CLI says before `a` is written. Checks that until then the log has it unsent, so a host
/// that dies meanwhile leaves no doubt about it.
fn handshake(kind: HarnessKind, recording: &str) -> usize {
    let mut run = Run::new(kind, SessionMode::Fresh, true, recording);
    run.input(message("a", true));
    for lines in 0.. {
        let sending = briefs(&run.events).contains(&"sending a".to_owned());
        assert_eq!(sending, wrote(&run, "text of a"), "{kind:?}, line {lines}");
        if sending {
            return lines;
        }
        run.until("");
    }
    unreachable!()
}

#[test]
fn a_message_is_sending_only_once_it_is_written() {
    for (kind, recording) in HANDSHAKES {
        assert!(handshake(kind, recording) > 0, "{kind:?}");
    }
}

#[test]
fn a_message_withdrawn_during_a_handshake_is_never_written() {
    for (kind, recording) in HANDSHAKES {
        let lines = handshake(kind, recording);
        for before in 0..lines {
            let mut run = Run::new(kind, SessionMode::Fresh, true, recording);
            run.input(message("a", true));
            (0..before).for_each(|_| run.until(""));
            run.input(interrupt(Some("a")));
            run.input(message("b", true));
            (before..lines).for_each(|_| run.until(""));
            assert!(!wrote(&run, "text of a"), "{kind:?}, line {before}");
            assert!(wrote(&run, "text of b"), "{kind:?}, line {before}");
            let events = briefs(&run.events);
            let of_a: Vec<_> = events.iter().filter(|it| it.ends_with(" a")).collect();
            assert_eq!(of_a, ["withdrawn a"], "{kind:?}, line {before}");
        }
    }
}

#[test]
fn launches_say_what_was_asked() {
    let native = "2b1c8a90-5f0e-4c1d-9a77-0d5a3f1e6b42";
    let mode = SessionMode::Resume(native.into());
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
         --include-partial-messages --permission-prompt-tool stdio "
            .to_owned()
            + &format!("--resume {native} --model haiku")
    );
    request.mode = SessionMode::Fork(native.into());
    let (fork, _) = line(&request);
    let resumes = format!("--resume {native}");
    assert_eq!(
        fork,
        args.replace(&resumes, &format!("{resumes} --fork-session"))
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

    // Given anything else, these two may pick another session.
    let whole = "2b1c8a90-5f0e-4c1d-9a77-0d5a3f1e6b42";
    for (kind, cli) in [(HarnessKind::Claude, "claude"), (HarnessKind::Pi, "pi")] {
        let not_whole = ["", "2b1c8a90", &whole[..35], "my work", "/a/session.jsonl"];
        for id in not_whole {
            for mode in [SessionMode::Resume(id.into()), SessionMode::Fork(id.into())] {
                let refused = refusal(kind, &|it| it.mode = mode.clone());
                assert_eq!(
                    refused,
                    format!("{cli} can't take a session without its whole ID")
                );
            }
        }
        let request = LaunchRequest::new(kind, SessionMode::Fork(whole.into()), "/work".into());
        assert!(plan_launch(&request).is_ok());
    }
}

/// What a diagnostic may not hold, wherever it stands, and what it may.
const PRIVATE: [(&str, &str); 6] = [
    (
        "429: limit for org-Ab12 (me@example.org), key sk-proj-1*2. Later",
        "429: limit for [left out] ([left out]), key [left out] Later",
    ),
    (
        "no: Authorization: Bearer abc/def+g=, api_key=\"x y\"; user-agent",
        "no: Authorization: Bearer [left out], api_key=\"[left out]\"; user-agent",
    ),
    (
        r#"HTTP 401 {"account":{"name":"Jo"},"code":7,"message":"to me@example.org"} then"#,
        r#"HTTP 401 {"code":7,"message":"to [left out]"} then"#,
    ),
    ("unexpected token: ghp_a1B2", "unexpected token: [left out]"),
    (
        "GET /a?token=abc&b=1 of {a",
        "GET /a?token=[left out]&b=1 of {a",
    ),
    (
        "{ it } can't read @scope/name",
        "{ it } can't read @scope/name",
    ),
];

#[test]
fn no_diagnostic_names_the_account() {
    let said = |event: &Event| serde_json::to_value(event).unwrap();
    for (from, shown) in PRIVATE {
        // The fake CLI prints events, so these pass what every adapter's pass.
        let mut run = Run::new(HarnessKind::Fake, SessionMode::Fresh, false, "");
        run.input(message("a", true));
        run.events.clear();
        let mut through = |event: Value| {
            run.feed(event);
            said(&run.events.pop().unwrap())
        };
        let started = json!({ "type": "execution.started", "message_ids": ["a"] });
        assert_eq!(through(started.clone()), started);
        // A person must see what they are asked to allow.
        let input = json!({ "account": from, "command": from });
        let asks = |detail: Value| json!({ "type": "permission.opened", "id": "p", "tool": from, "detail": detail });
        let asked = asks(json!({ "input": input, "accountEmail": from }));
        assert_eq!(through(asked), asks(json!({ "input": input })));
        let stream = json!({ "type": "stream", "text": from });
        assert_eq!(through(stream.clone()), stream);
        let error = |reason: &str, detail: &str| json!({ "type": "execution.error", "reason": reason, "detail": detail, "text": from });
        let told = through(error(from, from));
        assert_eq!(
            (&told["reason"], &told["detail"]),
            (&json!(shown), &json!(shown))
        );

        let failed =
            |reason: &str| json!({ "type": "message.failed", "id": "b", "reason": reason });
        run.input(message("b", true));
        run.feed(failed(from));
        assert_eq!(said(run.events.last().unwrap()), failed(shown));
        let step = run.engine.exited(None, None, 0, Some(from.into()));
        assert_eq!(said(step.events.last().unwrap())["error"], shown);
        let unknown = Event::unknown("it", &json!({ "said": [from], "org_id": from }));
        let preview = json!({ "said": [shown] }).to_string();
        assert_eq!(said(&unknown)["raw_preview"], preview);
    }
}
