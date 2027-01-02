//! Lists of threads, from the index alone: none reads a journal, so they take no longer for a long history.

use super::Daemon;
use super::index::{SpawnListFilter, ThreadRow};
use super::requests::{Asked, invalid};
use super::settings::cache_ttl_ms;
use super::state::Debt;
use crate::config::load::CompiledConfig;
use crate::machine;
use crate::wire::{IdleSummary, SpawnView, Status, ThreadList, ThreadSummary, now_ms, utc};
use crate::works::{Item, Works};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The one project to list, or all of them.
pub struct Scope {
    pub id: Option<String>,
    /// It is the same on every machine.
    pub shared: bool,
    name: Option<String>,
    /// Its work items, where it is here.
    works: Option<Works>,
}

/// What `spawn list` asks for.
pub struct Listing {
    pub view: Option<SpawnView>,
    pub limit: usize,
    pub global: bool,
    pub work: Option<String>,
    pub status: Option<String>,
    pub chats: bool,
}

fn name_of(root: &Path) -> Option<String> {
    Some(root.file_name()?.to_string_lossy().into_owned())
}

impl Daemon {
    /// An ID names it, else a directory in it. Outside of any project all are listed.
    pub fn scope(
        &self,
        asked: &Asked,
        project: Option<String>,
        directory: Option<PathBuf>,
        global: bool,
    ) -> io::Result<Scope> {
        let all = Scope {
            id: None,
            shared: false,
            name: None,
            works: None,
        };
        if global {
            return Ok(all);
        }
        if project.is_some() {
            return Ok(Scope { id: project, ..all });
        }
        let Some(directory) = directory else {
            return Ok(all);
        };
        let project = self.project_for(asked, &directory)?;
        let works = project.works().ok();
        Ok(match project.root {
            Some(root) => Scope {
                id: Some(project.id),
                shared: project.shared,
                name: name_of(&root),
                works,
            },
            None => all,
        })
    }

    /// Those on the machines that are wanted, by their IDs. This one has none.
    pub fn list_live(
        &self,
        scope: &Scope,
        is_wanted: impl Fn(Option<&str>) -> bool,
    ) -> io::Result<ThreadList> {
        let mut rows = self.index.list_live(scope.id.as_deref())?;
        rows.retain(|it| is_wanted(it.machine.as_deref()));
        Ok(self.thread_list(scope, rows, None))
    }

    pub fn list_spawns(&self, scope: Scope, listing: Listing) -> io::Result<ThreadList> {
        let Listing {
            view,
            limit,
            global,
            work,
            status,
            chats,
        } = listing;
        if global && view == Some(SpawnView::Recent) {
            return Err(invalid(
                "the recent view is of one project; --global goes with --view active or --view all",
            ));
        }
        if limit == 0 {
            return Err(invalid("--limit is at least 1"));
        }
        // Python Meridian's word for it.
        let status = status.map(|it| match it.as_str() {
            "succeeded" => "ok".to_owned(),
            _ => it,
        });
        let is_known = |it: &String| serde_json::from_value::<Status>(json!(it)).is_ok();
        if let Some(status) = status.as_ref().filter(|it| !is_known(it)) {
            return Err(invalid(format!(
                "no spawn has the status {status:?}; it is starting, running, waiting, cancelling, ok, \
                 failed or cancelled"
            )));
        }
        let view = view.unwrap_or(match global && status.is_none() {
            true => SpawnView::Active,
            false => SpawnView::Recent,
        });
        let item = match (&work, &scope.works) {
            (Some(word), Some(works)) => works.find(word)?,
            _ => None,
        };
        let work = match &item {
            Some(item) => Some(json!(item.names().collect::<Vec<_>>())),
            None => work.map(|it| json!([it])),
        };
        let work = work.map(|it| it.to_string());
        let (rows, count) = self.index.list_spawns(SpawnListFilter {
            project: scope.id.as_deref(),
            view,
            status: status.as_deref(),
            work_dir_names: work.as_deref(),
            limit,
            chats,
        })?;
        Ok(self.thread_list(&scope, rows, Some(count)))
    }

    /// Which spawns whoever asks was given a report of, of which nobody can tell whether it arrived.
    pub fn mark_unsure(&self, asked: &Asked, list: &mut ThreadList) {
        for row in &mut list.threads {
            let is_of = |it: &Debt| it.spawn == row.handle;
            row.may_not_have_arrived = self.is_unsure_of(&asked.caller, is_of);
        }
    }

    fn said_seconds_ago(&self, handle: &str) -> Option<u64> {
        let threads = self.threads.borrow();
        let thread = threads.get(handle)?.borrow();
        thread.said.as_ref().map(|it| it.at.elapsed().as_secs())
    }

    /// What the work item of each is called now. Of each item one small file is read, however many threads it has;
    /// if a folder is gone or renamed, all items of that project are scanned at most once.
    pub fn names_of_works<'a>(
        &self,
        rows: impl IntoIterator<Item = &'a ThreadRow>,
    ) -> HashMap<WorkOf, String> {
        let mut works: HashMap<_, (Option<Works>, Option<Vec<Item>>)> = HashMap::new();
        let mut names = HashMap::new();
        for row in rows {
            let of = work_of(row);
            let (project, root, Some(folder)) = &of else {
                continue;
            };
            if names.contains_key(&of) {
                continue;
            }
            let of_project = (project.clone(), root.clone());
            let (store, all) = works.entry(of_project).or_insert_with(|| {
                let root = root.as_ref().map(PathBuf::from);
                let project = self.project_known(project.clone(), false, root).ok();
                (project.and_then(|it| it.works().ok()), None)
            });
            let name = match store {
                Some(store) => match store.at_folder(folder).ok().flatten() {
                    Some(item) => item.name().to_owned(),
                    None => {
                        let items = all.get_or_insert_with(|| store.all().0);
                        items
                            .iter()
                            .find(|it| it.names().any(|n| n == folder))
                            .map_or_else(|| folder.clone(), |it| it.name().to_owned())
                    }
                },
                None => folder.clone(),
            };
            names.insert(of, name);
        }
        names
    }

    fn thread_list(&self, scope: &Scope, rows: Vec<ThreadRow>, count: Option<usize>) -> ThreadList {
        let now = now_ms();
        let works = self.names_of_works(&rows);
        let configs = self.config.borrow();
        let mut known: HashMap<Option<String>, Option<&Arc<CompiledConfig>>> = HashMap::new();
        let count = count.unwrap_or(rows.len());
        // Only its ID was given, by another machine.
        let name = scope.name.clone().or_else(|| {
            let root = rows.first()?.project_root.as_deref()?;
            name_of(Path::new(root))
        });
        let truncated = count > rows.len();
        let threads = rows.into_iter().map(|row| {
            // As last read: a list looks at no project's files.
            let config = known.entry(row.project_root.clone()).or_insert_with(|| {
                let root = row.project_root.as_deref().map(Path::new);
                configs.current(root).or_else(|| configs.current(None))
            });
            let config = config.map(|it| &it.effective_config);
            let ttl_ms = cache_ttl_ms(config, row.harness.as_deref().unwrap_or_default());
            let work = works.get(&work_of(&row)).cloned();
            ThreadSummary {
                work_id: work.or_else(|| row.work_dir_name.clone()),
                ..summarize(row, ttl_ms, now)
            }
        });
        let mut threads: Vec<_> = threads.collect();
        let mut names = HashMap::new();
        let mut silences = BTreeMap::new();
        for thread in &mut threads {
            if let Some(id) = thread
                .machine
                .clone()
                .filter(|_| thread.duration_secs.is_none())
            {
                thread.cache_age_seconds = self.said_seconds_ago(&thread.handle);
                let silence = silences.entry(id);
                let silence = silence.or_insert_with_key(|id| self.silence(id));
                thread.unreachable = silence.is_some();
            }
            // The other ID is named for whoever asked (`name_threads`).
            if let Some(id) = &mut thread.machine {
                let name = names.entry(id.clone());
                let name = name.or_insert_with(|| self.machine_name(id));
                id.clone_from(name);
            }
        }
        let mut problems: Vec<_> = silences.into_values().flatten().collect();
        // That the hub can't be reached is one problem, however many machines are behind it.
        problems.dedup();
        ThreadList {
            threads,
            machine: machine::name(&self.home),
            project_name: name.filter(|_| scope.id.is_some()),
            project_id: scope.id.clone(),
            total_count: truncated.then_some(count),
            truncated,
            problems,
            ..ThreadList::default()
        }
    }
}

/// Its project, that one's root, and the folder of its work item there.
pub type WorkOf = (String, Option<String>, Option<String>);

pub fn work_of(row: &ThreadRow) -> WorkOf {
    (
        row.project.clone(),
        row.project_root.clone(),
        row.work_dir_name.clone(),
    )
}

fn summarize(row: ThreadRow, ttl_ms: u64, now: u64) -> ThreadSummary {
    let seconds = |ms: u64| ms as f64 / 1000.0;
    let is_chat = row.kind == "chat";
    let took = |end: Option<u64>| Some(end?.saturating_sub(row.started_at?));
    // Since when one elsewhere has nothing to do, its machine doesn't say.
    let is_at_rest = !row.waiting_permission
        && (row.machine.is_none() || !row.alive)
        && (row.status == "waiting" || !row.alive && !is_chat && row.ended_at.is_some());
    let resting = is_at_rest.then(|| row.ended_at.unwrap_or(row.updated_at));
    let idle = row.idle_since_ms.or(resting).map(|since| {
        let until = row
            .cache_deadline_ms
            .unwrap_or(since.saturating_add(ttl_ms));
        IdleSummary {
            since: utc(since),
            seconds: now.saturating_sub(since) / 1000,
            warm_until: utc(until),
            warm: until > now,
            ttl_estimated: row.cache_deadline_ms.is_none(),
        }
    });
    let root = row.project_root.as_deref().map(Path::new);
    ThreadSummary {
        spawn_id: (!is_chat).then(|| row.handle.clone()),
        chat_id: is_chat.then(|| row.handle.clone()),
        kind: row.kind,
        idle,
        waiting_permission: row.waiting_permission,
        may_not_have_arrived: false,
        chat_reports: None,
        harness: row.harness,
        agent: row.agent,
        model: row.model,
        work_id: None,
        desc: row.description,
        parent: row.parent,
        forked_from: row.forked_from,
        project_name: root.and_then(name_of),
        project_id: row.project,
        project_shared: row.project_shared,
        duration_secs: took(row.ended_at).map(seconds),
        elapsed_secs: took(row.ended_at.or(Some(now))).map(seconds),
        project_root: row.project_root.map(Into::into),
        task_dir: row.task_dir.map(Into::into),
        cwd: row.cwd.map(Into::into),
        terminal: row.terminal_label,
        created_at: utc(row.created_at),
        updated_at: utc(row.updated_at),
        handle: row.handle,
        status: row.status,
        // Its ID, for whoever knows the names.
        machine: row.machine,
        started_for: row.started_for,
        start: row.start,
        unreachable: false,
        cache_age_seconds: None,
        machine_presence: None,
    }
}
