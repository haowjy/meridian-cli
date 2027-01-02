//! What a start comes to, for `--dry-run`. All that a start goes through has been gone through by then, up to its first line on disk, and
//! the CLI is planned by what plans the real one: for a spawn the shim's own function.

use super::Daemon;
use super::clearance::Cleared;
use super::launch::Texts;
use super::settings::Project;
use super::spawn_start::Ready;
use super::state::{Fact, Recipe};
use super::thread::Thread;
use crate::files;
use crate::shim;
use crate::wire::{ClientResponse, ShimLaunch, WouldStart};
use std::io;
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;

/// What only whoever starts it knows.
pub struct About<'a> {
    pub thread: &'a Thread,
    /// The handle is this one's first.
    pub is_new: bool,
    pub work: Option<String>,
    pub conversation_of: Option<String>,
    pub prompt: Option<String>,
    pub warnings: Vec<String>,
}

impl Daemon {
    /// **Nothing may be awaited before the handle is given back**: another start would have the one after it.
    pub async fn spawn_to_be(&self, ready: Ready) -> io::Result<ClientResponse> {
        let Ready {
            thread,
            attempt: (proc_num, attempt_id, _),
            start,
            accepted,
        } = ready;
        self.take_back(&accepted.handle);
        let created = start.facts.into_iter().find_map(|fact| match fact {
            Fact::ThreadCreated(created) => Some(created),
            _ => None,
        });
        let created = created.expect("a new spawn is created");
        let message = start.message;
        let prompt = match message.notice {
            Some(notice) => format!("{notice}\n\n{}", message.text),
            None => message.text,
        };
        let cleared = start.cleared;
        let root = cleared.root.clone();
        let (policy, changed) = (cleared.policy.clone(), cleared.instructions_changed);
        let (texts, (recipe, env)) = cleared.into_unkept();
        let (launch, inputs) = {
            let thread = thread.borrow();
            let root = root.as_deref();
            let launch = self.launch_by(&thread, proc_num, &attempt_id, &recipe, env, root)?;
            (launch, thread.inputs().to_owned())
        };
        let launch = ShimLaunch {
            instructions_changed: changed,
            ..launch
        };
        let length = length_of_instructions(&recipe, &texts, &inputs)?;
        // It reads the person's own files.
        let plan = spawn_blocking(move || {
            let read = |path: &Path| text_at(&texts, path);
            let (_, plan) = shim::plan(&launch, read)?;
            let args = plan.shown_args().into_iter().chain(launch.args);
            io::Result::Ok((plan.program, args.collect()))
        });
        let (program, args) = plan.await.map_err(io::Error::other)??;
        Ok(ClientResponse::WouldStart(Box::new(WouldStart {
            work: created.work_dir_name,
            conversation_of: created.forked_from,
            prompt: Some(prompt),
            warnings: accepted.warnings,
            effort: policy.effort,
            approval: policy.approval,
            ..would_start(recipe, (program, args), root, length)
        })))
    }

    pub fn chat_to_be(
        &self,
        about: About,
        project: &Project,
        plan: (PathBuf, Vec<String>),
        cleared: Cleared,
    ) -> io::Result<ClientResponse> {
        if about.is_new {
            self.take_back(&about.thread.handle);
        }
        let policy = cleared.policy.clone();
        let (texts, (recipe, _)) = cleared.into_unkept();
        let length = length_of_instructions(&recipe, &texts, about.thread.inputs())?;
        Ok(ClientResponse::WouldStart(Box::new(WouldStart {
            work: about.work,
            conversation_of: about.conversation_of,
            prompt: about.prompt,
            warnings: about.warnings,
            effort: policy.effort,
            approval: policy.approval,
            ..would_start(recipe, plan, project.root.clone(), length)
        })))
    }
}

/// What the recipe says of it.
fn would_start(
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

fn length_of_instructions(recipe: &Recipe, texts: &Texts, inputs: &Path) -> io::Result<usize> {
    let text = recipe.system_prompt_hash.as_ref();
    let text = text.map(|hash| text_at(texts, &inputs.join(hash)));
    Ok(text.transpose()?.map_or(0, |it| it.len()))
}
