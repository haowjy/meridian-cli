//! How a person's chat begins and ends. The client starts its TUI, as only that has the terminal, and this daemon the
//! server behind it, if it has one. `process.rs` watches both.

use super::briefing::give;
use super::clearance::{Before, Cleared};
use super::converse::{conversation, only_showed};
use super::dry_run::{length_of_instructions, would_start};
use super::from::{Chosen, Handoff};
use super::held::HeldMessage;
use super::launch::{Profile, ResumeAs, Texts, apply, price, where_a_chat_works};
use super::placed::Placed;
use super::plugins;
use super::process::{SERVER_ENDED, tui_attempt};
use super::requests::{Asked, invalid};
use super::settings::Project;
use super::state::{
    Conversation, Created, Debt, Fact, ProcessState, Recipe, Runs, Server, server_ended,
};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::clones::{instead_of, synced_clone};
use crate::limits::{Audience, PROXY_SECRET_VARIABLE, with_configured};
use crate::places::{Place, Places};
use crate::policy_file::policy_hook;
use crate::transport::{error, random_uuid};
use crate::wire::{
    BUILD, ChatLaunch, ChatStartRequest, ClientResponse, LONGEST_FIRST_PROMPT, ToFollow,
    WouldStart, refused_as,
};
use meridian_engine::adapter::{
    ChatClient, HarnessKind, Policy, Surroundings, TuiPlan, TuiRequest, TuiServer, capabilities,
    is_session_saved, plan_tui, takes_new_session_id, tui_add_server, tui_secret_variable,
};
use meridian_engine::events::HarnessEvent;
use meridian_engine::{LaunchMode, plain_path};
use std::cell::RefCell;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::timeout;

/// Of a chat for which nobody names one, nor an agent that has its own.
const DEFAULT_HARNESS: HarnessKind = HarnessKind::Claude;

/// Whether the person named the chat's task directory.
type IsNamed = bool;

/// How a chat's process comes about.
enum Begun {
    /// With the work that was named for it.
    New(Handoff, Option<String>, IsNamed),
    Continued(Shared),
}

/// What a chat's command line depends on beside the recipe.
struct PlannedFor<'a> {
    policy: &'a Policy,
    own_dir: Option<&'a Path>,
    has_prompt: bool,
}

impl Daemon {
    /// A chat's launch, once its profile and the server behind its TUI are there.
    pub async fn chat(
        self: &Rc<Self>,
        asked: &mut Asked,
        mut request: ChatStartRequest,
    ) -> io::Result<ClientResponse> {
        if request
            .prompt
            .as_ref()
            .is_some_and(|it| it.len() > LONGEST_FIRST_PROMPT)
        {
            return Err(invalid(format!(
                "a chat's first prompt is {} KiB at most. Name a file in it instead, and say that the agent is to read that",
                LONGEST_FIRST_PROMPT >> 10
            )));
        }
        let thread = request.resume.as_deref();
        let thread = thread.map(|handle| self.thread(handle)).transpose()?;
        if let Some(thread) = &thread {
            self.stays_there(&thread.borrow(), |there| format!("attach --tui {there}"))?;
            self.out_of_the_way(asked, thread).await?;
        }
        let mut handoff = Handoff::default();
        let mut warnings = Vec::new();
        let mut is_named = false;
        let (project, place) = match &thread {
            Some(_) if !request.from.is_empty() => {
                return Err(invalid(
                    "a chat goes on (--continue) or starts from others (--from), not both",
                ));
            }
            Some(thread) => (self.project_of(thread)?, None),
            None => {
                let (caller_dir, named) =
                    (request.caller_dir.take(), request.options.task_dir.take());
                let Placed {
                    project,
                    mut place,
                    is_named: named,
                    warning,
                } = self.placed(asked, caller_dir, named, request.work.as_deref())?;
                is_named = named;
                // An item says where its work is done, whatever it goes on from.
                let is_settled = is_named || request.work.is_some();
                warnings.extend(warning);
                handoff = self.handoff(asked, &request.from, &project).await?;
                match handoff.place().filter(|_| !is_settled) {
                    Some(Ok(it)) => place = it,
                    Some(Err(gone)) => warnings.push(gone),
                    None => {}
                }
                (project, Some(place))
            }
        };
        let project = project.with_variables(&asked.caller, &request.env)?;
        let profile = match &thread {
            Some(thread) => {
                if let Some(answer) = self.repeated(asked)? {
                    return match answer {
                        ClientResponse::ChatLaunch(launch) => self.complete(launch, &project).await,
                        answer => Ok(answer),
                    };
                }
                // As for a spawn, refuse before asking Mars and check again after it answers.
                self.continued_chat(asked, thread, &request, &project, None, false)?;
                self.must_not_run_in_python(thread).await?;
                let handle = thread.borrow().handle.clone();
                let last = thread.borrow().state.recipe_to_renew()?;
                let profile = self.profile_again(
                    &handle,
                    &last,
                    &project,
                    LaunchMode::NativeTui,
                    &request.options,
                    &request.env,
                );
                let profile = profile.await?;
                warnings.extend(profile.iter().flat_map(Profile::warnings));
                profile
            }
            None => {
                let asked = Chosen {
                    agent: request.options.agent.take(),
                    harness: request.options.harness,
                    model: request.options.model.take(),
                    effort: request.options.effort.take(),
                };
                let skills = std::mem::take(&mut request.options.skills);
                let choice = handoff.choose(asked, skills, Some(DEFAULT_HARNESS));
                let directory = place.as_ref().expect("a new chat has one").look()?;
                let (chosen, profile, settled_warnings) = self
                    .settle(
                        &handoff,
                        choice,
                        (&project, &directory),
                        LaunchMode::NativeTui,
                        &request.env,
                    )
                    .await?;
                (request.options.harness, request.options.model) = (chosen.harness, chosen.model);
                request.options.effort = chosen.effort;
                warnings.extend(settled_warnings);
                profile
            }
        };
        let project = &project;
        let is_saved = match &thread {
            Some(thread) => self.is_saved(thread, project, &request.env).await?,
            None => false,
        };
        match &thread {
            Some(thread) => self.out_of_the_way(asked, thread).await?,
            None => self.identify_again(asked)?,
        }
        if let Some(answer) = self.repeated(asked)? {
            return match answer {
                ClientResponse::ChatLaunch(launch) => self.complete(launch, project).await,
                answer => Ok(answer),
            };
        }
        self.takes_new_work()?;
        let profile = profile.as_ref();
        let (native_id, recipe, before) = match (&thread, &place) {
            (Some(thread), _) => {
                let (native_id, recipe) =
                    self.continued_chat(asked, thread, &request, project, profile, is_saved)?;
                (native_id, recipe, Some(Before::of(&thread.borrow())))
            }
            (None, place) => {
                let place = place.as_ref().expect("a new chat has one");
                let (native_id, recipe) =
                    self.new_chat(asked, place, &request, project, profile)?;
                (native_id, recipe, None)
            }
        };
        let cleared = self.clear(asked, recipe, before.as_ref(), project, &request.env)?;
        let begun = match thread {
            Some(thread) => Begun::Continued(thread),
            None => Begun::New(handoff, request.work.take(), is_named),
        };
        let prompt = request.prompt.take();
        let dry_run = request.dry_run;
        let warnings = (warnings, prompt, dry_run);
        let launch = match self.start_chat(asked, begun, project, warnings, native_id, cleared)? {
            ClientResponse::ChatLaunch(launch) => launch,
            answer => return Ok(answer),
        };
        self.complete(launch, project).await
    }

    /// Returns once no CLI of a spawn's own has the conversation that a TUI is to open. **A spawn that works is left alone**, also
    /// where it only waits: to close its CLI would fail its assignment. Once that is over the CLI closes by itself.
    async fn out_of_the_way(&self, asked: &mut Asked, thread: &Shared) -> io::Result<()> {
        let (handle, changed) = {
            let thread = thread.borrow();
            (thread.handle.clone(), thread.changed.clone())
        };
        loop {
            let change = changed.notified();
            self.caught_up(asked, &handle).await?;
            self.catch_up_chats().await?;
            self.identify_again(asked)?;
            {
                let thread = thread.borrow();
                let state = &thread.state;
                if state.is_chat() {
                    return Ok(());
                }
                if state.process.cancelling || state.cancel.is_some() {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                if state.open_assignment().is_some() {
                    return Err(self.left_alone(&thread)?);
                }
                if state.process.ended.is_some() {
                    return Ok(());
                }
            }
            change.await;
        }
    }

    fn left_alone(&self, thread: &Thread) -> io::Result<io::Error> {
        let (handle, state) = (&thread.handle, &thread.state);
        let holds = self.holds(state)?;
        let what = match state.process.execution.is_some() {
            _ if !thread.permissions().is_empty() => {
                "waits for an answer to what it asks to do".to_owned()
            }
            false if let Some(rearm) = state.open_assignment().and_then(|it| it.rearm.as_ref()) => {
                format!("keeps itself open ({})", rearm.reason)
            }
            false if !holds.is_empty() => format!("waits for {}", Debt::spawns(&holds).join(", ")),
            _ => "works".to_owned(),
        };
        let program = Audience::Person.program();
        Ok(refused_as(
            "still_works",
            format!(
                "{handle} {what}, and only one program may have its conversation. `{program} attach {handle}` shows it and takes \
                 messages and answers, and /interrupt there ends what it does. Its own screen opens after that, or once it is done"
            ),
        ))
    }

    /// The native session of a new chat, where its harness takes a name for it, and what it is started by.
    fn new_chat(
        &self,
        asked: &Asked,
        place: &Place,
        request: &ChatStartRequest,
        project: &Project,
        profile: Option<&Profile>,
    ) -> io::Result<(Option<String>, (Recipe, Texts))> {
        let max_depth = project.config.effective_config.spawn.max_depth;
        let (task_dir, limits) = asked.caller.chat(place, max_depth)?;
        let harness = profile.map(|it| it.harness).or(request.options.harness);
        let harness = harness.unwrap_or(DEFAULT_HARNESS);
        let places = Places::new(project.root.as_deref(), task_dir)?;
        let mut recipe = Recipe::new(harness, LaunchMode::NativeTui, places, limits);
        recipe.harness_chosen = request.options.harness.is_some();
        let mut texts = Texts::default();
        apply(&request.options, &mut recipe, profile, &mut texts, project)?;
        recipe.terminal = Some(request.terminal.clone());
        let native_id = takes_new_session_id(harness)
            .then(random_uuid)
            .transpose()?;
        Ok((native_id, (recipe, texts)))
    }

    /// Journal a process that the client then starts, as nobody but it can: the CLI needs its terminal. The
    /// server behind it, if it has one, is started here.
    fn start_chat(
        self: &Rc<Self>,
        asked: &Asked,
        begun: Begun,
        project: &Project,
        (mut warnings, prompt, dry_run): (Vec<String>, Option<String>, bool),
        native_id: Option<String>,
        mut cleared: Cleared,
    ) -> io::Result<ClientResponse> {
        let (continued, handoff, work, is_named) = match begun {
            Begun::Continued(thread) => (Some(thread), Handoff::default(), None, false),
            Begun::New(handoff, work, is_named) => (None, handoff, work, is_named),
        };
        // A spawn stays what it is, and a new chat has its conversation on the screen.
        let spawn = continued.clone().filter(|it| !it.borrow().state.is_chat());
        let own = continued.clone().filter(|_| spawn.is_none());
        let is_new = own.is_none();
        let thread = match own {
            Some(thread) => thread,
            None if dry_run => Rc::new(RefCell::new(self.dry_thread(&project.id))),
            None => Rc::new(RefCell::new(self.next_thread(&project.id, 'c')?)),
        };
        warnings.append(&mut cleared.warnings);
        warnings.append(&mut cleared.policy_notes);
        let recipe = cleared.recipe();
        let own_place = is_named.then(|| recipe.places.works_in().to_owned());
        let (instructions_changed, remaining_depth) =
            (cleared.instructions_changed, recipe.limits.remaining_depth);
        warnings.extend(where_a_chat_works(recipe));
        let clone = synced_clone(&self.home.root, recipe.places.works_in());
        warnings.extend(
            clone.map(|it| format!("no spawn of this chat starts there: {}", instead_of(&it))),
        );
        let before = continued.as_ref().unwrap_or(&thread);
        let work_dir_name = match &continued {
            Some(thread) => thread.borrow().state.work_dir_name.clone(),
            None => match work {
                Some(word) => {
                    let (folder, note) = self.work_called(asked, project, &word, dry_run)?;
                    warnings.extend(note);
                    folder
                }
                None => handoff.work(),
            },
        };
        warnings.extend(price(&before.borrow().state, recipe, project));
        let handle = thread.borrow().handle.clone();
        let (proc_num, attempt_id, _) = self.next_attempt(&thread);
        let follow = self.to_follow(&thread.borrow(), proc_num, recipe)?;
        let plan = self.plan_chat(
            &thread.borrow(),
            recipe,
            native_id.as_deref(),
            instructions_changed,
            PlannedFor {
                policy: &cleared.policy,
                own_dir: follow.as_ref().map(|it| &*it.directory),
                has_prompt: prompt.is_some(),
            },
        );
        let mut plan = plan.map_err(|problem| match &spawn {
            Some(spawn) => invalid(format!(
                "{problem}. `{} attach {}`, without --tui, shows it and takes your messages",
                Audience::Person.program(),
                spawn.borrow().handle
            )),
            None => problem,
        })?;
        if dry_run {
            if capabilities(recipe.harness).chat_client == ChatClient::ServersShim {
                // It has an address only once it runs.
                let server = TuiServer {
                    url: "<its server>",
                    secret_variable: tui_secret_variable(recipe.harness)
                        .unwrap_or(PROXY_SECRET_VARIABLE),
                };
                tui_add_server(
                    recipe.harness,
                    &mut plan.args,
                    server,
                    recipe.resume.is_some(),
                );
            }
            let held = handoff.held(
                prompt.as_ref().map_or(0, String::len),
                std::iter::repeat(String::new()),
            );
            let prompt = held.iter().map(HeldMessage::shown).chain(prompt);
            let prompt = Vec::from_iter(prompt).join("\n\n");
            if follow.is_some() {
                warnings.push(format!(
                    "{} gets --settings too, with what your own settings file allows, which is read when it starts",
                    recipe.harness.name()
                ));
            }
            let policy = cleared.policy.clone();
            let (texts, (recipe, _)) = cleared.into_unkept();
            let length = length_of_instructions(&recipe, &texts)?;
            let plan = (recipe.program.clone().unwrap_or(plan.program), plan.args);
            return Ok(ClientResponse::WouldStart(Box::new(WouldStart {
                work: work_dir_name.map(|it| project.name_of_work(&it)),
                conversation_of: continued.as_ref().map(|it| it.borrow().handle.clone()),
                prompt: Some(prompt).filter(|it| !it.is_empty()),
                warnings,
                ..would_start(recipe, policy, plan, project.root.clone(), length)
            })));
        }
        let process = ProcessState::new(
            proc_num,
            attempt_id.clone(),
            Runs::Here(Box::new(recipe.clone())),
        );
        let has_server = process.has_server();
        let old_chat = continued
            .as_ref()
            .and_then(|it| it.borrow().state.old_chat());
        let given = give(
            project,
            &handle,
            old_chat.as_deref(),
            work_dir_name.as_deref(),
            recipe,
        )?;
        warnings.extend(given.warning);
        project.make_folders()?;
        given.links.publish()?;
        let given = given.variables;
        let (tui_attempt_id, record_path) = tui_attempt(&thread.borrow(), &process);
        let answer = ChatLaunch {
            handle: handle.clone(),
            proc_num,
            attempt_id: tui_attempt_id,
            record_path,
            token: String::new(),
            env: Vec::new(),
            proxy_secret: None,
            proxy_secret_variable: tui_secret_variable(recipe.harness).map(str::to_owned),
            program: recipe.program.clone().unwrap_or(plan.program),
            args: plan.args,
            env_remove: plan.env_remove,
            cwd: recipe.places.cwd.clone(),
            given: given.clone(),
            warnings,
            follow,
        };
        // The client starts the TUI, and this machine at most the server behind it.
        let (server, recipe) = match has_server {
            true => {
                let thread = &thread.borrow();
                let (server, recipe) =
                    self.shim_launch(thread, proc_num, &attempt_id, cleared, given)?;
                (Some(server), recipe)
            }
            false => (None, cleared.into_parts(&thread.borrow())?.0),
        };
        let kept = asked.record(&ClientResponse::ChatLaunch(answer.clone()))?;
        // Ahead of the start, which makes this its last process. Without the start, the next one says it anew.
        if let Some(continued) = &continued {
            continued.borrow_mut().hold_place_notice(&recipe.places)?;
        }
        let mut facts = Vec::new();
        let mut shown = None;
        if is_new {
            let task_dir_named = match &spawn {
                Some(spawn) => spawn.borrow().state.task_dir_named.clone(),
                None => own_place,
            };
            let mut created = Created {
                from_threads: handoff.ids(),
                work_dir_name,
                task_dir_named,
                asked_by: Some(self.caller_record(asked)),
                ..project.created(handle.clone(), remaining_depth)
            };
            // The CLI is told it, so it is known from the start.
            let mut bound = None;
            match (&spawn, native_id) {
                (Some(spawn), Some(native_id)) => {
                    let spawn = spawn.borrow();
                    created.description.clone_from(&spawn.state.description);
                    let thread = spawn.handle.clone();
                    shown = Some(Fact::ProcessShown(Conversation { thread, native_id }));
                }
                (_, native_id) => {
                    let event = native_id.map(|native_id| HarnessEvent::NativeBound { native_id });
                    bound = event.map(|event| Fact::Log { event, at_ms: None });
                }
            }
            facts.push(Fact::ThreadCreated(Box::new(created)));
            facts.extend(bound);
        }
        facts.push(Fact::ProcessStarted {
            proc_num,
            attempt_id,
            recipe: Box::new(recipe),
            instructions_changed,
        });
        // From this line on, the spawn is on that screen for everybody: nothing else starts it, and messages are kept for the chat.
        facts.extend(shown);
        if !has_server {
            let build = BUILD.to_owned();
            facts.push(Fact::CliAuthorized { build });
        }
        let prompt = match (&spawn, prompt) {
            (Some(spawn), Some(text)) => {
                spawn.borrow_mut().hold_first(asked.caller.key(), text)?;
                None
            }
            (_, prompt) => prompt,
        };
        let held = {
            let held = &thread.borrow().state.held;
            let mut ids = held.next_ids();
            let accounts = handoff.held(prompt.as_ref().map_or(0, String::len), &mut ids);
            // Behind what it may speak of.
            let first = prompt.zip(ids.next());
            let first = first.map(|(text, id)| HeldMessage::first(id, asked.caller.key(), text));
            accounts.into_iter().chain(first).collect::<Vec<_>>()
        };
        facts.extend(held.into_iter().map(Fact::MessageHeld));
        thread.borrow_mut().record_request(facts, kept)?;
        self.threads.borrow_mut().insert(handle, thread.clone());
        if has_server {
            self.starting.update(|count| count + 1);
        }
        spawn_local(self.clone().supervise_chat(thread, proc_num, server));
        Ok(ClientResponse::ChatLaunch(answer))
    }

    fn own_path(&self) -> io::Result<&str> {
        let path = self.image.path.to_str();
        path.ok_or_else(|| invalid("this program's path isn't UTF-8"))
    }

    /// What the client needs to follow this chat, where it has to do so itself.
    fn to_follow(
        &self,
        thread: &Thread,
        proc_num: u32,
        recipe: &Recipe,
    ) -> io::Result<Option<ToFollow>> {
        if capabilities(recipe.harness).chat_client != ChatClient::Starter {
            return Ok(None);
        }
        let instructions = recipe.system_prompt_hash.as_ref();
        Ok(Some(ToFollow {
            shim_key: String::new(),
            directory: plain_path(&thread.process_file(proc_num, "links")),
            meridian: self.own_path()?.to_owned(),
            instructions: instructions.map(|hash| thread.input_path(hash)),
            policy: recipe
                .held_to_hash
                .as_ref()
                .map(|hash| thread.input_path(hash)),
        }))
    }

    fn plan_chat(
        &self,
        thread: &Thread,
        recipe: &Recipe,
        native_id: Option<&str>,
        instructions_changed: bool,
        PlannedFor {
            policy,
            own_dir,
            has_prompt,
        }: PlannedFor,
    ) -> io::Result<TuiPlan> {
        let meridian = self.own_path()?;
        let instructions = recipe.system_prompt_hash.as_ref();
        let instructions = instructions.map(|hash| thread.input_path(hash));
        let hook = recipe.held_to_hash.as_ref().map(|hash| {
            let file = thread.input_path(hash);
            policy_hook(meridian.as_ref(), &file)
        });
        let hook = hook.transpose()?;
        let plugin = plugins::directory(&self.home, recipe.harness, meridian)?;
        let passed = recipe.all_args();
        let plan = plan_tui(&TuiRequest {
            kind: recipe.harness,
            native_id,
            is_resume: recipe.resume.is_some(),
            model: recipe.model_there(),
            meridian,
            plugin: plugin.as_deref(),
            own_dir,
            instructions: instructions.as_deref(),
            agent: recipe.agent.as_deref(),
            instructions_changed,
            policy,
            policy_hook: hook.as_ref(),
            passed: &passed,
            has_prompt,
        });
        plan.map_err(invalid)
    }

    /// Add what isn't kept on disk: the secrets, `[env]`, and where the server behind the TUI listens, once it does.
    pub async fn complete(
        &self,
        mut launch: ChatLaunch,
        project: &Project,
    ) -> io::Result<ClientResponse> {
        let thread = self.thread(&launch.handle)?;
        let changed = thread.borrow().changed.clone();
        let limit = project.config.effective_config.timeouts.startup_seconds;
        let start_by = Instant::now() + Duration::from_secs(limit);
        loop {
            let change = changed.notified();
            {
                let thread = thread.borrow();
                let ended = || {
                    let (_, why) = thread.state.status_of_process();
                    invalid(why.unwrap_or_else(|| "this chat has ended".to_owned()))
                };
                let process = thread.state.running_process(launch.proc_num);
                let process = process.filter(|it| it.exit.is_none()).ok_or_else(ended)?;
                if !process.has_server() {
                    break;
                }
                match &process.server {
                    None => {}
                    Some(Server::Ended(error)) => {
                        return Err(invalid(server_ended(SERVER_ENDED, error.as_deref())));
                    }
                    Some(Server::Ready(url)) => {
                        let recipe = process.recipe().ok_or_else(ended)?;
                        let variable = launch.proxy_secret_variable.as_deref();
                        let server = TuiServer {
                            url,
                            secret_variable: variable.unwrap_or(PROXY_SECRET_VARIABLE),
                        };
                        tui_add_server(
                            recipe.harness,
                            &mut launch.args,
                            server,
                            recipe.resume.is_some(),
                        );
                        let secret = self.key.proxy_secret(&launch.handle, launch.proc_num);
                        launch.proxy_secret = Some(secret);
                        break;
                    }
                }
            }
            let left = start_by.saturating_duration_since(Instant::now());
            timeout(left, change).await.map_err(|_| {
                let problem = format!("the server behind the TUI wasn't ready in {limit} seconds");
                error(io::ErrorKind::TimedOut, problem)
            })?;
        }
        launch.env = with_configured(Vec::new(), &project.config.effective_config.env);
        launch.token = self.key.token(&launch.handle, launch.proc_num);
        if let Some(follow) = &mut launch.follow {
            follow.shim_key = self.key.shim_key(&launch.handle, launch.proc_num);
        }
        Ok(ClientResponse::ChatLaunch(launch))
    }

    /// Whether the CLI can resume this thread's session, by the environment that it is to get.
    async fn is_saved(
        &self,
        thread: &Shared,
        project: &Project,
        env: &[(String, String)],
    ) -> io::Result<bool> {
        let (harness, native_id, directory) = {
            let thread = thread.borrow();
            let state = &thread.state;
            match (state.process.recipe(), &state.native_id) {
                (Some(recipe), Some(native_id)) if state.is_chat() => {
                    (recipe.harness, native_id.clone(), recipe.places.cwd.clone())
                }
                // A spawn's was saved before it had anything to say.
                _ => return Ok(true),
            }
        };
        let env = with_configured(env.to_vec(), &project.config.effective_config.env);
        let look = move || {
            let cli = Surroundings {
                env: &env,
                directory: &directory,
            };
            is_session_saved(harness, &native_id, cli)
        };
        spawn_blocking(look).await.map_err(io::Error::other)?
    }

    /// The native session of an ended chat or spawn, and how a TUI goes on with it. **A chat is begun again under the same
    /// native ID when its harness has saved no session yet**, as Claude does until there is a message.
    fn continued_chat(
        &self,
        asked: &Asked,
        thread: &Shared,
        request: &ChatStartRequest,
        project: &Project,
        profile: Option<&Profile>,
        is_saved: bool,
    ) -> io::Result<(Option<String>, (Recipe, Texts))> {
        request.options.check_continue("chat").map_err(invalid)?;
        let thread = thread.borrow();
        let (handle, state) = (&thread.handle, &thread.state);
        let (mut recipe, texts) = self.resume_recipe(
            &asked.caller,
            &thread,
            ResumeAs::Chat,
            &request.options,
            project,
            profile,
        )?;
        let is_chat = state.is_chat();
        let native_id = match is_chat {
            // Absent when its TUI never got as far as one, where the harness names it.
            true => state.native_id.clone(),
            false => Some(conversation(state)?.clone()),
        };
        if native_id.is_none()
            && let Some(shown) = &state.process.shown
        {
            let shown = &shown.thread;
            let program = Audience::Person.program();
            let instead = format!("`{program} --continue {shown}` opens it");
            return Err(only_showed(handle, shown, &instead));
        }
        recipe.resume = native_id.clone().filter(|_| is_saved);
        recipe.terminal = Some(request.terminal.clone());
        Ok((native_id, (recipe, texts)))
    }

    pub async fn chat_exited(
        &self,
        handle: &str,
        proc_num: u32,
        code: Option<i32>,
        signal: Option<i32>,
    ) -> io::Result<ClientResponse> {
        let thread = self.thread(handle)?;
        let changed = thread.borrow().changed.clone();
        // Where its server says what it shows, all of that is in the log by now.
        if let Err(error) = self.read_out(&thread).await {
            super::daemon_log!("can't take in what {handle} did: {error}");
        }
        let shown_handle = {
            let mut thread = thread.borrow_mut();
            let last = Some(&thread.state.process).filter(|it| it.proc_num == proc_num);
            let process = thread.state.running_process(proc_num).or(last);
            let process = process.filter(|it| it.is_tui());
            let shown = process.and_then(|it| it.shown.as_ref());
            let shown_handle = shown.map_or(handle, |it| &it.thread).to_owned();
            // It may come a second time, or after the end, when no daemon ran for a while or it was slow.
            let is_news = match (code, signal) {
                (None, None) => process.is_some_and(|it| it.exit.is_none() && it.ended.is_none()),
                _ => process.is_some_and(|it| !it.is_exit_known()),
            };
            if is_news {
                let event = HarnessEvent::HarnessExited {
                    code,
                    signal,
                    killed: 0,
                    error: None,
                };
                thread.record_of(proc_num, vec![Fact::Log { event, at_ms: None }])?;
            }
            shown_handle
        };
        // So that whoever saw the chat's command end can continue it at once.
        loop {
            let change = changed.notified();
            if thread.borrow().state.running_process(proc_num).is_none() {
                return Ok(ClientResponse::ChatExited { shown_handle });
            }
            change.await;
        }
    }
}
