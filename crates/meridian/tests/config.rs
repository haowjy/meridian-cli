//! Configuration read from real files.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use meridian::config::load::{
    CompiledConfig, ReloadError, load, resolve_project_identity, resolve_project_root,
};
#[cfg(unix)]
use meridian::config::schema::RemoteAccess;
use meridian::config::schema::{
    Access, ApplyTier, ConfigScope, HookAction, KEY_CATALOG, MergeOp, Sandbox, ValueKind,
};
use meridian::config::snapshot::{ConfigStore, config_row, config_rows};
use meridian_engine::adapter::Approval;

struct Files {
    _directory: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Files {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let (home, project) = (root.join("home"), root.join("project"));
        fs::create_dir(&home).unwrap();
        fs::create_dir(&project).unwrap();
        Self {
            _directory: directory,
            home,
            project,
        }
    }

    fn user(&self, text: &str) -> &Self {
        write(&self.home.join("config.toml"), text);
        self
    }

    fn project(&self, text: &str) -> &Self {
        write(&self.project.join("meridian.toml"), text);
        self
    }

    fn local(&self, text: &str) -> &Self {
        write(&self.project.join("meridian.local.toml"), text);
        self
    }

    fn load(&self) -> Result<CompiledConfig, ReloadError> {
        load(&self.home, Some(&self.project), None)
    }

    fn valid(&self) -> CompiledConfig {
        self.load().unwrap_or_else(|error| panic!("{error}"))
    }
}

fn git(at: &Path, args: &[&str]) {
    let run = std::process::Command::new("git")
        .args(["-c", "user.name=x", "-c", "user.email=x@x"])
        .args(args)
        .current_dir(at)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// As if it had been written a while ago.
fn write(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
}

fn codes(config: &CompiledConfig) -> Vec<(&str, &str)> {
    let warnings = config.warnings.iter();
    warnings
        .map(|warning| (warning.code, warning.key.as_str()))
        .collect()
}

#[test]
fn every_key_of_the_catalog_has_its_place_in_the_typed_config() {
    let files = Files::new();
    let mut text = String::new();
    for meta in KEY_CATALOG {
        let key = meta.key.replace("<id>", "claude").replace("<name>", "x");
        let key = key.replace("<url>", "\"https://example.com/a.git\"");
        let value = match meta.kind {
            ValueKind::Id => continue,
            ValueKind::Bool => "true".to_owned(),
            ValueKind::Integer { max, .. } => max.to_string(),
            ValueKind::FlooredCount => "-4".to_owned(),
            ValueKind::Text | ValueKind::RawText | ValueKind::Path => "\"x\"".to_owned(),
            ValueKind::Choice(words) => format!("\"{}\"", words[0]),
            ValueKind::TextList | ValueKind::PathList => "[\"x\"]".to_owned(),
            ValueKind::Hooks => "[{ builtin = \"notify\" }]".to_owned(),
        };
        text += &format!("{key} = {value}\n");
    }
    files.user(&text).project("project.id = \"it\"");
    let config = files.valid();
    let rows = config_rows(&config, &[]);
    assert_eq!(rows.len(), KEY_CATALOG.len());
    assert!(rows.iter().all(|row| row.value.is_some()));
    assert_eq!(config.effective_config.idle.keepwarm_pings, 0);
    let url = "https://example.com/a.git";
    assert_eq!(config.effective_config.git[url], files.home.join("x"));
}

#[test]
fn defaults_need_no_file() {
    let config = Files::new().valid();
    let values = &config.effective_config;
    assert_eq!(values.spawn.max_depth, 3);
    assert_eq!(values.timeouts.kill_grace_seconds, 5);
    assert_eq!(values.hooks.len(), 4);
    assert_eq!(values.idle_for("claude").warn_minutes, 10);
    assert_eq!(values.idle_for("agy").warn_minutes, 5);
    assert_eq!(values.idle_for("agy").compact_min_tokens, 200_000);
    assert!(config.warnings.is_empty());
    assert!(!config.project_identity.unwrap().shared);
}

#[test]
fn layers_combine_as_each_key_says() {
    let files = Files::new();
    files
        .user(
            "[spawn]\nmax_depth = 6\ndeny_headless = ['pi']\n[idle]\nwarn_minutes = 9\n\
             [primary]\nsandbox = 'workspace-write'\napproval = 'auto'\n\
             [context.notes]\npath = '/notes'\naccess = 'ro'\n[env]\nA = 'user'\nB = 'user'",
        )
        .project(
            "[spawn]\nmax_depth = 4\ndeny_headless = ['codex']\n[idle]\nwarn_minutes = 8\n\
             [primary]\nsandbox = 'full-access'\napproval = 'confirm'\n\
             [context.notes]\naccess = 'rw'\n[env]\nA = 'project'\nB = 'project'",
        )
        .local("[spawn]\nmax_depth = 5\ndeny_headless = ['pi', 'agy']\n[env]\nB = 'local'");
    let config = files.valid();
    let values = &config.effective_config;
    assert_eq!(values.spawn.max_depth, 4);
    assert_eq!(values.spawn.deny_headless, ["pi", "codex", "agy"]);
    assert_eq!(values.idle.warn_minutes, 8);
    assert_eq!(values.primary.sandbox, Some(Sandbox::WorkspaceWrite));
    assert_eq!(values.primary.approval, Some(Approval::Confirm));
    assert_eq!(values.context["notes"].access, Access::Ro);
    assert_eq!((&*values.env["A"], &*values.env["B"]), ("user", "local"));

    assert_eq!(config.user_config.spawn.max_depth, 6);
    let source = |key: &str| config_row(&config, key).unwrap().source;
    assert_eq!(source("spawn.max_depth"), "user, project, local");
    assert_eq!(source("idle.warn_minutes"), "project");
    assert_eq!(source("env.A"), "user");

    // Once their owner has said yes, a project's variables are like its other settings.
    let mut config = config;
    config.count_project_env();
    let env = &config.effective_config.env;
    assert_eq!((&*env["A"], &*env["B"]), ("project", "local"));
    assert_eq!(config_row(&config, "env.A").unwrap().source, "project");

    // Without the user's word, a project can't go above the default.
    let files = Files::new();
    files.project("spawn.max_depth = 9");
    assert_eq!(files.valid().effective_config.spawn.max_depth, 3);
}

/// It would then allow what the user had switched off. Not on Windows, where opening such a file can itself fail as if
/// there were none.
#[cfg(unix)]
#[test]
fn a_file_that_is_being_replaced_never_counts_as_missing() {
    let files = Files::new();
    let text = "[hub]\nremote_access = \"off\"\n";
    files.user(text);
    let (config, next) = (files.home.join("config.toml"), files.home.join("next"));
    let is_done = AtomicBool::new(false);
    let opened = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !is_done.load(Ordering::Relaxed) {
                fs::write(&next, text).unwrap();
                fs::rename(&next, &config).unwrap();
            }
        });
        let loads = (0..2000).filter(|_| {
            let config = files.load().map(|it| it.effective_config.hub.remote_access);
            config.is_ok_and(|it| it != RemoteAccess::Off)
        });
        let opened = loads.count();
        is_done.store(true, Ordering::Relaxed);
        opened
    });
    assert_eq!(opened, 0);
}

/// Each key that `meridian.toml` may set, by what an agent that writes it there can change of what starts later. **A new one belongs in
/// one of these, or it is the user's alone** (`UserOnly`).
const JUDGED: [(&str, &[&str]); 6] = [
    (
        "the owner confirms each change (`daemon/confirmed.rs`)",
        &["env.<name>", "workspace.<name>.path"],
    ),
    (
        "it can only make narrower what the user has set: `Min`, `Union` or `Strictest`",
        &[
            "spawn.max_depth",
            "spawn.deny_headless",
            "primary.sandbox",
            "primary.approval",
            "context.<name>.access",
            "workspace.<name>.access",
        ],
    ),
    (
        "it gives no right: it says when something is done, how long it may take, how it is shown, or what it costs",
        &[
            "spawn.auto_bg",
            "primary.effort",
            "primary.autocompact",
            "primary.autocompact_pct",
            "timeouts.kill_grace_seconds",
            "timeouts.startup_seconds",
            "timeouts.wait_seconds",
            "timeouts.child_idle_seconds",
            "timeouts.remote_unreachable_seconds",
            "idle.enabled",
            "idle.ttl_seconds",
            "idle.push_seconds",
            "idle.long_turn_seconds",
            "idle.quick_turn_push_seconds",
            "idle.warn_minutes",
            "idle.warn_email",
            "idle.late_fire_tolerance_seconds",
            "idle.wake",
            "idle.keepwarm",
            "idle.keepwarm_pings",
            "idle.state_reminder",
            "idle.compact_min_tokens",
            "idle.min_warm_tokens",
            "harness.<id>.idle.enabled",
            "harness.<id>.idle.ttl_seconds",
            "harness.<id>.idle.wake",
            "harness.<id>.idle.warn_minutes",
            "harness.<id>.idle.keepwarm",
            "harness.<id>.idle.keepwarm_pings",
            "harness.<id>.idle.state_reminder",
            "harness.<id>.idle.compact_min_tokens",
            "harness.<id>.idle.min_warm_tokens",
            "output.format",
        ],
    ),
    (
        "it names texts for the owner's own agents, in the project or in a clone that the user has. An agent on \
         another machine gets the user's alone. An agent that asks before it acts works in a clone only once its owner has confirmed \
         it (`daemon/confirmed.rs`)",
        &[
            "context.<name>.source",
            "context.<name>.path",
            "context.<name>.archive",
            "context.<name>.remote",
        ],
    ),
    (
        "nothing reads it yet, and it could give more rights: another agent or account, a `mars sync` that installs what an agent \
         wrote, a push, or a CLI without what Meridian puts in it. Before something reads it, its owner has to confirm it",
        &[
            "primary.agent",
            "primary.account",
            "primary.auto_update",
            "spawn.builtin_agents",
            "harness.agy.custom_agent",
            "harness.pi.managed_bash",
            "context.<name>.autosync",
        ],
    ),
    (
        "it says which project this is on the owner's other machines, so an agent could reach another of the owner's projects \
         there. It has the owner's files here anyway",
        &["project.id"],
    ),
];

#[test]
fn whatever_a_project_sets_is_judged_by_what_an_agent_could_do_with_it() {
    let of_a_project = KEY_CATALOG
        .iter()
        .filter(|it| matches!(it.scope, ConfigScope::Project | ConfigScope::Agreed));
    let mut set: Vec<_> = of_a_project.map(|it| it.key).collect();
    let mut judged: Vec<_> = JUDGED.iter().flat_map(|(_, keys)| *keys).copied().collect();
    set.sort_unstable();
    judged.sort_unstable();
    assert_eq!(set, judged, "see `JUDGED`: each key once");
    let narrowing = JUDGED[1].1.iter();
    for key in narrowing {
        let meta = KEY_CATALOG.iter().find(|it| it.key == *key).unwrap();
        let narrows = [MergeOp::Min, MergeOp::Union, MergeOp::Strictest];
        assert!(narrows.contains(&meta.merge), "{key}");
    }
}

#[test]
fn a_project_cannot_set_what_is_the_users() {
    let files = Files::new();
    files.user("[state]\nretention_days = 7");
    // As even a wrong one is ignored, none of them can break the project either.
    for meta in KEY_CATALOG {
        if meta.scope != ConfigScope::UserOnly {
            continue;
        }
        let key = meta.key.replace("<id>", "claude").replace("<name>", "x");
        let key = key.replace("<url>", "x");
        files.project(&format!("{key} = 1979-05-27"));
        assert_eq!(codes(&files.valid()), [("ignored_user_only", &*key)]);
        let request = files.project.join("meridian.toml");
        let config = load(&files.home, None, Some(&request)).unwrap();
        assert_eq!(codes(&config), [("ignored_user_only", &*key)]);
    }
    files.project("retention_days = 0");
    let config = files.valid();
    assert_eq!(config.effective_config.state.retention_days, 7);
    assert_eq!(codes(&config), [("ignored_user_only", "retention_days")]);
}

#[test]
fn a_projects_folders_are_set_aside_until_they_count() {
    let files = Files::new();
    files
        .user("[workspace.a]\npath = '/mine'\naccess = 'ro'\n[context.mine]\nsource = 'git'\nremote = 'git@host:me/mine'")
        .project(
            "[workspace.a]\npath = '..'\naccess = 'rw'\n[workspace.b]\npath = '../its'\n\
             [context.its]\nsource = 'git'\nremote = 'git@host:me/other'\n[context.inside]\npath = 'docs'",
        )
        .local("[workspace.b]\npath = '../b'");
    let mut config = files.valid();
    assert_eq!(codes(&config), []);
    let folder = |config: &CompiledConfig, name: &str| {
        let folder = &config.effective_config.workspace[name];
        (folder.path.clone().unwrap(), folder.access)
    };
    let b = (files.project.join("../b"), Access::Rw);
    let (path, access) = folder(&config, "a");
    // On Windows it gets a drive.
    assert!(path.ends_with("mine") && access == Access::Ro, "{path:?}");
    assert_eq!(folder(&config, "b"), b);
    let let_in = |config: &CompiledConfig| ["mine", "inside", "its"].map(|it| config.lets_into(it));
    assert_eq!(let_in(&config), [true, true, false]);
    config.count_project_folders();
    assert_eq!(let_in(&config), [true, true, true]);
    assert_eq!(folder(&config, "a"), (files.project.join(".."), Access::Ro));
    assert_eq!(folder(&config, "b"), b);
}

/// Run by the next one, with a `PATH` that has no git.
#[test]
#[ignore = "a part of the one below"]
fn without_git_a_local_file_counts() {
    let project = PathBuf::from(std::env::var_os("PROJECT").unwrap());
    let config = load(&project.join("no-home"), Some(&project), None).unwrap();
    assert_eq!(codes(&config), []);
    assert_eq!(config.effective_config.spawn.max_depth, 1);
}

/// A clone may bring one, and in it whatever its author likes.
#[test]
fn a_local_file_that_git_tracks_is_ignored_whole() {
    let files = Files::new();
    let root = files.home.parent().unwrap();
    files
        .project("")
        .local("[workspace.b]\npath = '../b'\n[spawn]\nmax_depth = 1");
    let counts = |project: &Path| {
        let config = load(&files.home, Some(project), None).unwrap();
        let ignored = codes(&config) == [("ignored_tracked_local", "")];
        let depth = config.effective_config.spawn.max_depth;
        let has_it = !config.effective_config.workspace.is_empty() && depth == 1;
        assert!(ignored != has_it, "{:?}", config.warnings);
        has_it
    };
    let project = &files.project;
    assert!(counts(project), "outside of any repository");
    fs::create_dir(project.join(".git")).unwrap();
    assert!(counts(project), "an empty `.git` holds the place of one");
    git(project, &["init", "-q"]);
    // It is asked about by a program that a repository's settings could have run another.
    let ran = root.join("ran");
    let monitor = format!("echo >> '{}'; false", ran.display());
    git(project, &["config", "core.fsmonitor", &monitor]);
    assert!(counts(project), "untracked");
    git(project, &["add", "-f", "."]);
    fs::remove_file(&ran).unwrap_or_default();
    assert!(!counts(project), "tracked");
    let without_git = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "without_git_a_local_file_counts"])
        .env("PROJECT", project)
        .env("PATH", root.join("nothing"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&without_git.stdout);
    assert!(without_git.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
    git(project, &["config", "--unset", "core.fsmonitor"]);
    assert!(!ran.exists());
    // A checkout further out may bring it as well.
    fs::create_dir(project.join("a")).unwrap();
    write(&project.join("a/meridian.toml"), "");
    let local = project.join("meridian.local.toml");
    fs::copy(&local, project.join("a/meridian.local.toml")).unwrap();
    assert!(counts(&project.join("a")));
    git(project, &["add", "a"]);
    assert!(!counts(&project.join("a")));

    // A linked worktree goes by the file of the main checkout. One of a bare repository is by itself.
    git(project, &["commit", "-qm", "x"]);
    git(project, &["worktree", "add", "-q", "../worktree"]);
    let found = |at: &str| resolve_project_root(&root.join(at)).unwrap();
    assert!(!counts(&found("worktree")));
    git(root, &["clone", "-q", "--bare", "project", "bare/.git"]);
    let bare = root.join("bare/.git");
    git(&bare, &["worktree", "add", "-q", "../../alone", "-b", "y"]);
    assert!(!counts(&found("alone")));
    git(
        &root.join("alone"),
        &["rm", "-q", "--cached", "meridian.local.toml"],
    );
    assert!(counts(&found("alone")));
    git(project, &["rm", "-q", "--cached", "meridian.local.toml"]);
    assert!(counts(&found("worktree")));

    // What git can't tell counts as tracked.
    write(&project.join(".git/index"), "none");
    assert!(!counts(project));
}

#[test]
fn a_projects_variables_are_set_aside_and_nobody_sets_one_of_meridians() {
    let files = Files::new();
    files
        .user("[env]\nNODE_OPTIONS = 'mine'\nMERIDIAN_HOME = 'x'")
        .project("[env]\nNODE_OPTIONS = 'x'\nHARMLESS = 'x'\nMERIDIAN_HOME = 'x'")
        .local("[env]\nCODEX_HOME = 'x'\nFINE = ''\nNUMBER = 1\nmeridian_home = 'x'");
    let config = files.valid();
    let env: Vec<_> = config.effective_config.env.iter().collect();
    let expected = [("CODEX_HOME", "x"), ("FINE", ""), ("NODE_OPTIONS", "mine")];
    assert!(
        env.iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .eq(expected)
    );
    assert_eq!(config.warnings.len(), 4);
    assert!(config.warnings.iter().all(|w| w.code == "ignored_env"));
    let aside = config.project_env.values.keys();
    assert!(aside.eq(["HARMLESS", "NODE_OPTIONS"]));
}

#[test]
fn a_projects_context_stays_inside_it() {
    let files = Files::new();
    let path = |text: &str| {
        files.project(&format!("[context.x]\n{text}"));
        let config = files.valid();
        let path = config.effective_config.context.get("x");
        let path = path.and_then(|context| context.path.clone());
        let warned = codes(&config).contains(&("context_outside_project", "context.x.path"));
        assert_eq!(path.is_none(), warned, "{text}");
        path.is_some()
    };
    let inside = files.project.join("docs");
    assert!(path("path = 'docs/../notes'"));
    assert!(path("path = '{project}/notes'"));
    assert!(path(&format!("path = '{}'", inside.display())));
    let git = "source = 'git'\nremote = 'r'\n";
    assert!(path(&format!("{git}path = 'kb'")));

    let outside = files.home.display();
    assert!(!path("path = '../home'"));
    assert!(!path("path = 'docs/../../home'"));
    assert!(!path(&format!("path = '{outside}'")));
    assert!(!path("path = '~/notes'"));
    assert!(!path("path = '{user_home}/context'"));
    assert!(!path(&format!("{git}path = '../other'")));
    assert!(!path(&format!("{git}path = '{outside}'")));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&files.home, files.project.join("link")).unwrap();
        symlink("../later", files.project.join("dangling")).unwrap();
        assert!(!path("path = 'link/notes'"));
        assert!(!path("path = 'dangling'"));
        assert!(path(&format!("{git}path = 'link'")));
        // Without a remote there is no clone, and the path is the project's after all.
        assert!(!path("source = 'git'\npath = 'link'"));
    }

    files.project("").user("[context.x]\npath = '~/notes'");
    let config = files.valid();
    assert_eq!(
        config.effective_config.context["x"].path.as_deref(),
        Some("~/notes")
    );
}

#[test]
fn older_names_still_work() {
    let files = Files::new();
    files.user(
        "retention_days = 9\ndefaults.max_depth = 5\n\
         spawn.deny_headless_harnesses = ['pi']\n\
         timeouts.kill_grace_minutes = 0.03333333333333333\ntimeouts.startup_minutes = 0\n\
         wait_timeout_minutes = 1.01\ntimeouts.resident_deadline_seconds = 90.0\n\
         [harness.claude]\nallow_builtin_agents = true\n\
         [harness.pi]\nload_all_pi_extensions = true\ndisable_managed_bash = true\n\
         background_tasks.enabled = true",
    );
    let config = files.valid();
    let values = &config.effective_config;
    assert_eq!(values.state.retention_days, 9);
    assert_eq!(values.spawn.max_depth, 5);
    assert_eq!(values.spawn.deny_headless, ["pi"]);
    assert_eq!(values.timeouts.kill_grace_seconds, 2);
    assert_eq!(values.timeouts.startup_seconds, 1);
    assert_eq!(values.timeouts.wait_seconds, 61);
    assert_eq!(values.timeouts.child_idle_seconds, 90);
    assert!(values.harness["claude"].allow_native_subagents);
    assert_eq!(values.harness["pi"].load_all_extensions, Some(true));
    assert_eq!(values.harness["pi"].managed_bash, Some(false));
    assert_eq!(config.warnings.len(), 11);
    assert!(config.warnings.iter().all(|w| w.code == "deprecated_key"));

    // The present name counts, whatever the older one says.
    files.user("[harness.pi]\nmanaged_bash = true\ndisable_managed_bash = true");
    let pi = &files.valid().effective_config.harness["pi"];
    assert_eq!(pi.managed_bash, Some(true));
}

#[test]
fn removed_and_unknown_keys_only_warn() {
    let files = Files::new();
    files.project(
        "nonsense = 1\n[timeouts]\nguardrail_minutes = 'x'\n[work.artifacts]\nsync = 'x'\n\
         [harness.pi]\nspawn_watch.enabled = false\nwait_yield_seconds = 3\n[harness.opencode]\n\
         version = 'v2'\n[output]\nshow = []\n[primary]\nautocompact = 250000\nmodel = 'x'",
    );
    let config = files.valid();
    let removed = [
        "harness.opencode.version",
        "harness.pi.spawn_watch",
        "harness.pi.wait_yield_seconds",
        "output.show",
        "timeouts.guardrail_minutes",
        "work",
    ];
    let of = |code: &str| {
        let mut keys: Vec<_> = codes(&config)
            .into_iter()
            .filter(|(of, _)| *of == code)
            .map(|(_, key)| key.to_owned())
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(of("deprecated_removed"), removed);
    assert_eq!(of("unknown_key"), ["nonsense", "primary.model"]);
    assert_eq!(of("moved_to_mars"), ["primary.autocompact"]);
    assert_eq!(config.effective_config.primary.autocompact, Some(250_000));
}

#[test]
fn every_wrong_value_is_named_and_none_is_quoted() {
    let files = Files::new();
    files
        .user("timeouts.wait_seconds = 0\nidle = 3\n[accounts.work]\nharness = 'codex'\n[env]\n")
        .project("output.format = 's3cret'\nproject.id = '../up'\nspawn.auto_bg = 's3cret'");
    let error = files.load().unwrap_err();
    let keys: Vec<_> = error.problems.iter().map(|p| p.key.as_str()).collect();
    let project = ["output.format", "project.id", "spawn.auto_bg"];
    assert_eq!(keys[..2], ["idle", "timeouts.wait_seconds"]);
    assert_eq!(keys[2..], project);
    assert!(!error.to_string().contains("s3cret"));

    files.project("").user("[accounts.work]\nharness = 'codex'");
    let error = files.load().unwrap_err().to_string();
    assert!(
        error.contains("dir") && error.contains("accounts.work"),
        "{error}"
    );

    files.user("[env]\nKEY = 's3cret");
    let error = files.load().unwrap_err().to_string();
    assert!(
        error.contains("line 2") && !error.contains("s3cret"),
        "{error}"
    );
}

#[test]
fn a_hook_replaces_the_one_with_its_name_and_event() {
    let files = Files::new();
    files.user(
        "[[hooks]]\nbuiltin = 'notify'\nevent = 'notify.manual'\nenabled = false\n\
         [[hooks]]\nname = 'log'\nevent = 'spawn.finished'\ncommand = 'log'\ntypo = 1\n\
         when.status = ['failed']\n[[hooks]]\nbuiltin = 'git-autosync'",
    );
    let config = files.valid();
    let hooks = &config.effective_config.hooks;
    assert_eq!(hooks.len(), 5);
    let manual = hooks.iter().find(|hook| hook.event == "notify.manual");
    assert!(!manual.unwrap().enabled);
    assert_eq!(hooks[4].action, HookAction::Command("log".into()));
    let expected = [
        ("unknown_key", "hooks.2.typo"),
        ("deprecated_removed", "hooks.3"),
    ];
    assert_eq!(codes(&config), expected);

    for wrong in [
        "name = 'x'\nevent = 'spawn.finished'",
        "command = 'x'\nevent = 'spawn.finished'",
        "name = 'x'\ncommand = 'x'",
        "name = 'x'\ncommand = 'x'\nevent = 'spawn.finalized'",
        "builtin = 'notify'\ninterval = 'often'",
    ] {
        files.user(&format!("[[hooks]]\n{wrong}"));
        assert!(files.load().is_err(), "{wrong}");
    }
}

#[test]
fn only_the_committed_id_is_shared() {
    let files = Files::new();
    files
        .user("project.id = 'user'")
        .local("project.id = 'local'");
    let config = files.valid();
    let fallback = config.project_identity.unwrap();
    assert!(!fallback.shared);
    assert_eq!(fallback, resolve_project_identity(&files.project, None));
    assert_eq!(config.warnings.len(), 2);

    files.project("project.id = 'mellow'");
    let identity = files.valid().project_identity.unwrap();
    assert_eq!((&*identity.id, identity.shared), ("mellow", true));

    assert_eq!(
        load(&files.home, None, None).unwrap().project_identity,
        None
    );
}

#[test]
fn a_project_is_found_from_below_and_from_its_worktrees() {
    let files = Files::new();
    let root = files.home.parent().unwrap();
    let below = files.project.join("a/b");
    fs::create_dir_all(&below).unwrap();
    // No git is needed.
    files.project("");
    assert_eq!(resolve_project_root(&below).as_ref(), Some(&files.project));

    write(&files.project.join("a/meridian.toml"), "");
    git(&files.project, &["init", "-q"]);
    git(&files.project, &["add", "."]);
    git(&files.project, &["commit", "-qm", "x"]);
    git(&files.project, &["worktree", "add", "-q", "../worktree"]);
    let worktree = root.join("worktree");
    assert!(worktree.join("meridian.toml").is_file());
    let found = |at: &Path| resolve_project_root(at).unwrap();
    // Compared as text, since a path equals itself with a slash at its end.
    let main = found(&worktree);
    assert_eq!(main.as_os_str(), files.project.as_os_str());
    assert_eq!(found(&worktree.join("a")), files.project.join("a"));
    // One that only the worktree has is no project of its own.
    fs::create_dir(worktree.join("new")).unwrap();
    write(&worktree.join("new/meridian.toml"), "");
    assert_eq!(found(&worktree.join("new")), files.project);

    // Anybody can write a `.git` file, but the repository knows its worktrees.
    let forged = root.join("forged");
    fs::create_dir(&forged).unwrap();
    let real = fs::read_to_string(worktree.join(".git")).unwrap();
    write(&forged.join(".git"), &real);
    assert_eq!(found(&forged), forged);
    write(&forged.join(".git"), "gitdir: own");
    fs::create_dir(forged.join("own")).unwrap();
    let common = files.project.join(".git");
    write(&forged.join("own/commondir"), common.to_str().unwrap());
    assert_eq!(found(&forged), forged);
    // One that was moved by hand is still one of them.
    fs::rename(&worktree, root.join("moved")).unwrap();
    assert_eq!(found(&root.join("moved")), files.project);

    // A bare repository has no main checkout.
    git(root, &["clone", "-q", "--bare", "project", "bare/.git"]);
    git(
        &root.join("bare/.git"),
        &["worktree", "add", "-q", "../../alone", "-b", "y"],
    );
    assert_eq!(found(&root.join("alone")), root.join("alone"));
}

#[test]
fn neither_an_empty_git_nor_a_directory_of_the_files_name_makes_a_project() {
    let files = Files::new();
    let project = &files.project;
    git(project, &["init", "-q"]);
    for directory in ["empty/.git", "named/meridian.toml", "own/deep"] {
        fs::create_dir_all(project.join(directory)).unwrap();
    }
    write(&project.join("own/meridian.toml"), "");
    for (at, root) in [("", ""), ("empty", ""), ("named", ""), ("own/deep", "own")] {
        let found = resolve_project_root(&project.join(at)).unwrap();
        assert_eq!(found, project.join(root), "{at:?}");
    }
}

#[test]
fn a_reload_reports_by_tier_and_keeps_the_last_valid_reading() {
    let files = Files::new();
    let project = Some(&*files.project);
    let mut store = ConfigStore::new(&files.home);
    assert!(store.check_changed(project));
    let first = store.reload(project).unwrap();
    assert_eq!(first.diff, Default::default());
    assert!(!store.check_changed(project));

    files.project("idle.ttl_seconds = 60\nspawn.max_depth = 2\nprimary.agent = 'x'");
    assert!(store.check_changed(project));
    let report = store.reload(project).unwrap();
    assert!(report.generation > first.generation);
    assert!(report.diff.idle_changed && !report.diff.hub_changed);
    let tier = |tier| report.diff.changed[&tier].clone();
    assert_eq!(tier(ApplyTier::Live), ["idle.ttl_seconds"]);
    assert_eq!(tier(ApplyTier::NextSpawn), ["spawn.max_depth"]);
    assert_eq!(tier(ApplyTier::Restart), ["primary.agent"]);

    files.project("idle = ");
    let error = store.reload(project).unwrap_err();
    assert_eq!(store.last_reload_error(project), Some(&error));
    let kept = store.current(project).unwrap();
    assert_eq!(kept.generation, report.generation);
    assert_eq!(kept.effective_config.spawn.max_depth, 2);
    // A file that is wrong is read again only once it changes.
    assert!(!store.check_changed(project));

    fs::remove_file(files.project.join("meridian.toml")).unwrap();
    assert!(!store.check_changed(project));
    std::thread::sleep(Duration::from_millis(250));
    assert!(store.check_changed(project));
    store.reload(project).unwrap();
    assert_eq!(store.last_reload_error(project), None);

    // One that was just written may not be complete.
    fs::write(files.project.join("meridian.toml"), "idle.enabled = false").unwrap();
    assert!(!store.check_changed(project));
}

#[test]
fn the_hub_watch_moves_with_the_hub_only() {
    let files = Files::new();
    let project = Some(&*files.project);
    let mut store = ConfigStore::new(&files.home);
    let hub = store.subscribe_hub();
    let count = || *hub.borrow();
    store.reload(None).unwrap();
    assert_eq!(count(), 0);
    files.user("hub.url = 'https://a'");
    store.reload(project).unwrap();
    assert_eq!(count(), 1);
    store.reload(None).unwrap();
    files.user("hub.url = 'https://a'\nidle.enabled = false");
    store.reload(None).unwrap();
    assert_eq!(count(), 1);
    files.user("hub.url = ");
    store.reload(None).unwrap_err();
    assert_eq!(count(), 1);
    // A broken project doesn't hold back the user's change.
    files.user("hub.url = 'https://b'").project("x = ");
    store.reload(project).unwrap_err();
    assert_eq!(count(), 2);
    let user = store.current(None).unwrap();
    assert_eq!(user.effective_config.hub.url.as_deref(), Some("https://b"));
}

#[test]
fn rows_show_what_is_set_and_expand_a_harness() {
    let files = Files::new();
    files.user("idle.wake = 'never'\n[harness.codex.idle]\nttl_seconds = 9");
    let config = files.valid();
    let rows = config_rows(&config, &[]);
    let named: Vec<_> = rows
        .iter()
        .filter(|row| row.key.contains(".idle."))
        .collect();
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].key, "harness.codex.idle.ttl_seconds");

    let rows = config_rows(&config, &["claude"]);
    let wake = rows
        .iter()
        .find(|row| row.key == "harness.claude.idle.wake");
    let wake = wake.unwrap();
    assert_eq!(wake.value.as_ref().unwrap().as_str(), Some("never"));
    assert_eq!(wake.source, "idle.wake");

    let row = config_row(&config, "timeouts.wait_minutes").unwrap();
    assert_eq!(
        (&*row.key, &*row.source),
        ("timeouts.wait_seconds", "default")
    );
    assert_eq!(config_row(&config, "nonsense"), None);
    assert_eq!(config_row(&config, "idle"), None);
}

#[test]
fn min_warm_tokens_defaults_and_overrides_per_harness() {
    let base = Files::new().valid();
    assert_eq!(base.effective_config.idle.min_warm_tokens, 100_000);
    assert_eq!(
        base.effective_config.idle_for("claude").min_warm_tokens,
        100_000
    );

    let files = Files::new();
    files
        .user("[idle]\nmin_warm_tokens = 250000")
        .project("[harness.codex.idle]\nmin_warm_tokens = 50000");
    let config = files.valid();
    assert_eq!(config.effective_config.idle.min_warm_tokens, 250_000);
    assert_eq!(
        config.effective_config.idle_for("claude").min_warm_tokens,
        250_000
    );
    assert_eq!(
        config.effective_config.idle_for("codex").min_warm_tokens,
        50_000
    );

    let row = config_row(&config, "idle.min_warm_tokens").unwrap();
    assert_eq!(row.value.as_ref().unwrap().as_integer(), Some(250_000));
    assert_eq!(row.source, "user");
    let harness_row = config_row(&config, "harness.codex.idle.min_warm_tokens").unwrap();
    assert_eq!(
        harness_row.value.as_ref().unwrap().as_integer(),
        Some(50_000)
    );
    assert_eq!(harness_row.source, "project");
    assert!(base.diff(&config).idle_changed);
}
