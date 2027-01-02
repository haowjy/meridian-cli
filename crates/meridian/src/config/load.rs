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
    ApplyTier, ConfigProblem, ConfigWarning, ContextPlace, FileSource, Layer, LayerInput, Merged,
    MeridianConfig, PathWords, Places, ProjectIdentity, RESERVED, ReadBy, key_meta, merge,
    place_context, render_key, with_variables,
};
use crate::files;
use crate::git::{Linked, PROJECT_FILE, bytes, is_checkout, root_around, tracks};
use crate::platform::{Identity, identity};
use crate::transport::{hash, resolved};
use meridian_engine::plain_path;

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
    let nearest = root_around(&cwd)?;
    let checkout = nearest.ancestors().find(|at| is_checkout(at));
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
    let linked = Linked::read(checkout)?;
    // One that was moved is known by where it was for a while, and is still that repository's.
    if linked.registered.is_some() && !linked.is_registered_at(checkout) {
        return None;
    }
    let common = linked.common;
    // A name in it may be in any encoding.
    let settings = bytes(&common.join("config")).unwrap_or_default();
    let settings = String::from_utf8_lossy(&settings);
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
    ProjectIdentity {
        id: id_of_folder(&canonical(project_root)),
        shared: false,
    }
}

/// Whether a project's ID is one that its own `meridian.toml` gave it.
pub fn is_shared_project(id: &str) -> bool {
    !id.starts_with(RESERVED)
}

/// What a project without an ID of its own is called, by the real path of its folder: `adhoc.<name>.<hash>`. Python Meridian
/// calls it the same (`_adhoc_project_id` in `project_identity.py`), so this changes only together with that.
fn id_of_folder(root: &Path) -> String {
    const LONGEST: usize = 24;
    let root = plain_path(root);
    let mut path = root.as_os_str().as_encoded_bytes().to_owned();
    if cfg!(windows) {
        path.iter_mut()
            .filter(|it| **it == b'\\')
            .for_each(|it| *it = b'/');
    }
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_lowercase();
    let words = name.split(|it: char| !matches!(it, 'a'..='z' | '0'..='9'));
    let words: Vec<_> = words.filter(|it| !it.is_empty()).collect();
    let mut name = words.join("-");
    name.truncate(LONGEST);
    let name = match name.trim_end_matches('-') {
        "" => "root",
        name => name,
    };
    format!("{RESERVED}{name}.{}", &hash(path)[..12])
}

pub(super) fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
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
    /// The user's file alone, which is what an agent on another machine gets.
    pub user_config: MeridianConfig,
    pub effective_config: MeridianConfig,
    /// Every key that has a value, defaults included.
    pub values: BTreeMap<String, Value>,
    pub provenance: BTreeMap<String, Vec<FileSource>>,
    pub warnings: Vec<ConfigWarning>,
    /// `None` outside any project.
    pub project_identity: Option<ProjectIdentity>,
    /// What needs the owner's agreement: the project's variables by name, and its folders' paths by `workspace.<name>` and
    /// `context.<name>`. Contexts are also in the merged settings; `Contexts::get` checks [`lets_into`](Self::lets_into) before using them.
    pub project_env: BTreeMap<String, String>,
    pub project_folders: BTreeMap<String, String>,
    /// What the project's owner has said of these, if anything.
    pub project_agreed: Option<bool>,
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

    /// The owner's answer to whether the project's own variables and folders count. With a yes they come before the user's and behind those
    /// of its `meridian.local.toml`. Of a context only the answer matters ([`Self::lets_into`]).
    pub fn answered(&mut self, counts: bool) {
        self.project_agreed = Some(counts);
        if !counts {
            return;
        }
        for (name, value) in self.project_env.clone() {
            if self.takes_from_project(&["env", &name], &value) {
                self.effective_config.env.insert(name, value);
            }
        }
        for (name, path) in self.project_folders.clone() {
            let Some(name) = name.strip_prefix("workspace.") else {
                continue;
            };
            if self.takes_from_project(&["workspace", name, "path"], &path) {
                let folder = self.effective_config.workspace.entry(name.to_owned());
                folder.or_default().path = Some(path.into());
            }
        }
    }

    /// Whether this context counts for the project.
    pub fn lets_into(&self, context: &str) -> bool {
        let is_asked_about = self
            .project_folders
            .contains_key(&format!("context.{context}"));
        !is_asked_about || self.project_agreed == Some(true)
    }

    /// Unless the `meridian.local.toml` beside it has another.
    fn takes_from_project(&mut self, key: &[&str], value: &str) -> bool {
        let key: Vec<_> = key.iter().map(|it| (*it).to_owned()).collect();
        let key = render_key(&key);
        let sources = self.provenance.get(&key).into_iter().flatten();
        if sources.into_iter().any(|it| it.layer == Layer::Local) {
            return false;
        }
        let source = FileSource {
            layer: Layer::Project,
            path: None,
        };
        self.provenance.insert(key.clone(), vec![source]);
        self.values.insert(key, value.into());
        true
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
    let mut ignored = Vec::new();
    for (layer, path) in files {
        // Looked at before it is read: a change in between is then seen later.
        let found = fs::metadata(&path).ok();
        let seen = found.and_then(|it| fingerprint(&path, &it));
        let is_there = seen.is_some();
        fingerprints.0.push((path.clone(), seen));
        if layer == Layer::Local
            && is_there
            && let Some(message) = why_not_local(&path)
        {
            ignored.push(ConfigWarning {
                code: "ignored_tracked_local",
                key: String::new(),
                path: Some(path),
                message,
            });
            continue;
        }
        match read(&path, layer == Layer::Request) {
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
    let compiled = compiled.map(|mut it| {
        it.warnings.extend(ignored);
        it
    });
    (fingerprints, compiled)
}

/// Why this machine's own file isn't that. One that a repository brings is written by whoever writes that.
fn why_not_local(path: &Path) -> Option<String> {
    let how = format!(
        "all of it is ignored. If it is yours, run `git rm --cached {LOCAL_FILE}` and name it in .gitignore, or move what it says to \
         your own config.toml. Then run `meridian-next config reload`"
    );
    match tracks(path) {
        Ok(false) => None,
        Ok(true) => Some(format!(
            "git tracks this file, so whoever writes the repository decides what is in it: {how}"
        )),
        Err(why) => Some(format!(
            "git can't say whether it tracks this file ({why}), so {how}"
        )),
    }
}

/// The project's are an agent's to write.
fn read(path: &Path, must_exist: bool) -> Result<Option<Table>, String> {
    let text = match files::read(path) {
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
    };
    let Merged {
        config,
        values,
        provenance,
        warnings,
        project_env,
        mut project_folders,
    } = merge(layers, &places)?;
    if let Some(root) = project_root {
        let real_root = canonical(root);
        for (name, context) in &config.context {
            if context.clone_remote().is_some() {
                continue;
            }
            let outside: Vec<String> = [("path", &context.path), ("archive", &context.archive)]
                .into_iter()
                .filter_map(|(field, written)| {
                    let written = written.as_deref()?;
                    let key = format!("context.{name}.{field}");
                    let from_project = provenance
                        .get(&key)
                        .and_then(|it| it.last())
                        .is_some_and(|it| it.layer == Layer::Project);
                    if !from_project {
                        return None;
                    }
                    let place =
                        place_context(written, false, false, Some(root), &PathWords::default())
                            .ok()?;
                    let ContextPlace::InProject(joined) = place else {
                        return None;
                    };
                    let real = resolved(&joined).ok()?;
                    (!real.starts_with(&real_root))
                        .then(|| plain_path(&real).display().to_string())
                })
                .collect();
            if !outside.is_empty() {
                project_folders.insert(format!("context.{name}"), outside.join(" and "));
            }
        }
    }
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
        project_env,
        project_folders,
        project_agreed: None,
    })
}
