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
        replace_system_prompt_file: None,
        system_prompt_file: Some("/state/runs/1/system-prompt.md".into()),
        agent: Some("coder".into()),
        permission_mode: PermissionMode::Default,
        permission_prompt_stdio: true,
        include_partial_messages: false,
        tools: Some(vec!["Read".into(), "Write".into()]),
        allowed_tools: Vec::new(),
        disallowed_tools: vec!["WebFetch".into()],
        mcp_config: Some("/state/runs/1/mcp.json".into()),
        strict_mcp_config: false,
        setting_sources: None,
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

#[test]
fn flow_writer_login_launch_isolates_tools_and_preserves_keychain_auth() {
    let recipe = plan_launch(&LaunchRequest {
        cwd: "/work/ws".into(),
        model: None,
        effort: None,
        session: NativeSession::New { id: None },
        replace_system_prompt_file: Some("/run/flow/sessions/thr_1/system-prompt.md".into()),
        system_prompt_file: None,
        agent: None,
        permission_mode: PermissionMode::DontAsk,
        permission_prompt_stdio: false,
        include_partial_messages: true,
        tools: Some(Vec::new()),
        allowed_tools: vec!["mcp__flow__*".into()],
        disallowed_tools: Vec::new(),
        mcp_config: Some("/run/flow/sessions/thr_1/mcp-config.json".into()),
        strict_mcp_config: true,
        setting_sources: Some(String::new()),
        settings_file: None,
        lockdown_dir: None,
        prompt_cache: PromptCache::HarnessDefault,
        autocompact_pct: None,
        account_dir: None,
    });
    let args = argv(&recipe.argv);
    assert_eq!(
        args,
        [
            "claude",
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--system-prompt-file",
            "/run/flow/sessions/thr_1/system-prompt.md",
            "--system-prompt-snapshot",
            "off",
            "--setting-sources",
            "",
            "--mcp-config",
            "/run/flow/sessions/thr_1/mcp-config.json",
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
            "--tools",
            "",
            "--allowedTools",
            "mcp__flow__*",
        ]
    );
    assert!(!args.contains(&"--append-system-prompt-file"));
    assert!(!args.contains(&"--bare"));
    assert!(!args.contains(&"--permission-prompt-tool"));
    assert!(!recipe.env.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(recipe.env_remove, ["CLAUDECODE"]);
}
