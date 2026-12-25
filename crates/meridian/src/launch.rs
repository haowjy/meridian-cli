use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use meridian_harness::{
    FileToWrite, LaunchRequest, NativeSession, PermissionMode, PromptCache, claude,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;
use uuid::Uuid;

use crate::{
    platform::{self, executable_on_path},
    state::{self, Limits, Recipe, Sandbox},
    wire::{self, Create, PythonCaller},
};

pub const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

pub fn filtered(env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.into_iter()
        .filter(|(name, value)| {
            let upper = name.to_ascii_uppercase();
            !upper.starts_with("MERIDIAN_")
                && !upper.starts_with("_MERIDIAN_")
                && !upper.starts_with("DYLD_")
                && !upper.starts_with("LD_")
                && !matches!(upper.as_str(), "BASH_ENV" | "ENV")
                && !name.is_empty()
                && !name.contains(['=', '\0'])
                && !value.contains('\0')
        })
        .collect()
}

pub fn shim(home: &Path, image: &Path) -> Result<PathBuf> {
    let dir = home.join("run/bin");
    fs::create_dir_all(&dir)?;
    let temp = tempfile::tempdir_in(&dir)?;
    let file = temp.path().join("meridian");
    std::os::unix::fs::symlink(image, &file)?;
    fs::rename(file, dir.join("meridian"))?;
    Ok(dir)
}

pub fn child_env(
    mut env: BTreeMap<String, OsString>,
    home: &Path,
    shim: &Path,
    token: String,
) -> Result<BTreeMap<String, OsString>> {
    let path = env
        .get("PATH")
        .map(OsString::as_os_str)
        .unwrap_or(OsStr::new(DEFAULT_PATH));
    let path =
        std::env::join_paths(std::iter::once(shim.to_owned()).chain(std::env::split_paths(path)))?;
    env.insert("PATH".into(), path);
    env.insert(wire::HOME.into(), home.into());
    env.insert(wire::TOKEN.into(), token.into());
    Ok(env)
}

#[derive(Deserialize)]
struct Bundle {
    version: u32,
    agent_body: String,
    routing: Routing,
    skills: Skills,
    tools: Tools,
    execution_policy: Option<ExecutionPolicy>,
}
#[derive(Deserialize)]
struct ExecutionPolicy {
    sandbox: Option<Sandbox>,
}
#[derive(Deserialize)]
struct Routing {
    harness: String,
    harness_model: Option<String>,
}
#[derive(Deserialize)]
struct Skills {
    loaded: Vec<Skill>,
}
#[derive(Deserialize)]
struct Skill {
    name: String,
    body: String,
}
#[derive(Deserialize)]
struct Tools {
    rules: Vec<Rule>,
}
#[derive(Deserialize)]
struct Rule {
    action: String,
    capability: String,
}

struct Project {
    pub id: String,
    pub workspace: PathBuf,
    pub max_depth: u32,
}

#[derive(Default, Deserialize)]
struct Config {
    #[serde(default)]
    project: ProjectConfig,
    #[serde(default)]
    defaults: Defaults,
}
#[derive(Default, Deserialize)]
struct ProjectConfig {
    id: Option<String>,
}
#[derive(Default, Deserialize)]
struct Defaults {
    max_depth: Option<u32>,
}

fn project(cwd: &Path, parent_workspace: Option<&Path>) -> Result<Project> {
    if let Some(root) = parent_workspace {
        ensure!(
            cwd.starts_with(root),
            "working directory is outside the caller's workspace"
        );
    }
    let root = cwd
        .ancestors()
        .take_while(|p| parent_workspace.is_none_or(|workspace| p.starts_with(workspace)))
        .find(|p| p.join("meridian.toml").is_file() || p.join(".git").exists())
        .unwrap_or(parent_workspace.unwrap_or(cwd));
    let config: Config = match fs::read_to_string(root.join("meridian.toml")) {
        Ok(s) => toml::from_str(&s)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(e.into()),
    };
    let id = if let Some(id) = config.project.id {
        ensure!(
            !id.is_empty()
                && id != "."
                && id != ".."
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid project identity"
        );
        id
    } else {
        let mut slug = String::new();
        for b in root
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .bytes()
        {
            if b.is_ascii_alphanumeric() {
                slug.push(char::from(b.to_ascii_lowercase()));
            } else if !slug.is_empty() && !slug.ends_with('-') {
                slug.push('-');
            }
        }
        slug.truncate(24);
        let slug = slug.trim_end_matches('-');
        let slug = if slug.is_empty() { "root" } else { slug };
        format!(
            "adhoc.{slug}.{}",
            &state::hash(root.as_os_str().as_encoded_bytes())[..12]
        )
    };
    Ok(Project {
        id,
        workspace: root.into(),
        max_depth: config.defaults.max_depth.unwrap_or(3).min(3),
    })
}

pub async fn resolve(
    home: &std::path::Path,
    request: &Create,
    python: Option<PythonCaller>,
    parent: Option<Limits>,
    env: BTreeMap<String, String>,
    native: Uuid,
) -> Result<Prepared> {
    ensure!(
        !request.agent.is_empty() && !request.prompt.is_empty(),
        "agent and prompt are required"
    );
    let requested_cwd = request.cwd.clone();
    let (cwd, project, limits) = tokio::task::spawn_blocking(move || {
        let cwd = requested_cwd
            .canonicalize()
            .context("cannot resolve workspace")?;
        ensure!(cwd.is_dir(), "workspace must be a directory");
        let python_workspace = python
            .as_ref()
            .map(|p| p.workspace.canonicalize())
            .transpose()?;
        let workspace = parent
            .as_ref()
            .map(|p| p.workspace.as_path())
            .or(python_workspace.as_deref());
        let project = project(&cwd, workspace)?;
        let mut sandbox = Sandbox::Default;
        let mut remaining_depth = project.max_depth;
        if let Some(python) = &python {
            let boundary = &python.boundary;
            ensure!(
                boundary.spawn == Some(true),
                "Python caller does not have spawn capability"
            );
            let available = python
                .max_depth
                .unwrap_or(project.max_depth)
                .min(project.max_depth)
                .saturating_sub(python.depth);
            ensure!(available > 0, "Python caller cannot spawn at this depth");
            remaining_depth = available - 1;
            sandbox = boundary.sandbox;
            if boundary.pid_namespace.is_some() && boundary.pid_namespace != platform::namespace() {
                sandbox = sandbox.min(Sandbox::ReadOnly);
            }
        }
        if let Some(parent) = parent {
            ensure!(
                parent.may_spawn && parent.remaining_depth > 0,
                "caller cannot spawn at this depth"
            );
            remaining_depth = remaining_depth.min(parent.remaining_depth - 1);
            sandbox = sandbox.min(parent.sandbox);
        }
        let limits = Limits {
            sandbox,
            workspace: project.workspace.clone(),
            may_spawn: remaining_depth > 0,
            remaining_depth,
        };
        Ok::<_, anyhow::Error>((cwd, project, limits))
    })
    .await??;
    prepare(home, &cwd, request, &env, &project, limits, native).await
}

pub struct Prepared {
    pub project_id: String,
    pub recipe: Recipe,
    pub env: BTreeMap<String, OsString>,
    pub files: Vec<FileToWrite>,
}

async fn prepare(
    home: &Path,
    cwd: &Path,
    request: &Create,
    env: &BTreeMap<String, String>,
    project: &Project,
    mut limits: Limits,
    native: Uuid,
) -> Result<Prepared> {
    let path = OsStr::new(env.get("PATH").map(String::as_str).unwrap_or(DEFAULT_PATH));
    let account_home = env.get("HOME").map(PathBuf::from);
    let explicit_mars = test_path("MERIDIAN_NEXT_TEST_MARS");
    let mars = explicit_mars
        .or_else(|| {
            // The uv tool install places Mars alongside Python Meridian's executable.
            executable_on_path(OsStr::new("meridian"), path, cwd)
                .and_then(|p| p.canonicalize().ok())
                .and_then(|p| Some(p.parent()?.join("mars")))
                .filter(|p| p.is_file())
        })
        .or_else(|| executable_on_path(OsStr::new("mars"), path, cwd))
        .or_else(|| {
            account_home
                .as_ref()
                .map(|p| p.join(".local/share/uv/tools/meridian-cli/bin/mars"))
                .filter(|p| p.is_file())
        })
        .context("Mars not found; install it alongside Python Meridian or on PATH")?;
    let provided = provided_agents(&mars);
    let mut command = Command::new(mars);
    command
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .env("MERIDIAN_MANAGED", "1")
        .args([
            "build",
            "launch-bundle",
            "--no-refresh-models",
            "--json",
            "--harness",
            claude::NAME,
            "--agent",
        ])
        .arg(&request.agent)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(model) = &request.model {
        command.arg("--model").arg(model);
    }
    if let Some(provided) = provided {
        command.arg("--provided-root").arg(provided);
    }
    let output = tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .context("Mars resolution timed out")??;
    let raw: Value =
        serde_json::from_slice(&output.stdout).context("Mars did not return a launch bundle")?;
    if !output.status.success() {
        let message = raw
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("no error message");
        bail!("Mars could not resolve the launch: {message}");
    }
    let bundle: Bundle =
        serde_json::from_value(raw.clone()).context("invalid Mars launch bundle")?;
    ensure!(
        bundle.version == 4 && bundle.routing.harness == claude::NAME,
        "unsupported Mars bundle"
    );
    limits.may_spawn &=
        !bundle.tools.rules.iter().any(|rule| {
            rule.action == "deny" && matches!(rule.capability.as_str(), "spawn" | "agent")
        });
    if let Some(sandbox) = bundle.execution_policy.and_then(|policy| policy.sandbox) {
        limits.sandbox = limits.sandbox.min(sandbox);
    }
    let inputs = home.join("state/projects").join(&project.id).join("inputs");
    let policy = serde_json::json!({
        "harness": claude::NAME,
        "model": bundle.routing.harness_model,
        "sandbox": limits.sandbox,
        "approval": raw.pointer("/execution_policy/approval"),
        "effort": raw.pointer("/execution_policy/effort"),
        "network": raw.pointer("/execution_policy/network"),
        "tools": {
            "rules": raw.pointer("/tools/rules"),
            "allowed": raw.pointer("/tools/allowed"),
            "disallowed": raw.pointer("/tools/disallowed"),
        },
    });
    let mut files = Vec::new();
    let policy = plan_input(&mut files, &inputs, policy.to_string());
    let mut system = bundle.agent_body;
    for skill in bundle.skills.loaded {
        system.push_str(&format!("\n\n## {}\n\n{}", skill.name, skill.body));
    }
    let system_prompt = (!system.is_empty()).then(|| plan_input(&mut files, &inputs, system));
    let launch = claude::plan_launch(&LaunchRequest {
        cwd: cwd.into(),
        model: bundle.routing.harness_model.clone(),
        effort: None,
        session: NativeSession::New {
            id: Some(native.to_string()),
        },
        replace_system_prompt_file: None,
        system_prompt_file: system_prompt.as_ref().map(|hash| inputs.join(hash)),
        agent: Some(request.agent.clone()),
        permission_mode: PermissionMode::Default,
        permission_prompt_stdio: true,
        include_partial_messages: false,
        tools: None,
        allowed_tools: Vec::new(),
        disallowed_tools: Vec::new(),
        mcp_config: None,
        strict_mcp_config: false,
        setting_sources: None,
        settings_file: None,
        lockdown_dir: Some(inputs.join("step1-lockdown")),
        prompt_cache: PromptCache::FiveMinutes,
        autocompact_pct: None,
        account_dir: None,
    });
    let mut argv: Vec<String> = launch
        .argv
        .into_iter()
        .map(|s| {
            s.into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF-8 recipe"))
        })
        .collect::<Result<_>>()?;
    files.extend(launch.files);
    let mut projected: BTreeMap<String, OsString> = env
        .iter()
        .filter(|(key, _)| !launch.env_remove.contains(key))
        .map(|(key, value)| (key.clone(), value.into()))
        .collect();
    projected.extend(launch.env);
    let claude = test_path("MERIDIAN_NEXT_TEST_CLAUDE")
        .or_else(|| executable_on_path(OsStr::new(&argv[0]), path, cwd))
        .context("Claude executable not found")?;
    argv[0] = claude
        .to_str()
        .context("non-UTF-8 Claude executable")?
        .into();
    Ok(Prepared {
        project_id: project.id.clone(),
        env: projected,
        files,
        recipe: Recipe {
            argv,
            cwd: launch.cwd,
            model: bundle.routing.harness_model,
            limits,
            policy,
            system_prompt,
            cache_secs: test_number("MERIDIAN_NEXT_TEST_CACHE_SECS")
                .unwrap_or(launch.cache_ttl_secs.unwrap_or(300)),
        },
    })
}

fn provided_agents(mars: &Path) -> Option<PathBuf> {
    // A Mars bundled with the installed Python host doesn't locate its host layer by itself.
    let site_dirs = fs::read_dir(mars.parent()?.parent()?.join("lib")).ok()?;
    site_dirs
        .filter_map(Result::ok)
        .filter(|dir| dir.file_name().to_string_lossy().starts_with("python"))
        .map(|dir| dir.path().join("site-packages/meridian/mars"))
        .find(|dir| dir.join("agents").is_dir())
}

fn plan_input(files: &mut Vec<FileToWrite>, dir: &Path, contents: String) -> String {
    let hash = state::hash(contents.as_bytes());
    files.push(FileToWrite {
        path: dir.join(&hash),
        contents,
    });
    hash
}

pub fn test_path(key: &str) -> Option<PathBuf> {
    #[cfg(feature = "crash-points")]
    {
        std::env::var_os(key).map(PathBuf::from)
    }
    #[cfg(not(feature = "crash-points"))]
    {
        let _ = key;
        None
    }
}
pub fn test_number(key: &str) -> Option<u64> {
    #[cfg(feature = "crash-points")]
    {
        std::env::var(key).ok().and_then(|n| n.parse().ok())
    }
    #[cfg(not(feature = "crash-points"))]
    {
        let _ = key;
        None
    }
}
