//! Finds a project, reads its configuration files with the user's, and compares two readings.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use toml::{Table, Value};

use super::schema::{
    ApplyTier, ConfigProblem, ConfigWarning, FileSource, Layer, LayerInput, Merged, MeridianConfig,
    Places, ProjectIdentity, ReadBy, key_meta, merge, with_variables,
};
use crate::platform::{Identity, identity};
use crate::transport::hash;

const PROJECT_FILE: &str = "meridian.toml";
const LOCAL_FILE: &str = "meridian.local.toml";
/// An editor may still be writing a file that changed more recently.
const SETTLED: Duration = Duration::from_millis(200);

/// The nearest directory above with a `meridian.toml` or a `.git`. For a linked git worktree it is the
/// main checkout, so the worktree's own `meridian.toml` never counts.
pub fn resolve_project_root(cwd: &Path) -> Option<PathBuf> {
    place_in_project(cwd).map(|(root, _)| root)
}

/// That root, and where the directory is below it. One in a linked worktree is where it would be in the main checkout.
pub fn place_in_project(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let cwd = fs::canonicalize(cwd).ok()?;
    let checkout = cwd.ancestors().find(|at| at.join(".git").exists());
    let configured = cwd.ancestors().find(|at| at.join(PROJECT_FILE).is_file());
    // The longer of two ancestors is the nearer one.
    let nearest = checkout.max(configured)?;
    let Some((worktree, main)) = checkout.and_then(|at| Some((at, main_checkout(at)?))) else {
        return Some((
            nearest.to_owned(),
            cwd.strip_prefix(nearest).ok()?.to_owned(),
        ));
    };
    // A project in a subdirectory is that subdirectory of the main checkout, if it is one there.
    let below = nearest.strip_prefix(worktree).ok()?;
    if below.as_os_str().is_empty() || !main.join(below).join(PROJECT_FILE).is_file() {
        return Some((main, cwd.strip_prefix(worktree).ok()?.to_owned()));
    }
    Some((main.join(below), cwd.strip_prefix(nearest).ok()?.to_owned()))
}

/// Whose linked worktree this is. `None` for any other checkout, a submodule, and the worktree of a
/// bare repository, which has no main checkout.
fn main_checkout(checkout: &Path) -> Option<PathBuf> {
    let link = fs::read_to_string(checkout.join(".git")).ok()?;
    let git_dir = checkout.join(link.strip_prefix("gitdir:")?.trim());
    let common = fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = fs::canonicalize(git_dir.join(common.trim())).ok()?;
    // The repository has to know it, too: anybody can write a `.git` file that names one. A worktree that was moved is
    // known by where it was for a while.
    let known = fs::canonicalize(&git_dir).ok()?;
    let is_its_own = known.parent()? == common.join("worktrees");
    let of = fs::read_to_string(known.join("gitdir")).unwrap_or_default();
    let of = fs::canonicalize(known.join(of.trim()));
    let is_anothers =
        of.is_ok_and(|it| it.is_file() && Some(it) != fs::canonicalize(checkout.join(".git")).ok());
    if !is_its_own || is_anothers {
        return None;
    }
    let settings = fs::read_to_string(common.join("config")).unwrap_or_default();
    let is_bare = settings.lines().any(|line| {
        let setting = line.split_once('=');
        setting.is_some_and(|(name, value)| name.trim() == "bare" && value.trim() == "true")
    });
    if is_bare || common.file_name()? != ".git" {
        return None;
    }
    common.parent().map(Path::to_owned)
}

/// `project_toml_id` is the ID from the project's `meridian.toml`, and from nowhere else.
pub fn resolve_project_identity(
    project_root: &Path,
    project_toml_id: Option<&str>,
) -> ProjectIdentity {
    if let Some(id) = project_toml_id {
        return ProjectIdentity {
            id: id.to_owned(),
            shared: true,
        };
    }
    let mut id = hash(canonical(project_root).as_os_str().as_encoded_bytes());
    id.truncate(16);
    ProjectIdentity { id, shared: false }
}

pub(super) fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// See `Places::real_path`. A link to what doesn't exist could lead anywhere once it does.
fn real_path(path: &Path) -> Option<PathBuf> {
    for existing in path.ancestors() {
        match fs::canonicalize(existing) {
            Ok(real) => return Some(real.join(path.strip_prefix(existing).ok()?)),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return None,
            Err(_) if fs::symlink_metadata(existing).is_ok() => return None,
            Err(_) => {}
        }
    }
    None
}

/// Why no new configuration is in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReloadError {
    pub problems: Vec<ConfigProblem>,
}

impl fmt::Display for ReloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (at, problem) in self.problems.iter().enumerate() {
            let separator = if at == 0 { "" } else { "\n" };
            write!(f, "{separator}{problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ReloadError {}

/// One valid reading of the files, never changed afterwards.
#[derive(Debug, Clone)]
pub struct CompiledConfig {
    pub generation: u64,
    pub loaded_at: SystemTime,
    /// The user's file alone, which is what a limited caller gets.
    pub user_config: MeridianConfig,
    pub effective_config: MeridianConfig,
    /// Every key that has a value, defaults included.
    pub values: BTreeMap<String, Value>,
    pub provenance: BTreeMap<String, Vec<FileSource>>,
    pub warnings: Vec<ConfigWarning>,
    /// `None` outside any project.
    pub project_identity: Option<ProjectIdentity>,
}

/// What a newer reading changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ConfigDiff {
    pub changed: BTreeMap<ApplyTier, Vec<String>>,
    pub hub_changed: bool,
    pub idle_changed: bool,
}

impl CompiledConfig {
    /// As if there were no file.
    pub fn defaults() -> Self {
        compile(&[], None, 0).expect("the defaults are valid")
    }

    /// With the `MERIDIAN_*` variables that whoever asks has set. Only for the one request: the daemon keeps
    /// what the files say.
    pub fn with_variables(
        self: Arc<Self>,
        read_by: ReadBy,
        is_owner: bool,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Result<Arc<Self>, ReloadError> {
        let read = with_variables(&self.values, read_by, is_owner, variable);
        let read = read.map_err(|problem| ReloadError {
            problems: vec![problem],
        })?;
        Ok(match read {
            None => self,
            Some((effective_config, values)) => Arc::new(Self {
                effective_config,
                values,
                ..Self::clone(&self)
            }),
        })
    }

    pub fn diff(&self, newer: &Self) -> ConfigDiff {
        let mut diff = ConfigDiff::default();
        let keys: BTreeSet<_> = self.values.keys().chain(newer.values.keys()).collect();
        for key in keys {
            if self.values.get(key) == newer.values.get(key) {
                continue;
            }
            let Some((_, meta)) = key_meta(key) else {
                continue;
            };
            diff.hub_changed |= meta.key.starts_with("hub.");
            diff.idle_changed |=
                meta.key.starts_with("idle.") || meta.key.starts_with("harness.<id>.idle.");
            diff.changed.entry(meta.tier).or_default().push(key.clone());
        }
        diff
    }
}

/// The files as they were when they were read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileFingerprints(Vec<(PathBuf, Option<Fingerprint>)>);

/// When the file changed, its size, and which one it is: an editor may put another of the same size in its
/// place before the clock of the file system has moved on.
type Fingerprint = (SystemTime, u64, Option<Identity>);

impl FileFingerprints {
    /// Whether a file is another by now, and has been for long enough to be complete.
    pub fn have_changed(&self) -> bool {
        self.0.iter().any(|(path, before)| {
            let now = fs::metadata(path).ok();
            if now.as_ref().and_then(|it| fingerprint(path, it)) == *before {
                return false;
            }
            // A file that is gone, perhaps only until its editor puts the new one there, went when
            // its directory changed.
            let changed = now.or_else(|| fs::metadata(path.parent()?).ok());
            let age = changed.and_then(|file| file.modified().ok()?.elapsed().ok());
            age.is_none_or(|age| age >= SETTLED)
        })
    }
}

fn fingerprint(path: &Path, file: &fs::Metadata) -> Option<Fingerprint> {
    Some((file.modified().ok()?, file.len(), identity(path).ok()))
}

/// Read `config.toml` in Meridian's home, then the project's files, then the one `--config` names.
pub fn load(
    home: &Path,
    project_root: Option<&Path>,
    request: Option<&Path>,
) -> Result<CompiledConfig, ReloadError> {
    load_with_files(home, project_root, request, 0).1
}

/// The files come back even when they are wrong, so that they are read again only once they change.
pub(super) fn load_with_files(
    home: &Path,
    project_root: Option<&Path>,
    request: Option<&Path>,
    generation: u64,
) -> (FileFingerprints, Result<CompiledConfig, ReloadError>) {
    let project_root = project_root.map(canonical);
    let project = project_root.iter().flat_map(|root| {
        [
            (Layer::Project, root.join(PROJECT_FILE)),
            (Layer::Local, root.join(LOCAL_FILE)),
        ]
    });
    let files = [(Layer::User, home.join("config.toml"))]
        .into_iter()
        .chain(project)
        .chain(request.map(|path| (Layer::Request, path.to_owned())));

    let mut fingerprints = FileFingerprints::default();
    let mut layers = Vec::new();
    let mut problems = Vec::new();
    for (layer, path) in files {
        // Looked at before it is read: a change in between is then seen later.
        let found = fs::metadata(&path);
        let seen = found.as_ref().ok().and_then(|it| fingerprint(&path, it));
        fingerprints.0.push((path.clone(), seen));
        match read(&path, found, layer == Layer::Request) {
            Ok(None) => {}
            Ok(Some(table)) => layers.push(LayerInput {
                source: FileSource {
                    layer,
                    path: Some(path),
                },
                table,
            }),
            Err(message) => problems.push(ConfigProblem {
                key: String::new(),
                path: Some(path),
                message,
            }),
        }
    }
    if !problems.is_empty() {
        return (fingerprints, Err(ReloadError { problems }));
    }
    let compiled = compile(&layers, project_root.as_deref(), generation);
    let compiled = compiled.map_err(|problems| ReloadError { problems });
    (fingerprints, compiled)
}

fn read(
    path: &Path,
    found: io::Result<fs::Metadata>,
    must_exist: bool,
) -> Result<Option<Table>, String> {
    match found {
        // Opening a pipe would wait for its writer, and everything with it.
        Ok(file) if !file.is_file() => return Err("isn't a file".into()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound && !must_exist => return Ok(None),
        Err(error) => return Err(error.to_string()),
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !must_exist => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    text.parse().map(Some).map_err(|error: toml::de::Error| {
        // The error's own text quotes the line, which may hold a secret.
        let before = error.span().and_then(|span| text.get(..span.start));
        let line = before.map_or(1, |before| before.matches('\n').count() + 1);
        format!(
            "line {line}: {}",
            error.message().trim().replace('\n', ", ")
        )
    })
}

fn compile(
    layers: &[LayerInput],
    project_root: Option<&Path>,
    generation: u64,
) -> Result<CompiledConfig, Vec<ConfigProblem>> {
    let os_home = std::env::home_dir();
    let places = Places {
        project_root,
        os_home: os_home.as_deref(),
        real_path: &real_path,
    };
    let Merged {
        config,
        values,
        provenance,
        warnings,
    } = merge(layers, &places)?;
    let user = layers
        .iter()
        .filter(|layer| layer.source.layer == Layer::User);
    let user = merge(&user.cloned().collect::<Vec<_>>(), &places)?;
    let project_identity =
        project_root.map(|root| resolve_project_identity(root, config.project.id.as_deref()));
    Ok(CompiledConfig {
        generation,
        loaded_at: SystemTime::now(),
        user_config: user.config,
        effective_config: config,
        values,
        provenance,
        warnings,
        project_identity,
    })
}
