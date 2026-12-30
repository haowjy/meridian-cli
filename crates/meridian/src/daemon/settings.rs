//! The configuration as the daemon uses it: which project a directory is in, what `config` says, and
//! starting warm threads by a new one.

use super::confirmed::open_env;
use super::requests::{Asked, invalid};
use super::state::{Created, Fact};
use super::{Daemon, PROJECT, Shared};
use crate::config::load::{CompiledConfig, EnvStanding, ReloadError, load, resolve_project_root};
use crate::config::schema::{ConfigWarning, MeridianConfig, ReadBy, Secrecy, key_meta};
use crate::config::snapshot::{ConfigRow, config_row, config_rows};
use crate::git::PROJECT_FILE;
use crate::limits::{Caller, Limits, is_variable};
use crate::places::Place;
use crate::transport::error;
use crate::wire::{
    ClientResponse, ConfigNotice, ConfigReloaded, ConfigSetting, ConfigShown, ForcedRebuild,
    PartReview, ProjectReview, ThreadState, now_ms,
};
use meridian_engine::adapter::{HarnessKind, capabilities};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::yield_now;

/// Of a prompt cache, where neither the user nor the harness says how long it lasts.
const CACHE_TTL_SECONDS: u64 = 300;

/// What a directory belongs to.
#[derive(Clone)]
pub struct Project {
    pub id: String,
    /// It has the same ID on every machine.
    pub shared: bool,
    /// Absent outside of any project.
    pub root: Option<PathBuf>,
    pub config: Arc<CompiledConfig>,
}

impl Project {
    fn new(root: Option<PathBuf>, config: Arc<CompiledConfig>) -> Self {
        let identity = config.project_identity.as_ref();
        Self {
            id: identity.map_or(PROJECT.to_owned(), |it| it.id.clone()),
            shared: identity.is_some_and(|it| it.shared),
            root,
            config,
        }
    }

    /// With the `MERIDIAN_*` variables of the environment that something is to be started with.
    pub fn with_variables(self, caller: &Caller, env: &[(String, String)]) -> io::Result<Self> {
        let variable = |name: &str| {
            let found = env.iter().find(|(it, _)| is_variable(it, name));
            found.map(|(_, value)| value.clone())
        };
        let config = self.config;
        let config = config.with_variables(ReadBy::Launch, caller.is_owner(), variable);
        let config = config.map_err(|problem| invalid(problem.to_string()))?;
        Ok(Self { config, ..self })
    }

    /// The one that it has on every machine.
    pub fn shared_id(&self) -> Option<&str> {
        self.shared.then_some(&self.id)
    }

    /// Whether this thread belongs to the same project as what works in `place` of this one. **Having no project is nothing that
    /// two threads share**, though they have the same ID by it: outside of any, the directory stands for it.
    pub fn is_of(&self, place: &Place, thread: &ThreadState) -> bool {
        match (&self.root, &thread.project_root) {
            (Some(_), Some(_)) => self.id == thread.project,
            (None, None) if thread.machine.is_none() => {
                let here = place.look();
                here.is_ok_and(|it| thread.task_dir == Some(it))
            }
            _ => false,
        }
    }

    /// A thread that begins in it.
    pub fn created(&self, handle: String, limits: Limits) -> Created {
        Created {
            project_shared: self.shared,
            project_root: self.root.clone(),
            ..Created::new(handle, self.id.clone(), limits)
        }
    }
}

/// How long a harness's prompt cache lasts after its last use, as far as anyone can say beforehand.
pub fn cache_ttl_ms(config: Option<&MeridianConfig>, harness: &str) -> u64 {
    let configured = config.and_then(|it| it.idle_for(harness).ttl_seconds);
    let known = || {
        let kind = HarnessKind::named(harness);
        capabilities(kind?).default_cache_lifetime_secs
    };
    configured.or_else(known).unwrap_or(CACHE_TTL_SECONDS) * 1000
}

fn unusable(problem: &ReloadError) -> io::Error {
    let problem = format!("the configuration can't be used: {problem}");
    error(io::ErrorKind::InvalidData, problem)
}

/// The key as the caller may see it.
fn shown_key(key: &str, caller: &Caller) -> String {
    match key_meta(key) {
        Some((_, meta)) if meta.secrecy == Secrecy::Name && !caller.is_owner() => {
            meta.key.to_owned()
        }
        _ => key.to_owned(),
    }
}

fn notice(warning: &ConfigWarning, caller: &Caller) -> ConfigNotice {
    ConfigNotice {
        code: warning.code.to_owned(),
        key: shown_key(&warning.key, caller),
        path: warning.path.clone(),
        message: warning.message.clone(),
    }
}

/// Why the project's own variables don't count, where they don't.
fn env_notice(project: &Project) -> Option<ConfigNotice> {
    let is_declined = project.config.project_env.standing == EnvStanding::Declined;
    let declined = || {
        "none of the project's own variables counts, as the user has said. `meridian-next config confirm` asks again".to_owned()
    };
    let (code, message) = match is_declined {
        true => ("declined_env", declined()),
        false => ("unconfirmed_env", open_env(project)?),
    };
    Some(ConfigNotice {
        code: code.to_owned(),
        key: "env".to_owned(),
        path: project.root.as_ref().map(|it| it.join(PROJECT_FILE)),
        message,
    })
}

fn setting(row: ConfigRow, caller: &Caller) -> io::Result<ConfigSetting> {
    let name = |value| -> io::Result<String> { Ok(serde_json::from_value(value)?) };
    let is_secret = row.secrecy != Secrecy::Open;
    let redacted = is_secret && row.value.is_some() && !caller.is_owner();
    Ok(ConfigSetting {
        value: match redacted {
            true => None,
            false => row.value.map(serde_json::to_value).transpose()?,
        },
        key: shown_key(&row.key, caller),
        source: row.source,
        tier: name(serde_json::to_value(row.tier)?)?,
        scope: name(serde_json::to_value(row.scope)?)?,
        merge: name(serde_json::to_value(row.merge)?)?,
        redacted,
    })
}

impl Daemon {
    /// Tells of every change to `[hub]`, for whoever keeps the connection to it.
    pub fn subscribe_hub(&self) -> watch::Receiver<u64> {
        self.config.borrow().subscribe_hub()
    }

    /// The user's own as its file has it at this moment. A mistake in that is an error, and what was read before stays
    /// in use. Elsewhere a file that has only just changed is left alone, as it may still be being written: this is for
    /// a person's request about the very settings it holds.
    pub fn reread_user_configuration(&self) -> io::Result<Arc<CompiledConfig>> {
        self.reread(None)?;
        self.configuration(None)
    }

    /// The project that a caller is in, who names a directory.
    pub fn project_for(&self, asked: &Asked, directory: &Path) -> io::Result<Project> {
        let own = self.base(asked)?.project;
        own.map_or_else(|| self.project_at(directory), Ok)
    }

    /// The project of a directory, with its configuration as the files have it now. For whoever asks, that is
    /// [`project_for`](Self::project_for).
    pub fn project_at(&self, directory: &Path) -> io::Result<Project> {
        self.project_in(resolve_project_root(directory))
    }

    /// The project with this root.
    pub fn project_in(&self, root: Option<PathBuf>) -> io::Result<Project> {
        let config = self.configuration(root.as_deref())?;
        Ok(Project::new(root, config))
    }

    /// The project that a thread began in, or none, wherever whoever asks is. Take it once for each request.
    pub fn project_of(&self, thread: &Shared) -> io::Result<Project> {
        let thread = thread.borrow();
        let state = &thread.state;
        Ok(Project {
            id: state.project.clone(),
            shared: state.project_shared,
            root: state.project_root.clone(),
            config: self.configuration(state.project_root.as_deref())?,
        })
    }

    /// The configuration for one of a project's roots, or for outside of any.
    pub fn configuration(&self, root: Option<&Path>) -> io::Result<Arc<CompiledConfig>> {
        self.with_project_env(root, self.unanswered_configuration(root)?)
    }

    /// The same, but whatever its owner has said of the project's own variables, none of them counts. **Nothing starts by this one.**
    pub fn unanswered_configuration(&self, root: Option<&Path>) -> io::Result<Arc<CompiledConfig>> {
        let config = self.config.borrow_mut().fresh(root);
        config.map_err(|problem| unusable(&problem))
    }

    /// Take in what was changed meanwhile, so that what applies at once does so even when nobody asks.
    pub fn refresh_configuration(&self) {
        for problem in self.config.borrow_mut().refresh() {
            super::daemon_log!("the configuration stays as it was: {problem}");
        }
    }

    pub async fn reload_configuration(
        &self,
        asked: &Asked,
        directory: Option<PathBuf>,
        force: bool,
        dry_run: bool,
    ) -> io::Result<ClientResponse> {
        let root = directory.as_deref().and_then(resolve_project_root);
        let root = root.as_deref();
        let before = self.config.borrow().current(root).cloned();
        // The one that has the accounts. The project's may never have been read yet.
        let user_before = self.config.borrow().current(None).cloned();
        let (generation, diff, warnings) = if dry_run {
            let new = load(&self.home.root, root, None).map_err(|it| unusable(&it))?;
            let diff = before.as_ref().map(|it| it.diff(&new));
            let generation = before.as_ref().map_or(0, |it| it.generation);
            (generation, diff.unwrap_or_default(), new.warnings)
        } else {
            let report = self.config.borrow_mut().reload(root);
            let report = report.map_err(|problem| {
                let stays = match before.is_some() {
                    true => ". The one before stays in use",
                    false => "",
                };
                error(
                    io::ErrorKind::InvalidData,
                    format!("{}{stays}", unusable(&problem)),
                )
            })?;
            (report.generation, report.diff, report.warnings)
        };
        let unconfirmed = match directory.and_then(|it| it.canonicalize().ok()) {
            Some(it) => self.review(&self.project_at(&it)?, &it)?.parts,
            None => Vec::new(),
        };
        let forced = match force {
            true => Some(self.rebuild_warm(user_before, dry_run).await?),
            false => None,
        };
        let changed = diff.changed.into_iter().map(|(tier, keys)| {
            let tier = serde_json::from_value(serde_json::to_value(tier)?)?;
            let mut keys: Vec<_> = keys.iter().map(|it| shown_key(it, &asked.caller)).collect();
            keys.dedup();
            Ok((tier, keys))
        });
        Ok(ClientResponse::ConfigReloaded(ConfigReloaded {
            generation,
            dry_run,
            changed: changed.collect::<io::Result<_>>()?,
            warnings: warnings
                .iter()
                .map(|it| notice(it, &asked.caller))
                .collect(),
            forced,
            unconfirmed: unconfirmed.iter().flat_map(PartReview::open).collect(),
        }))
    }

    /// With this root's files as they are at this moment.
    pub fn reread(&self, root: Option<&Path>) -> io::Result<()> {
        let read = self.config.borrow_mut().reload(root);
        read.map_err(|problem| unusable(&problem)).map(drop)
    }

    pub fn review_project(&self, directory: Option<PathBuf>) -> io::Result<ProjectReview> {
        let directory = directory.ok_or_else(|| invalid("no directory says which project"))?;
        let directory = directory.canonicalize()?;
        self.reread(resolve_project_root(&directory).as_deref())?;
        self.review(&self.project_at(&directory)?, &directory)
    }

    /// Have each spawn whose process runs or whose cache may be warm start by the new configuration next
    /// time. Nothing that runs is ended. One that is cold keeps its own.
    async fn rebuild_warm(
        &self,
        user_before: Option<Arc<CompiledConfig>>,
        dry_run: bool,
    ) -> io::Result<ForcedRebuild> {
        let now = now_ms();
        let user = self.configuration(None)?;
        let ttl = |config: &MeridianConfig, harness: &str| cache_ttl_ms(Some(config), harness);
        let harnesses = HarnessKind::ALL.into_iter().map(HarnessKind::name);
        // A project may set a longer one, which only its own threads are then held to below.
        let configs = self.config.borrow().all_current();
        let longest = harnesses.flat_map(|harness| {
            let each = configs.iter().chain([&user]);
            each.map(move |it| ttl(&it.effective_config, harness))
        });
        let longest = longest.max().unwrap_or(CACHE_TTL_SECONDS * 1000);
        let mut forced = ForcedRebuild {
            warning: "a rebuilt thread whose instructions or model changed may read its whole conversation \
                      again, uncached, when it next starts, which costs more"
                .to_owned(),
            ..ForcedRebuild::default()
        };
        for row in self.index.list_live(None)? {
            if row.kind == "chat" {
                forced.skipped_interactive.push(row.handle);
            }
        }
        for row in self.index.list_non_cold_headless(now, longest)? {
            // Its journal is read, so everyone else gets a turn in between.
            yield_now().await;
            let Ok(thread) = self.thread(&row.handle) else {
                continue;
            };
            let config = self.project_of(&thread).map(|it| it.config);
            let config = config.unwrap_or_else(|_| user.clone());
            let mut thread = thread.borrow_mut();
            let state = &thread.state;
            let Some(recipe) = state.process.recipe() else {
                continue;
            };
            let harness = recipe.harness.name();
            if !state.is_warm_or_live(now, ttl(&config.effective_config, harness)) {
                continue;
            }
            // Accounts are only ever the user's.
            let is_same = |name: &String| {
                let account = user.user_config.accounts.get(name);
                let was = user_before.as_ref();
                let was = was.map(|it| it.user_config.accounts.get(name));
                account.is_some_and(|it| it.harness == harness)
                    && was.is_none_or(|was| was == account)
            };
            if !recipe.account.as_ref().is_none_or(is_same) {
                forced.incompatible_identity.push(row.handle);
                continue;
            }
            if !dry_run && !state.rebuild_recipe_on_next_start {
                thread.record(vec![Fact::RecipeRebuildOnNextStart])?;
            }
            forced.marked.push(row.handle);
        }
        Ok(forced)
    }

    pub fn show_configuration(
        &self,
        caller: &Caller,
        directory: Option<PathBuf>,
        all: bool,
    ) -> io::Result<ConfigShown> {
        let root = directory.as_deref().and_then(resolve_project_root);
        let config = self.readable_configuration(root.as_deref())?;
        let harnesses: Vec<_> = match all {
            true => HarnessKind::ALL.into_iter().map(|it| it.name()).collect(),
            false => Vec::new(),
        };
        let rows = config_rows(&config, &harnesses).into_iter();
        let problem = self
            .config
            .borrow()
            .last_reload_error(root.as_deref())
            .map(ToString::to_string);
        let notices = config.warnings.iter().map(|it| notice(it, caller));
        let project = Project::new(root.clone(), config.clone());
        let mut above = root.iter().flat_map(|it| it.ancestors());
        Ok(ConfigShown {
            generation: config.generation,
            project_id: config.project_identity.as_ref().map(|it| it.id.clone()),
            mars_root: above
                .find(|it| it.join("mars.toml").is_file())
                .map(Path::to_owned),
            project_root: root,
            last_reload_error: problem,
            warnings: notices.chain(env_notice(&project)).collect(),
            settings: rows
                .map(|row| setting(row, caller))
                .collect::<io::Result<_>>()?,
        })
    }

    pub fn show_setting(
        &self,
        caller: &Caller,
        directory: Option<PathBuf>,
        key: &str,
    ) -> io::Result<ConfigSetting> {
        let root = directory.as_deref().and_then(resolve_project_root);
        let config = self.readable_configuration(root.as_deref())?;
        let row = config_row(&config, key);
        let unknown = || {
            let problem = format!("there is no setting {key}; `config show` lists them");
            error(io::ErrorKind::NotFound, problem)
        };
        setting(row.ok_or_else(unknown)?, caller)
    }

    /// For looking at only: the user's own where the project's was never right.
    fn readable_configuration(&self, root: Option<&Path>) -> io::Result<Arc<CompiledConfig>> {
        let config = self.configuration(root);
        config.or_else(|problem| self.configuration(None).map_err(|_| problem))
    }
}
