use std::ffi::OsString;
use std::path::PathBuf;

use meridian_harness::claude::plan_launch;
use meridian_harness::{Connection, LaunchRequest, NativeSession, PermissionMode, PromptCache};

fn request(session: NativeSession) -> LaunchRequest {
    LaunchRequest {
        cwd: "/work/repo".into(),
        model: Some("claude-haiku-5-5".into()),
        effort: Some("high".into()),
        session,
        system_prompt_file: Some("/state/runs/1/system-prompt.md".into()),
        agent: Some("coder".into()),
        permission_mode: PermissionMode::Default,
        tools: Some(vec!["Read".into(), "Write".into()]),
        disallowed_tools: vec!["WebFetch".into()],
        mcp_config: Some("/state/runs/1/mcp.json".into()),
        lockdown_dir: None,
        settings_file: Some("/state/runs/1/settings.json".into()),
        prompt_cache: PromptCache::FiveMinutes,
        autocompact_pct: Some(80),
        account_dir: Some("/home/u/.claude-work".into()),
    }
}

fn argv(recipe_argv: &[OsString]) -> Vec<&str> {
    recipe_argv.iter().map(|a| a.to_str().unwrap()).collect()
}

#[test]
fn a_new_session_launches_stream_json_with_stdio_asks_and_no_prompt_on_argv() {
    let recipe = plan_launch(&request(NativeSession::New {
        id: Some("0f413d5f-7b72-4556-829b-a282c4b54e2b".into()),
    }));
    let stub = r#"{"coder":{"description":"Meridian agent profile","prompt":"Follow the agent profile in the appended system prompt."}}"#;
    assert_eq!(
        argv(&recipe.argv),
        [
            "claude",
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompt-tool",
            "stdio",
            "--model",
            "claude-haiku-5-5",
            "--effort",
            "high",
            "--agent",
            "coder",
            "--agents",
            stub,
            "--session-id",
            "0f413d5f-7b72-4556-829b-a282c4b54e2b",
            "--append-system-prompt-file",
            "/state/runs/1/system-prompt.md",
            "--mcp-config",
            "/state/runs/1/mcp.json",
            "--permission-mode",
            "default",
            "--tools",
            "Read,Write",
            "--disallowedTools",
            "WebFetch",
            "--settings",
            "/state/runs/1/settings.json",
        ]
    );
    assert_eq!(recipe.cwd, PathBuf::from("/work/repo"));
    assert_eq!(recipe.connection, Connection::Stdio);
    assert_eq!(recipe.cache_ttl_secs, Some(300));
    let env: Vec<(&str, &str)> = recipe
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.to_str().unwrap()))
        .collect();
    assert_eq!(
        env,
        [
            ("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE", "80"),
            ("CLAUDE_CODE_PROMPT_CACHE_TTL", "5m"),
            ("CLAUDE_CONFIG_DIR", "/home/u/.claude-work"),
        ]
    );
    assert_eq!(recipe.env_remove, ["CLAUDECODE"]);
    assert!(recipe.files.is_empty());
}

#[test]
fn a_resume_names_the_native_session_and_a_bare_request_adds_only_the_mode() {
    let mut bare = request(NativeSession::Resume {
        id: "abc".into(),
        fork: true,
    });
    bare.model = None;
    bare.effort = None;
    bare.system_prompt_file = None;
    bare.agent = None;
    bare.permission_mode = PermissionMode::BypassPermissions;
    bare.tools = None;
    bare.disallowed_tools.clear();
    bare.mcp_config = None;
    bare.settings_file = None;
    bare.prompt_cache = PromptCache::HarnessDefault;
    bare.autocompact_pct = None;
    bare.account_dir = None;
    let recipe = plan_launch(&bare);
    assert_eq!(
        argv(&recipe.argv)[9..],
        [
            "--resume",
            "abc",
            "--fork-session",
            "--permission-mode",
            "bypassPermissions"
        ]
    );
    assert!(recipe.env.is_empty());
    assert_eq!(recipe.cache_ttl_secs, None);
}
