//! The configuration the daemon works with: one valid reading for each project, replaced only by
//! another valid one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::watch;
use toml::Value;

use super::load::{
    CompiledConfig, ConfigDiff, FileFingerprints, ReloadError, canonical, load_with_files,
};
use super::schema::{
    ApplyTier, ConfigKeyMeta, ConfigScope, ConfigWarning, KEY_CATALOG, Layer, MergeOp, Secrecy,
    key_meta,
};

/// What a valid reload did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReloadReport {
    pub generation: u64,
    /// Empty for the first reading, as nothing was in use before it.
    pub diff: ConfigDiff,
    pub warnings: Vec<ConfigWarning>,
}

#[derive(Debug, Default)]
struct Snapshot {
    /// The last valid reading. `None` until there has been one.
    current: Option<Arc<CompiledConfig>>,
    last_reload_error: Option<ReloadError>,
    files: FileFingerprints,
}

/// `None` as a project root means the user's configuration alone.
#[derive(Debug)]
pub struct ConfigStore {
    home: PathBuf,
    snapshots: BTreeMap<Option<PathBuf>, Snapshot>,
    generation: u64,
    hub_watch: watch::Sender<u64>,
}

impl ConfigStore {
    /// `home` is Meridian's own. Nothing is read yet.
    pub fn new(home: &Path) -> Self {
        Self {
            home: home.to_owned(),
            snapshots: BTreeMap::new(),
            generation: 0,
            hub_watch: watch::Sender::new(0),
        }
    }

    /// Counts the changes to `[hub]`. Read the keys from `current(None)`.
    pub fn subscribe_hub(&self) -> watch::Receiver<u64> {
        self.hub_watch.subscribe()
    }

    pub fn current(&self, project_root: Option<&Path>) -> Option<&Arc<CompiledConfig>> {
        self.snapshot(project_root)?.current.as_ref()
    }

    /// Every project's, and the user's own.
    pub fn all_current(&self) -> Vec<Arc<CompiledConfig>> {
        let snapshots = self.snapshots.values();
        snapshots.filter_map(|it| it.current.clone()).collect()
    }

    /// Why the files as they are now aren't in use.
    pub fn last_reload_error(&self, project_root: Option<&Path>) -> Option<&ReloadError> {
        self.snapshot(project_root)?.last_reload_error.as_ref()
    }

    fn snapshot(&self, project_root: Option<&Path>) -> Option<&Snapshot> {
        self.snapshots.get(&project_root.map(canonical))
    }

    /// Whether `reload` would read something new. It only looks at which files they are,
    /// their times and sizes, and says no for the first 200 ms after a change.
    pub fn check_changed(&self, project_root: Option<&Path>) -> bool {
        let snapshot = self.snapshot(project_root);
        snapshot.is_none_or(|snapshot| snapshot.files.have_changed())
    }

    /// The configuration as the files have it now, read again only if they changed. While they are wrong it
    /// stays the last valid one, and it is an error only where there never was one.
    pub fn fresh(
        &mut self,
        project_root: Option<&Path>,
    ) -> Result<Arc<CompiledConfig>, ReloadError> {
        for root in [None, project_root] {
            if self.check_changed(root) {
                // Kept in the snapshot, where whoever asks for the configuration is told.
                let _ = self.reload_one(root.map(canonical));
            }
        }
        let snapshot = self.snapshot(project_root);
        let current = snapshot.and_then(|it| it.current.clone());
        current.ok_or_else(|| {
            let error = snapshot.and_then(|it| it.last_reload_error.clone());
            error.unwrap_or(ReloadError {
                problems: Vec::new(),
            })
        })
    }

    /// Read again whichever of the files in use have changed, and return what is wrong with them.
    pub fn refresh(&mut self) -> Vec<ReloadError> {
        let snapshots = self.snapshots.iter();
        let changed = snapshots.filter(|(_, it)| it.files.have_changed());
        let changed: Vec<_> = changed.map(|(root, _)| root.clone()).collect();
        let read = changed.into_iter().map(|root| self.reload_one(root));
        read.filter_map(Result::err).collect()
    }

    /// Read the files again. The user's own configuration is always renewed too, and stays so when
    /// it is the project's that is wrong. Other projects keep theirs until they are reloaded.
    pub fn reload(&mut self, project_root: Option<&Path>) -> Result<ReloadReport, ReloadError> {
        let user = self.reload_one(None);
        match project_root {
            Some(root) => self.reload_one(Some(canonical(root))),
            None => user,
        }
    }

    fn reload_one(&mut self, project_root: Option<PathBuf>) -> Result<ReloadReport, ReloadError> {
        let generation = self.generation + 1;
        let (files, read) = load_with_files(&self.home, project_root.as_deref(), None, generation);
        let is_user = project_root.is_none();
        let snapshot = self.snapshots.entry(project_root).or_default();
        snapshot.files = files;
        let compiled = match read {
            Ok(compiled) => compiled,
            Err(error) => {
                snapshot.last_reload_error = Some(error.clone());
                return Err(error);
            }
        };
        self.generation = generation;
        let before = snapshot.current.as_ref();
        let diff = before.map(|before| before.diff(&compiled));
        // `[hub]` is only ever the user's, so one of the snapshots is enough to watch. Of a first
        // reading, all that isn't a default is news.
        let hub_changed = diff
            .as_ref()
            .map_or_else(|| sets_hub(&compiled), |diff| diff.hub_changed);
        let report = ReloadReport {
            generation,
            diff: diff.unwrap_or_default(),
            warnings: compiled.warnings.clone(),
        };
        snapshot.current = Some(Arc::new(compiled));
        snapshot.last_reload_error = None;
        if is_user && hub_changed {
            self.hub_watch.send_modify(|changes| *changes += 1);
        }
        Ok(report)
    }
}

fn sets_hub(config: &CompiledConfig) -> bool {
    let mut keys = config.provenance.iter();
    keys.any(|(key, sources)| key.starts_with("hub.") && sources[0].layer != Layer::Default)
}

/// One line of `config show`, and what `config get` answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigRow {
    pub key: String,
    /// `None` when it isn't set and has no default.
    pub value: Option<Value>,
    /// The layers it comes from, lowest first.
    pub source: String,
    pub tier: ApplyTier,
    pub scope: ConfigScope,
    pub merge: MergeOp,
    pub secrecy: Secrecy,
}

/// Every key without a name in it, and each named one that a file sets. For the harnesses in `expand`
/// also their `[harness.<id>.idle]` as it works out, whether set or not.
pub fn config_rows(config: &CompiledConfig, expand: &[&str]) -> Vec<ConfigRow> {
    let mut rows = BTreeMap::new();
    for meta in KEY_CATALOG.iter().filter(|meta| !meta.key.contains('<')) {
        rows.insert(meta.key.to_owned(), row(config, meta.key.to_owned(), meta));
    }
    for (key, sources) in &config.provenance {
        let is_default = sources.iter().all(|source| source.layer == Layer::Default);
        if !is_default && let Some((_, meta)) = key_meta(key) {
            rows.insert(key.clone(), row(config, key.clone(), meta));
        }
    }
    for harness in expand {
        for meta in KEY_CATALOG {
            let Some(field) = meta.key.strip_prefix("harness.<id>.idle.") else {
                continue;
            };
            let key = format!("harness.{harness}.idle.{field}");
            rows.insert(key.clone(), row(config, key, meta));
        }
    }
    rows.into_values().collect()
}

/// `None` when there is no such key. An older name finds the present one.
pub fn config_row(config: &CompiledConfig, key: &str) -> Option<ConfigRow> {
    let (key, meta) = key_meta(key)?;
    Some(row(config, key, meta))
}

fn row(config: &CompiledConfig, key: String, meta: &ConfigKeyMeta) -> ConfigRow {
    let sources = config.provenance.get(&key).map(Vec::as_slice);
    let names = sources.unwrap_or_default().iter();
    let names: Vec<_> = names.map(|source| source.layer.name()).collect();
    let mut value = config.values.get(&key).cloned();
    let mut source = match names.is_empty() {
        true => Layer::Default.name().to_owned(),
        false => names.join(", "),
    };
    // A harness has what it leaves out from `[idle]`.
    if value.is_none()
        && let Some(field) = meta.key.strip_prefix("harness.<id>.idle.")
    {
        source = format!("idle.{field}");
        value = config.values.get(&source).cloned();
    }
    ConfigRow {
        value,
        source,
        key,
        tier: meta.tier,
        scope: meta.scope,
        merge: meta.merge,
        secrecy: meta.secrecy,
    }
}
