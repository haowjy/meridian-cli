//! What a start comes to, for `--dry-run`. All that a start goes through has been gone through by then, up to its first line on disk, and
//! the CLI is planned by what plans the real one: for a spawn the shim's own function.

use super::Daemon;
use super::briefing::{Given, give, opening};
use super::clearance::Cleared;
use super::launch::Texts;
use super::requests::Asked;
use super::spawn_start::{Prepared, introduction};
use super::state::Recipe;
use super::thread::Thread;
use crate::files;
use crate::shim;
use crate::wire::{ClientResponse, Task, WouldStart};
use meridian_engine::adapter::Policy;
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
            copied,
            mut warnings,
            handoff,
            ..
        }: Prepared,
        mut cleared: Cleared,
    ) -> io::Result<ClientResponse> {
        let (work_dir_name, note) =
            self.work_for(asked, &project, task, copied.as_deref(), &handoff)?;
        warnings.extend(note);
        warnings.append(&mut cleared.warnings);
        warnings.append(&mut cleared.policy_notes);
        let thread = self.dry_thread(&project.id);
        let recipe = cleared.recipe();
        let given = give(
            &project,
            &thread.handle,
            None,
            work_dir_name.as_deref(),
            recipe,
        )?;
        warnings.extend(given.warning.clone());
        let opening = opening(&thread.handle, &asked.caller, &given, &recipe.places);
        let introduction = introduction(&thread.handle, opening, copied.as_deref(), &handoff);
        let prompt = format!("{introduction}\n\n{}", task.prompt);
        let work = work_dir_name.map(|it| project.name_of_work(&it));
        let shown = self.would_start(&thread, cleared, given, project.root)?;
        Ok(ClientResponse::WouldStart(Box::new(WouldStart {
            work,
            conversation_of: copied.map(|it| it.parent),
            prompt: Some(prompt),
            warnings,
            ..shown.await?
        })))
    }

    /// The next process of this thread, by all that is known of it. The thread isn't looked at any more once this has returned.
    pub fn would_start(
        &self,
        thread: &Thread,
        cleared: Cleared,
        given: Given,
        project_root: Option<PathBuf>,
    ) -> io::Result<impl Future<Output = io::Result<WouldStart>> + use<>> {
        let (policy, changed) = (cleared.policy.clone(), cleared.instructions_changed);
        let (texts, (recipe, env)) = cleared.into_unkept();
        let launch = self.launch_by(
            thread,
            thread.next_process(),
            &thread.handle,
            &recipe,
            changed,
            env,
            given.variables,
        )?;
        let length = length_of_instructions(&recipe, &texts)?;
        // It reads the person's own files.
        let plan = spawn_blocking(move || {
            let read = |path: &Path| text_at(&texts, path);
            let (_, plan) = shim::plan(&launch, read)?;
            let args = plan.shown_args().into_iter().chain(launch.args);
            io::Result::Ok((plan.program, args.collect()))
        });
        Ok(async move {
            let plan = plan.await.map_err(io::Error::other)??;
            Ok(would_start(recipe, policy, plan, project_root, length))
        })
    }
}

/// What the recipe says of it.
pub fn would_start(
    recipe: Recipe,
    policy: Policy,
    (program, args): (PathBuf, Vec<String>),
    project_root: Option<PathBuf>,
    instructions_bytes: usize,
) -> WouldStart {
    WouldStart {
        harness: recipe.harness,
        program,
        args,
        model: recipe.model_there().map(str::to_owned),
        task_dir: recipe.places.works_in().to_owned(),
        cwd: recipe.places.cwd,
        project_root,
        agent: recipe.agent,
        effort: policy.effort,
        approval: policy.approval,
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

pub fn length_of_instructions(recipe: &Recipe, texts: &Texts) -> io::Result<usize> {
    let text = recipe.system_prompt_hash.as_ref();
    let text = text.map(|hash| texts.read(hash));
    Ok(text.transpose()?.map_or(0, |it| it.len()))
}
