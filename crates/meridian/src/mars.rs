//! Mars launch-bundle reader and subprocess wrapper built on `mars_schema::launch_bundle::read`.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub use mars_schema::append_instructions::AppendInstructionPiece;
pub use mars_schema::launch_bundle::{
    ExecutionNetworkPolicy, ExecutionPolicy, LAUNCH_BUNDLE_VERSION, LaunchBundle,
    LaunchBundleError, Notice, PromptSurface, Routing, Skills, SupplementalDoc, ToolsSpec,
};

/// The harnesses that Mars routes to. It takes no other name.
const HARNESSES: [&str; 5] = ["claude", "codex", "pi", "opencode", "agy"];

/// Those of Mars's that this holds for.
pub fn harnesses_that(is_so: impl Fn(&str) -> bool) -> Vec<String> {
    let found = HARNESSES.into_iter().filter(|it| is_so(it));
    found.map(str::to_owned).collect()
}

/// Exit code `mars sync` and syncing commands return when a file cannot be written (`#670`).
pub const EXIT_WRITE_FAILED: i32 = 3;

/// Errors produced when parsing a launch bundle or invoking `mars`.
#[derive(Debug)]
pub enum MarsError {
    /// The `mars` binary was not found on disk or `PATH`.
    NotInstalled,
    /// `mars_schema::launch_bundle::read` rejected the JSON or its wire version.
    Bundle(LaunchBundleError),
    /// `mars` exited with status `3` (`ok: false`) because a file could not be written (`#670`).
    WriteFailed {
        message: String,
        diagnostics: Vec<serde_json::Value>,
    },
    /// `mars` exited with a non-zero status other than `3`.
    CommandFailed {
        command: String,
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    /// Spawning `mars` failed for a reason other than `NotFound`.
    Io(io::Error),
}

impl fmt::Display for MarsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(f, "mars is not installed"),
            Self::Bundle(err) => write!(f, "{err}"),
            // Mars also exits so when it knows no such agent.
            Self::WriteFailed { message, .. } => {
                let message = message.trim();
                write!(
                    f,
                    "mars failed: {}",
                    message.strip_prefix("error: ").unwrap_or(message)
                )
            }
            Self::CommandFailed {
                command,
                code,
                stderr,
                stdout,
            } => {
                let status = code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_owned());
                let detail = if !stderr.trim().is_empty() {
                    stderr.trim()
                } else {
                    stdout.trim()
                };
                if detail.is_empty() {
                    write!(f, "mars {command} failed with exit code {status}")
                } else {
                    write!(f, "mars {command} failed with exit code {status}: {detail}")
                }
            }
            Self::Io(err) => write!(f, "mars subprocess error: {err}"),
        }
    }
}

impl std::error::Error for MarsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bundle(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<LaunchBundleError> for MarsError {
    fn from(err: LaunchBundleError) -> Self {
        Self::Bundle(err)
    }
}

/// Strictly parse a v4 `LaunchBundle` via `mars_schema::launch_bundle::read`.
pub fn parse_launch_bundle(json: &str) -> Result<LaunchBundle, MarsError> {
    mars_schema::launch_bundle::read(json).map_err(MarsError::Bundle)
}

/// Flattened, launch-ready view derived directly from a verified v4 [`LaunchBundle`].
#[derive(Debug, Clone)]
pub struct ResolvedLaunchBundle {
    pub system_prompt: String,
    /// Provider-prefix-stripped canonical model ID (`routing.model`, `#666`).
    pub canonical_model: String,
    /// Verbatim model slug to pass to the harness CLI (`routing.harness_model`, `#666`).
    pub harness_model: String,
    pub harness: String,
    pub effort: Option<String>,
    pub approval: Option<String>,
    pub sandbox: Option<String>,
    pub autocompact: Option<u32>,
    pub autocompact_pct: Option<u8>,
    pub network: ExecutionNetworkPolicy,
    pub warnings: Vec<String>,
    pub diagnostics: Vec<Notice>,
    pub bundle: LaunchBundle,
}

impl ResolvedLaunchBundle {
    /// Extract launch fields and compose `system_prompt` from `bundle`.
    ///
    /// `append_instructions` are always appended in their exact wire order.
    /// `prompt_surface.supplemental_documents` are appended only when
    /// `skill_delivery == "inline"`.
    pub fn from_bundle(bundle: LaunchBundle, skill_delivery: &str) -> Self {
        let system_prompt = compose_system_prompt(&bundle, skill_delivery);
        let canonical_model = bundle.routing.model.clone();
        let harness_model = bundle.routing.harness_model.clone();
        let harness = bundle.routing.harness.clone();
        let effort = bundle.execution_policy.effort.clone();
        let approval = bundle.execution_policy.approval.clone();
        let sandbox = bundle.execution_policy.sandbox.clone();
        let autocompact = bundle.execution_policy.autocompact;
        let autocompact_pct = bundle.execution_policy.autocompact_pct;
        let network = bundle.execution_policy.network.clone();
        let warnings = bundle.warnings.clone();
        let diagnostics = bundle.diagnostics.clone();

        Self {
            system_prompt,
            canonical_model,
            harness_model,
            harness,
            effort,
            approval,
            sandbox,
            autocompact,
            autocompact_pct,
            network,
            warnings,
            diagnostics,
            bundle,
        }
    }
}

fn compose_system_prompt(bundle: &LaunchBundle, skill_delivery: &str) -> String {
    let mut sections = Vec::new();

    let base = bundle.prompt_surface.system_instruction.trim();
    if !base.is_empty() {
        sections.push(base.to_owned());
    }

    if let Some(appended) = mars_schema::append_instructions::joined(&bundle.append_instructions) {
        let trimmed = appended.trim();
        if !trimmed.is_empty() {
            sections.push(trimmed.to_owned());
        }
    }

    if skill_delivery == "inline" {
        for doc in &bundle.prompt_surface.supplemental_documents {
            let content = doc.content.trim();
            if content.is_empty() {
                continue;
            }
            let name = doc.name.trim();
            if name.is_empty() || content.starts_with('#') {
                sections.push(content.to_owned());
            } else {
                sections.push(format!("## {name}\n\n{content}"));
            }
        }
    }

    sections.join("\n\n")
}

/// Strip a leading provider prefix (`anthropic/claude-sonnet-4-6` -> `claude-sonnet-4-6`)
/// for model-change comparisons across Mars `#666`.
pub fn normalize_model_for_comparison(model: &str) -> &str {
    let trimmed = model.trim();
    match trimmed.split_once('/') {
        Some((provider, rest)) if !provider.is_empty() && !rest.is_empty() => rest,
        _ => trimmed,
    }
}

/// Return `true` when `recorded` and `requested` refer to the same model after
/// normalizing provider-prefixed aliases (`#666`).
pub fn models_equivalent(recorded: &str, requested: &str) -> bool {
    normalize_model_for_comparison(recorded)
        .eq_ignore_ascii_case(normalize_model_for_comparison(requested))
}

/// Arguments forwarded to `mars build launch-bundle`.
#[derive(Debug, Clone, Default)]
pub struct LaunchBundleArgs {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub literal_model: bool,
    pub harness: Option<String>,
    pub excluded_harnesses: Vec<String>,
    pub effort: Option<String>,
    pub config_effort: Option<String>,
    pub approval: Option<String>,
    pub sandbox: Option<String>,
    pub network: Option<String>,
    pub network_allow: Vec<String>,
    pub network_deny: Vec<String>,
    pub extra_skills: Vec<String>,
    pub spawner_model: Option<String>,
    pub provided_root: Option<PathBuf>,
    pub exclude_provided: Vec<String>,
    pub refresh_models: bool,
    pub no_refresh_models: bool,
    pub agent_tool_rules: Option<PathBuf>,
}

impl LaunchBundleArgs {
    fn to_cli_args(&self, project_root: &Path) -> Vec<OsString> {
        let mut argv: Vec<OsString> = vec![
            "--root".into(),
            project_root.as_os_str().to_owned(),
            "build".into(),
            "launch-bundle".into(),
        ];

        let push_opt = |argv: &mut Vec<OsString>, flag: &str, value: &Option<String>| {
            if let Some(value) = value {
                argv.push(flag.into());
                argv.push(value.into());
            }
        };

        push_opt(&mut argv, "--agent", &self.agent);
        push_opt(&mut argv, "--model", &self.model);
        if self.literal_model && self.model.is_some() {
            argv.push("--literal-model".into());
        }
        push_opt(&mut argv, "--harness", &self.harness);
        for excluded in &self.excluded_harnesses {
            argv.push("--exclude-harness".into());
            argv.push(excluded.into());
        }
        push_opt(&mut argv, "--effort", &self.effort);
        push_opt(&mut argv, "--config-effort", &self.config_effort);
        push_opt(&mut argv, "--approval", &self.approval);
        push_opt(&mut argv, "--sandbox", &self.sandbox);
        push_opt(&mut argv, "--network", &self.network);
        for host in &self.network_allow {
            argv.push("--network-allow".into());
            argv.push(host.into());
        }
        for host in &self.network_deny {
            argv.push("--network-deny".into());
            argv.push(host.into());
        }
        for skill in &self.extra_skills {
            argv.push("--skill".into());
            argv.push(skill.into());
        }
        push_opt(&mut argv, "--spawner-model", &self.spawner_model);
        if let Some(root) = &self.provided_root {
            argv.push("--provided-root".into());
            argv.push(root.as_os_str().to_owned());
            for name in &self.exclude_provided {
                argv.push("--exclude-provided".into());
                argv.push(name.into());
            }
        }
        if let Some(path) = &self.agent_tool_rules {
            argv.push("--agent-tool-rules".into());
            argv.push(path.as_os_str().to_owned());
        }
        if self.refresh_models {
            argv.push("--refresh-models".into());
        } else if self.no_refresh_models {
            argv.push("--no-refresh-models".into());
        }

        argv
    }
}

/// Outcome of a `mars sync --json` invocation.
#[derive(Debug, Clone)]
pub struct MarsSyncOutcome {
    pub ok: bool,
    pub dry_run: bool,
    pub has_changes: bool,
    pub diagnostics: Vec<serde_json::Value>,
    pub raw: Option<serde_json::Value>,
}

/// Run `mars build launch-bundle` using `caller_env` (never the daemon's own environment)
/// and parse the returned v4 bundle strictly with `mars_schema::launch_bundle::read`.
pub fn run_launch_bundle(
    mars_program: &Path,
    project_root: &Path,
    args: &LaunchBundleArgs,
    caller_env: &[(String, String)],
) -> Result<LaunchBundle, MarsError> {
    let argv = args.to_cli_args(project_root);
    let output = run_mars_command(mars_program, &argv, project_root, caller_env)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    match output.status.code() {
        Some(0) => parse_launch_bundle(&stdout),
        Some(EXIT_WRITE_FAILED) => Err(parse_exit_3_output(&stdout, &stderr)),
        code => Err(MarsError::CommandFailed {
            command: "build launch-bundle".to_owned(),
            code,
            stdout: stdout.into_owned(),
            stderr: stderr.into_owned(),
        }),
    }
}

/// Run `mars sync --json` using `caller_env` (never the daemon's own environment).
/// Exit code `3` (`#670`) is returned as [`MarsError::WriteFailed`] with parsed diagnostics.
pub fn run_mars_sync(
    mars_program: &Path,
    project_root: &Path,
    dry_run: bool,
    caller_env: &[(String, String)],
) -> Result<MarsSyncOutcome, MarsError> {
    let mut argv: Vec<OsString> = vec![
        "--root".into(),
        project_root.as_os_str().to_owned(),
        "--json".into(),
        "sync".into(),
    ];
    if dry_run {
        argv.push("--dry-run".into());
    }

    let output = run_mars_command(mars_program, &argv, project_root, caller_env)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    match output.status.code() {
        Some(0) => Ok(parse_sync_outcome(&stdout, dry_run)),
        Some(EXIT_WRITE_FAILED) => Err(parse_exit_3_output(&stdout, &stderr)),
        code => Err(MarsError::CommandFailed {
            command: "sync".to_owned(),
            code,
            stdout: stdout.into_owned(),
            stderr: stderr.into_owned(),
        }),
    }
}

fn run_mars_command(
    mars_program: &Path,
    argv: &[OsString],
    project_root: &Path,
    caller_env: &[(String, String)],
) -> Result<Output, MarsError> {
    Command::new(mars_program)
        .args(argv)
        .current_dir(project_root)
        .env_clear()
        .envs(caller_env.iter().map(|(k, v)| (k, v)))
        .output()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                MarsError::NotInstalled
            } else {
                MarsError::Io(err)
            }
        })
}

fn parse_sync_outcome(stdout: &str, dry_run: bool) -> MarsSyncOutcome {
    let raw = serde_json::from_str::<serde_json::Value>(stdout).ok();
    let ok = raw
        .as_ref()
        .and_then(|v| v.get("ok"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let has_changes = raw
        .as_ref()
        .and_then(|v| v.get("has_changes"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let diagnostics = raw
        .as_ref()
        .and_then(|v| v.get("diagnostics"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();

    MarsSyncOutcome {
        ok,
        dry_run,
        has_changes,
        diagnostics,
        raw,
    }
}

/// Interpret exit code `3` output (`#670`: `ok: false` when a file cannot be written).
fn parse_exit_3_output(stdout: &str, stderr: &str) -> MarsError {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout) {
        let diagnostics = value
            .get("diagnostics")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();

        let message = diagnostics
            .iter()
            .find_map(|diag| {
                let is_error = diag
                    .get("severity")
                    .or_else(|| diag.get("level"))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|level| level.eq_ignore_ascii_case("error"));
                is_error
                    .then(|| diag.get("message").and_then(serde_json::Value::as_str))
                    .flatten()
            })
            .or_else(|| {
                diagnostics
                    .iter()
                    .find_map(|diag| diag.get("message").and_then(serde_json::Value::as_str))
            })
            .or_else(|| value.get("error").and_then(serde_json::Value::as_str))
            .or_else(|| value.get("message").and_then(serde_json::Value::as_str))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if !stderr.trim().is_empty() {
                    stderr.trim().to_owned()
                } else {
                    "one or more files could not be written".to_owned()
                }
            });

        return MarsError::WriteFailed {
            message,
            diagnostics,
        };
    }

    let message = if !stderr.trim().is_empty() {
        stderr.trim().to_owned()
    } else if !stdout.trim().is_empty() {
        stdout.trim().to_owned()
    } else {
        "one or more files could not be written".to_owned()
    };

    MarsError::WriteFailed {
        message,
        diagnostics: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_v4_bundle_json() -> String {
        serde_json::json!({
            "version": LAUNCH_BUNDLE_VERSION,
            "root": { "kind": "project", "path": "/tmp/project" },
            "agent": "coder",
            "append_instructions": [
                {
                    "source": "settings",
                    "text": "First appended instruction."
                },
                {
                    "source": "alias",
                    "name": "fast",
                    "file": "mars.lock",
                    "text": "Second appended instruction."
                },
                {
                    "source": "overlay",
                    "name": "coder",
                    "text": "Third appended instruction."
                }
            ],
            "routing": {
                "model": "claude-sonnet-4-6",
                "model_token": "sonnet",
                "provider_constraint": "anthropic",
                "harness": "claude",
                "selection_kind": "alias",
                "match_evidence": "exact",
                "harness_model": "anthropic/claude-sonnet-4-6",
                "harness_model_source": "alias",
                "harness_model_confidence": "exact",
                "candidate_slugs": ["anthropic/claude-sonnet-4-6"],
                "catalog_row": null,
                "route_trace": {
                    "version": 3,
                    "scope": {
                        "mode": "unrestricted",
                        "enabled_harnesses": ["claude"],
                        "target_source": {
                            "field": "none",
                            "origin": "unset",
                            "path": null
                        },
                        "excluded_harnesses": []
                    },
                    "model_attempts": [],
                    "selected": null,
                    "outcome": "selected"
                }
            },
            "execution_policy": {
                "effort": "high",
                "approval": "default",
                "sandbox": "workspace-write",
                "network": {
                    "mode": "allowlist",
                    "allow": ["api.example.com"],
                    "deny": []
                },
                "autocompact": 120000,
                "autocompact_pct": 80,
                "timeout": 600
            },
            "prompt_surface": {
                "system_instruction": "Base system prompt.",
                "supplemental_documents": [
                    {
                        "kind": "skill",
                        "name": "testing",
                        "content": "Always run targeted tests first.",
                        "skill_type": "reference"
                    },
                    {
                        "kind": "skill",
                        "name": "git",
                        "content": "# Git Rules\n\nKeep commits small.",
                        "skill_type": "reference"
                    }
                ]
            },
            "scaffold_slots": {
                "completion_contract": "###SLOT###",
                "context_prompt": "###SLOT###",
                "user_prompt_file": "###SLOT###",
                "context_files": "###SLOT###",
                "prior_session_context": "###SLOT###",
                "spawn_metadata": "###SLOT###"
            },
            "tools": {
                "rules": [],
                "set_aside": [],
                "capability_natives": {},
                "allowed": ["Read", "Edit"],
                "disallowed": [],
                "mcp": []
            },
            "skills": {
                "loaded": [
                    {
                        "name": "testing",
                        "skill_type": "reference",
                        "source_path": "/tmp/project/.mars/skills/testing/SKILL.md",
                        "body": "Always run targeted tests first."
                    }
                ],
                "available": [],
                "missing": []
            },
            "provenance": { "agent": "project" },
            "warnings": ["example warning"],
            "diagnostics": [
                {
                    "level": "warning",
                    "code": "config.legacy",
                    "message": "legacy setting ignored"
                }
            ]
        })
        .to_string()
    }

    #[test]
    fn parses_valid_v4_bundle_and_composes_prompt_in_order() {
        let bundle = parse_launch_bundle(&valid_v4_bundle_json()).expect("valid v4 bundle");
        assert_eq!(bundle.version, LAUNCH_BUNDLE_VERSION);
        assert_eq!(bundle.append_instructions.len(), 3);
        assert_eq!(bundle.tools.allowed, vec!["Read", "Edit"]);
        assert_eq!(bundle.skills.loaded.len(), 1);
        assert_eq!(bundle.diagnostics.len(), 1);

        let inline = ResolvedLaunchBundle::from_bundle(bundle.clone(), "inline");
        assert_eq!(inline.canonical_model, "claude-sonnet-4-6");
        assert_eq!(inline.harness_model, "anthropic/claude-sonnet-4-6");
        assert_eq!(inline.harness, "claude");
        assert_eq!(inline.effort.as_deref(), Some("high"));
        assert_eq!(inline.approval.as_deref(), Some("default"));
        assert_eq!(inline.sandbox.as_deref(), Some("workspace-write"));
        assert_eq!(inline.autocompact, Some(120000));
        assert_eq!(inline.autocompact_pct, Some(80));
        assert_eq!(inline.warnings, vec!["example warning"]);
        assert_eq!(inline.diagnostics[0].code, "config.legacy");
        assert_eq!(
            inline.system_prompt,
            "Base system prompt.\n\n\
             First appended instruction.\n\n\
             Second appended instruction.\n\n\
             Third appended instruction.\n\n\
             ## testing\n\nAlways run targeted tests first.\n\n\
             # Git Rules\n\nKeep commits small."
        );

        let non_inline = ResolvedLaunchBundle::from_bundle(bundle, "file");
        assert_eq!(
            non_inline.system_prompt,
            "Base system prompt.\n\n\
             First appended instruction.\n\n\
             Second appended instruction.\n\n\
             Third appended instruction."
        );
    }

    #[test]
    fn rejects_wrong_or_missing_bundle_version() {
        for version in [3_u32, 99_u32] {
            let mut value: serde_json::Value =
                serde_json::from_str(&valid_v4_bundle_json()).unwrap();
            value["version"] = serde_json::json!(version);
            let err = parse_launch_bundle(&value.to_string()).unwrap_err();
            assert!(
                matches!(
                    err,
                    MarsError::Bundle(LaunchBundleError::UnsupportedVersion { found, supported })
                        if found == version && supported == LAUNCH_BUNDLE_VERSION
                ),
                "unexpected error for version {version}: {err:?}"
            );
        }

        let mut missing: serde_json::Value = serde_json::from_str(&valid_v4_bundle_json()).unwrap();
        missing.as_object_mut().unwrap().remove("version");
        assert!(matches!(
            parse_launch_bundle(&missing.to_string()).unwrap_err(),
            MarsError::Bundle(LaunchBundleError::MissingVersion)
        ));

        let mut non_numeric: serde_json::Value =
            serde_json::from_str(&valid_v4_bundle_json()).unwrap();
        non_numeric["version"] = serde_json::json!("4");
        assert!(matches!(
            parse_launch_bundle(&non_numeric.to_string()).unwrap_err(),
            MarsError::Bundle(LaunchBundleError::InvalidVersion { .. })
        ));
    }

    #[test]
    fn normalizes_provider_prefixed_aliases() {
        assert_eq!(
            normalize_model_for_comparison("anthropic/claude-sonnet-4-6"),
            "claude-sonnet-4-6"
        );
        assert_eq!(normalize_model_for_comparison("openai/gpt-5.6"), "gpt-5.6");
        assert_eq!(
            normalize_model_for_comparison("  claude-sonnet-4-6  "),
            "claude-sonnet-4-6"
        );
        assert_eq!(normalize_model_for_comparison("anthropic/"), "anthropic/");
        assert_eq!(normalize_model_for_comparison("/gpt-5.6"), "/gpt-5.6");

        assert!(models_equivalent(
            "anthropic/claude-sonnet-4-6",
            "claude-sonnet-4-6"
        ));
        assert!(models_equivalent("openai/gpt-5.6", "gpt-5.6"));
        assert!(models_equivalent("gpt-5.6", "openai/gpt-5.6"));
        assert!(!models_equivalent("claude-sonnet-4-6", "claude-opus-4-6"));
    }

    #[test]
    fn parses_exit_3_write_failed_json_and_fallback() {
        let json = serde_json::json!({
            "ok": false,
            "diagnostics": [
                {
                    "severity": "warning",
                    "code": "sync.skipped",
                    "message": "skipped unchanged file"
                },
                {
                    "severity": "error",
                    "code": "io.write_failed",
                    "message": "failed to write .claude/agents/coder.md: permission denied"
                }
            ]
        })
        .to_string();

        let err = parse_exit_3_output(&json, "");
        match err {
            MarsError::WriteFailed {
                message,
                diagnostics,
            } => {
                assert_eq!(
                    message,
                    "failed to write .claude/agents/coder.md: permission denied"
                );
                assert_eq!(diagnostics.len(), 2);
            }
            other => panic!("expected WriteFailed, got {other:?}"),
        }

        let plain = parse_exit_3_output("", "read-only filesystem\n");
        assert!(matches!(
            plain,
            MarsError::WriteFailed { message, diagnostics }
                if message == "read-only filesystem" && diagnostics.is_empty()
        ));
    }

    #[test]
    fn missing_mars_binary_returns_not_installed() {
        let missing = Path::new("/nonexistent/meridian-test-mars-binary");
        let root = Path::new(".");
        let err = run_launch_bundle(missing, root, &LaunchBundleArgs::default(), &[]).unwrap_err();
        assert!(matches!(err, MarsError::NotInstalled));

        let err = run_mars_sync(missing, root, true, &[]).unwrap_err();
        assert!(matches!(err, MarsError::NotInstalled));
    }

    #[test]
    fn launch_bundle_cli_args_encode_expected_flags() {
        let args = LaunchBundleArgs {
            agent: Some("coder".to_owned()),
            model: Some("sonnet".to_owned()),
            literal_model: true,
            harness: Some("claude".to_owned()),
            excluded_harnesses: vec!["codex".to_owned()],
            effort: Some("high".to_owned()),
            no_refresh_models: true,
            extra_skills: vec!["testing".to_owned()],
            ..LaunchBundleArgs::default()
        };
        let argv: Vec<String> = args
            .to_cli_args(Path::new("/tmp/project"))
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        assert_eq!(
            argv,
            vec![
                "--root",
                "/tmp/project",
                "build",
                "launch-bundle",
                "--agent",
                "coder",
                "--model",
                "sonnet",
                "--literal-model",
                "--harness",
                "claude",
                "--exclude-harness",
                "codex",
                "--effort",
                "high",
                "--skill",
                "testing",
                "--no-refresh-models",
            ]
        );
    }
}
