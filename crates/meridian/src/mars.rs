//! Mars launch-bundle reader and subprocess wrapper built on `mars_schema::launch_bundle::read`.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::image::Image;
use crate::transport::Home;
use mars_schema::agent::{self, AgentMode};
pub use mars_schema::launch_bundle::LaunchBundle;
use mars_schema::launch_bundle::LaunchBundleError;
use mars_schema::ordered::OrderedValue;
use meridian_engine::LaunchMode;

/// Those of the harnesses that Mars routes to that this holds for. It takes no other name, and we have some that it doesn't know.
pub fn harnesses_that(is_so: impl Fn(&str) -> bool) -> Vec<String> {
    let all = mars_schema::harness::ALL.iter().map(|it| it.as_str());
    let found = all.filter(|it| is_so(it));
    found.map(str::to_owned).collect()
}

/// Mars couldn't write a file, or knows no such agent. Its JSON says which.
const EXIT_REFUSED: i32 = 3;

/// Why there is no launch bundle.
#[derive(Debug)]
pub enum MarsError {
    NotInstalled,
    /// It isn't one, or of a version that this build can't read.
    Bundle(LaunchBundleError),
    /// `EXIT_REFUSED`, with what Mars says of it.
    Refused(String),
    CommandFailed {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    Io(io::Error),
}

impl fmt::Display for MarsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(
                f,
                "mars is not installed: it is neither beside this program nor on the PATH"
            ),
            Self::Bundle(err) => write!(f, "{err}"),
            Self::Refused(message) => {
                let message = message.trim();
                write!(
                    f,
                    "mars failed: {}",
                    message.strip_prefix("error: ").unwrap_or(message)
                )
            }
            Self::CommandFailed {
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
                    write!(f, "mars build launch-bundle failed with exit code {status}")
                } else {
                    write!(
                        f,
                        "mars build launch-bundle failed with exit code {status}: {detail}"
                    )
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

/// Arguments of `mars build launch-bundle`.
#[derive(Debug, Clone, Default)]
pub struct LaunchBundleArgs {
    pub agent: Option<String>,
    /// It adds those that these bring along.
    pub skills: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// For what neither the agent nor its model says one.
    pub config_effort: Option<String>,
    pub harness: Option<String>,
    pub excluded_harnesses: Vec<String>,
    pub inherited: Inherited,
}

/// What was chosen for the thread that this one starts `--from`. Mars leaves out what can't run, and says so.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inherited {
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// They go before what the agent's profile says.
    pub outranks_profile: bool,
}

impl LaunchBundleArgs {
    fn to_cli_args(&self, project_root: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "--root".into(),
            project_root.into(),
            "build".into(),
            "launch-bundle".into(),
        ];
        let agent = self.agent.iter().map(|it| ("--agent", it));
        let skills = self.skills.iter().map(|it| ("--skill", it));
        let model = self.model.iter().map(|it| ("--model", it));
        let effort = self.effort.iter().map(|it| ("--effort", it));
        let config = self.config_effort.iter();
        let effort = effort.chain(config.map(|it| ("--config-effort", it)));
        let harness = self.harness.iter().map(|it| ("--harness", it));
        let excluded = self.excluded_harnesses.iter();
        let excluded = excluded.map(|it| ("--exclude-harness", it));
        let Inherited {
            harness: from_harness,
            model: from_model,
            effort: from_effort,
            outranks_profile,
        } = &self.inherited;
        let from_harness = from_harness.iter().map(|it| ("--inherited-harness", it));
        let from_model = from_model.iter().map(|it| ("--inherited-model", it));
        let from_effort = from_effort.iter().map(|it| ("--inherited-effort", it));
        let from = from_harness.chain(from_model).chain(from_effort);
        let mut from = from.peekable();
        if from.peek().is_some() {
            let rank = match outranks_profile {
                true => "above-profile",
                false => "below-profile",
            };
            args.extend(["--inherited-rank".into(), rank.into()]);
        }
        let own = agent
            .chain(skills)
            .chain(model)
            .chain(effort)
            .chain(harness)
            .chain(excluded);
        for (option, value) in own.chain(from) {
            args.extend([option.into(), value.into()]);
        }
        args
    }
}

/// The one that comes with this `meridian`, by lying beside it, else whichever a `PATH` has. So a person who has only this build in
/// their shell has Mars too, and the daemon and the shell run the same one.
pub fn beside(meridian: &Path) -> PathBuf {
    let name = if cfg!(windows) { "mars.exe" } else { "mars" };
    let real = meridian.canonicalize();
    let meridians = [Some(meridian), real.as_deref().ok()];
    let all = meridians.into_iter().flatten();
    let mut all = all.filter_map(|it| Some(it.parent()?.join(name)));
    all.find(|it| it.is_file()).unwrap_or_else(|| "mars".into())
}

/// Mars for whoever runs this program, still without arguments.
pub fn for_caller() -> Command {
    // It makes nothing on disk: this may be all that is ever run of Meridian's.
    let home = Home::environment_root().and_then(|root| Home::find(&root));
    let own = home.and_then(|home| Ok(Image::own(&home)?.path));
    let own = own.or_else(|_| std::env::current_exe());
    let mut mars = Command::new(own.map_or_else(|_| "mars".into(), |it| beside(&it)));
    // Else Mars writes files for a project without Meridian, and hooks that go around it.
    if std::env::var_os("MERIDIAN_MANAGED").is_none() {
        mars.env("MERIDIAN_MANAGED", "1");
    }
    mars
}

/// Run `mars build launch-bundle` using `caller_env` (never the daemon's own environment)
/// and parse the returned bundle strictly with `mars_schema::launch_bundle::read`.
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
        Some(0) => mars_schema::launch_bundle::read(&stdout).map_err(MarsError::Bundle),
        Some(EXIT_REFUSED) => Err(MarsError::Refused(refusal(&stdout, &stderr))),
        code => Err(MarsError::CommandFailed {
            code,
            stdout: stdout.into_owned(),
            stderr: stderr.into_owned(),
        }),
    }
}

/// What of a profile only Meridian goes by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForMeridian {
    pub may_spawn: bool,
    /// The project's standing orders and the work item are for it.
    pub has_standing_context: bool,
}

/// Whether an agent by this bundle may start spawns goes by the rule of Python Meridian's `resolve_spawn_access`. `subagents` in
/// the bundle are the profile's and its skills', with what `mars.toml` says of them. The rest is in the profile's file alone, and
/// one that can't be read gives no right.
pub fn for_meridian(bundle: &LaunchBundle, mode: LaunchMode) -> ForMeridian {
    let mut is_primary = mode == LaunchMode::NativeTui;
    let mut has_standing_context = true;
    let says = |may_spawn, has_standing_context| ForMeridian {
        may_spawn,
        has_standing_context,
    };
    if bundle.agent.is_some() {
        let file = bundle.agent_source_path.as_ref();
        let text = file.and_then(|it| crate::files::read(it).ok());
        let Some(profile) = text.and_then(|it| agent::read(&it).into_fields().ok()) else {
            return says(false, true);
        };
        has_standing_context = profile.standing_context;
        let own = profile.harness_overrides.entries.get("meridian-cli");
        let says_of_spawns = match own.and_then(|it| it.get("capabilities")) {
            Some(OrderedValue::Object(all)) => all.get("spawn"),
            _ => None,
        };
        if let Some(OrderedValue::Bool(may_spawn)) = says_of_spawns {
            return says(*may_spawn, has_standing_context);
        }
        is_primary = profile
            .mode
            .map_or(is_primary, |it| it == AgentMode::Primary);
    }
    says(
        is_primary || !bundle.subagents.is_empty(),
        has_standing_context,
    )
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

/// The first error in what it printed, else whatever it said.
pub fn refusal(stdout: &str, stderr: &str) -> String {
    let printed: serde_json::Value = serde_json::from_str(stdout).unwrap_or_default();
    let diagnostics = printed["diagnostics"].as_array();
    let said = |it: &serde_json::Value| it["message"].as_str().map(str::to_owned);
    let is_error = |it: &&serde_json::Value| {
        let level = it.get("severity").or(it.get("level"));
        let level = level.and_then(serde_json::Value::as_str);
        level.is_some_and(|level| level.eq_ignore_ascii_case("error"))
    };
    let mut errors = diagnostics.into_iter().flatten().filter(is_error);
    let mut all = diagnostics.into_iter().flatten();
    let text = |text: &str| (!text.trim().is_empty()).then(|| text.trim().to_owned());
    let plain = || text(stdout).filter(|_| printed.is_null());
    errors
        .find_map(said)
        .or_else(|| all.find_map(said))
        .or_else(|| printed["error"].as_str().map(str::to_owned))
        .or_else(|| said(&printed))
        .or_else(|| text(stderr))
        .or_else(plain)
        .unwrap_or_else(|| "it gave no reason".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mars_schema::launch_bundle::{LAUNCH_BUNDLE_VERSION, read};

    fn valid_bundle_json() -> String {
        serde_json::json!({
            "version": LAUNCH_BUNDLE_VERSION,
            "root": { "kind": "project", "path": "/tmp/project" },
            "agent": "coder",
            "subagents": ["reviewer"],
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
    fn parses_valid_bundle() {
        let bundle = read(&valid_bundle_json()).expect("valid bundle");
        assert_eq!(bundle.version, LAUNCH_BUNDLE_VERSION);
        assert_eq!(bundle.subagents, vec!["reviewer"]);
        assert_eq!(bundle.append_instructions.len(), 3);
        assert_eq!(bundle.tools.allowed, vec!["Read", "Edit"]);
        assert_eq!(bundle.skills.loaded.len(), 1);
        assert_eq!(bundle.diagnostics.len(), 1);
    }

    #[test]
    fn rejects_wrong_or_missing_bundle_version() {
        for version in [LAUNCH_BUNDLE_VERSION - 1, 99] {
            let mut value: serde_json::Value = serde_json::from_str(&valid_bundle_json()).unwrap();
            value["version"] = serde_json::json!(version);
            let err = read(&value.to_string()).unwrap_err();
            assert!(
                matches!(
                    err,
                    LaunchBundleError::UnsupportedVersion { found, supported }
                        if found == version && supported == LAUNCH_BUNDLE_VERSION
                ),
                "unexpected error for version {version}: {err:?}"
            );
        }

        let mut missing: serde_json::Value = serde_json::from_str(&valid_bundle_json()).unwrap();
        missing.as_object_mut().unwrap().remove("version");
        assert!(matches!(
            read(&missing.to_string()).unwrap_err(),
            LaunchBundleError::MissingVersion
        ));

        let mut non_numeric: serde_json::Value =
            serde_json::from_str(&valid_bundle_json()).unwrap();
        non_numeric["version"] = serde_json::json!(LAUNCH_BUNDLE_VERSION.to_string());
        assert!(matches!(
            read(&non_numeric.to_string()).unwrap_err(),
            LaunchBundleError::InvalidVersion { .. }
        ));
    }

    #[test]
    fn who_may_start_spawns() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("coder.md");
        let gives = |profile: Option<&str>, subagents: &[&str], is_chat| {
            let mut bundle = read(&valid_bundle_json()).unwrap();
            bundle.subagents = subagents.iter().copied().map(str::to_owned).collect();
            match profile {
                Some(text) => std::fs::write(&file, format!("---\n{text}\n---\n")).unwrap(),
                None => bundle.agent = None,
            }
            bundle.agent_source_path = profile.map(|_| file.clone());
            let mode = match is_chat {
                true => LaunchMode::NativeTui,
                false => LaunchMode::Contained,
            };
            for_meridian(&bundle, mode).may_spawn
        };
        let says = |spawn: &str| {
            format!("harness-overrides: {{meridian-cli: {{capabilities: {{spawn: {spawn}}}}}}}")
        };
        let (yes, no) = (&says("true"), &says("false"));
        for (profile, subagents, [spawn, chat]) in [
            (Some(""), &[][..], [false, true]),
            (Some(""), &["helper"], [true, true]),
            (Some("mode: primary"), &[], [true, true]),
            (Some("mode: subagent"), &[], [false, false]),
            (Some("mode: subagent"), &["helper"], [true, true]),
            (Some(yes), &[], [true, true]),
            (Some(no), &["helper"], [false, false]),
            (Some(&format!("mode: primary\n{no}")), &[], [false, false]),
            // It can't be read.
            (Some("mode: ["), &["helper"], [false, false]),
            (None, &[], [false, true]),
            (None, &["helper"], [true, true]),
        ] {
            let found = [false, true].map(|it| gives(profile, subagents, it));
            assert_eq!(found, [spawn, chat], "{profile:?} {subagents:?}");
        }
        let mut gone = read(&valid_bundle_json()).unwrap();
        gone.agent_source_path = Some(directory.path().join("gone.md"));
        assert!(!for_meridian(&gone, LaunchMode::NativeTui).may_spawn);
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
    fn a_refusal_says_the_first_error_or_whatever_was_printed() {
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

        assert_eq!(
            refusal(&json, ""),
            "failed to write .claude/agents/coder.md: permission denied"
        );
        assert_eq!(
            refusal("", "read-only filesystem\n"),
            "read-only filesystem"
        );
    }

    #[test]
    fn missing_mars_binary_returns_not_installed() {
        let missing = Path::new("/nonexistent/meridian-test-mars-binary");
        let root = Path::new(".");
        let args = LaunchBundleArgs {
            agent: Some("coder".to_owned()),
            skills: Vec::new(),
            model: None,
            effort: None,
            config_effort: None,
            harness: None,
            excluded_harnesses: Vec::new(),
            inherited: Inherited::default(),
        };
        let err = run_launch_bundle(missing, root, &args, &[]).unwrap_err();
        assert!(matches!(err, MarsError::NotInstalled));
    }

    #[test]
    fn launch_bundle_cli_args_encode_expected_flags() {
        let args = LaunchBundleArgs {
            agent: Some("coder".to_owned()),
            skills: ["testing", "git"].map(str::to_owned).to_vec(),
            model: Some("sonnet".to_owned()),
            effort: None,
            config_effort: None,
            harness: Some("claude".to_owned()),
            excluded_harnesses: vec!["codex".to_owned()],
            inherited: Inherited::default(),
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
                "--skill",
                "testing",
                "--skill",
                "git",
                "--model",
                "sonnet",
                "--harness",
                "claude",
                "--exclude-harness",
                "codex",
            ]
        );
    }
}
