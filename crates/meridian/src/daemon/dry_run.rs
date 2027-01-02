//! What a start comes to, for `--dry-run`. All that a start goes through has been gone through by then, up to its first line on disk, and
//! the CLI is planned by what plans the real one: for a spawn the shim's own function.

use super::Daemon;
use super::clearance::Cleared;
use super::launch::Texts;
use super::requests::Asked;
use super::spawn_start::{Prepared, Source};
use super::state::Recipe;
use crate::files;
use crate::shim;
use crate::wire::{ClientResponse, ShimLaunch, Task, WouldStart};
use std::io;
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;

impl Daemon {
    pub async fn spawn_to_be(
        &self,
        asked: &Asked,
        task: &Task,
        Prepared {
            project,
            source,
            mut warnings,
            handoff,
            ..
        }: Prepared,
        mut cleared: Cleared,
    ) -> io::Result<ClientResponse> {
        let work = self.work_of(asked, task.work.clone())?;
        let work_dir_name = work.or_else(|| handoff.work());
        warnings.append(&mut cleared.warnings);
        warnings.append(&mut cleared.policy_notes);
        let thread = self.dry_thread(&project.id);
        let copied = match source {
            Source::Copy(copied) => Some(copied),
            Source::New(..) => None,
        };
        let introduction = match &copied {
            Some(copied) => Some(copied.introduction(&thread.handle, &asked.caller)),
            None => handoff.introduction(),
        };
        let prompt = match introduction {
            Some(notice) => format!("{notice}\n\n{}", task.prompt),
            None => task.prompt.clone(),
        };
        let root = cleared.root.clone();
        let (policy, changed) = (cleared.policy.clone(), cleared.instructions_changed);
        let (texts, (recipe, env)) = cleared.into_unkept();
        let launch = self.launch_by(&thread, 1, &thread.handle, &recipe, env, root.as_deref())?;
        let launch = ShimLaunch {
            instructions_changed: changed,
            ..launch
        };
        let length = length_of_instructions(&recipe, &texts, thread.inputs())?;
        // It reads the person's own files.
        let plan = spawn_blocking(move || {
            let read = |path: &Path| text_at(&texts, path);
            let (_, plan) = shim::plan(&launch, read)?;
            let args = plan.shown_args().into_iter().chain(launch.args);
            io::Result::Ok((plan.program, args.collect()))
        });
        let (program, args) = plan.await.map_err(io::Error::other)??;
        Ok(ClientResponse::WouldStart(Box::new(WouldStart {
            work: work_dir_name,
            conversation_of: copied.map(|it| it.parent),
            prompt: Some(prompt),
            warnings,
            effort: policy.effort,
            approval: policy.approval,
            ..would_start(recipe, (program, args), root, length)
        })))
    }
}

/// What the recipe says of it.
pub fn would_start(
    recipe: Recipe,
    (program, args): (PathBuf, Vec<String>),
    project_root: Option<PathBuf>,
    instructions_bytes: usize,
) -> WouldStart {
    WouldStart {
        harness: recipe.harness,
        program,
        args,
        model: recipe.model_there().map(str::to_owned),
        cwd: recipe.places.cwd,
        task_dir: recipe.places.task_dir,
        project_root,
        agent: recipe.agent,
        effort: None,
        approval: recipe.limits.approval,
        may_spawn: recipe.limits.may_spawn,
        work: None,
        conversation_of: None,
        prompt: None,
        instructions_bytes,
        warnings: Vec::new(),
    }
}

/// A launch's own text, or one that an earlier launch has kept there.
fn text_at(texts: &Texts, path: &Path) -> io::Result<String> {
    let name = path.file_name().and_then(|it| it.to_str());
    match name.and_then(|it| texts.named(it)) {
        Some(text) => Ok(text.clone()),
        None => files::read(path),
    }
}

pub fn length_of_instructions(recipe: &Recipe, texts: &Texts, inputs: &Path) -> io::Result<usize> {
    let text = recipe.system_prompt_hash.as_ref();
    let text = text.map(|hash| text_at(texts, &inputs.join(hash)));
    Ok(text.transpose()?.map_or(0, |it| it.len()))
}
