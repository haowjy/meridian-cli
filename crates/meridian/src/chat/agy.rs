//! What a chat in Antigravity needs of the program that starts it, as `agy` takes neither a plugin nor a server for one launch: a
//! directory in the place of the person's `~/.gemini`, and somebody who looks which conversation is on the screen.
//!
//! **The directory is made for one launch, and never changed or deleted.** Everything in it but Meridian's plugin is a link to
//! the person's own, so what is saved in there is theirs. Nothing here writes to a path that may be a link, and whoever deletes
//! the directory deletes the links alone (`platform::link`). A conversation remembers paths in it, of files that a tool wrote.
//!
//! It is made here and not by the daemon, since this program has the person's environment, and so their home.

use crate::client::{Client, unexpected};
use meridian::shim::client::Client as ChatClient;
use meridian::transport::Home;
use meridian::wire::{ChatLaunch, ClientRequest, ClientResponse, ShimOf, ToFollow};
use meridian::{link, open_in};
use meridian_engine::adapter::{HookedInstructions, agy_tui};
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::sleep;

/// How often to look for the first conversation, whose agent may call Meridian a second after it began.
const FIRST_LOOK: Duration = Duration::from_millis(250);
/// The person takes longer than that to write the first prompt after they changed to another one.
const NEXT_LOOK: Duration = Duration::from_secs(1);

pub struct Links {
    /// The person's own.
    persons: PathBuf,
    /// The launch's, in its place.
    directory: PathBuf,
    /// Those that the launch began with.
    plugins: BTreeSet<PathBuf>,
    pub shim_key: String,
}

/// Make the directory of this launch, if it has one, and add what follows from the person's files.
pub fn prepare(launch: &mut ChatLaunch) -> io::Result<Option<Links>> {
    let Some(follow) = launch.follow.take() else {
        return Ok(None);
    };
    let home = std::env::home_dir().filter(|it| !it.as_os_str().is_empty());
    let home = home.ok_or_else(|| io::Error::other("nothing says where your home is"))?;
    let persons = home.join(agy_tui::PERSONS);
    let saved = text_of(&persons.join(agy_tui::SETTINGS))?;
    let named = |path: &str| fs::read_to_string(launch.cwd.join(path));
    let args = agy_tui::with_settings(std::mem::take(&mut launch.args), &saved, named);
    launch.args = args.map_err(io::Error::other)?;
    lay(&persons, &follow)?;
    Ok(Some(Links {
        plugins: entries(&follow.directory.join(agy_tui::OWN[2]))?,
        persons,
        directory: follow.directory,
        shim_key: follow.shim_key,
    }))
}

fn lay(persons: &Path, follow: &ToFollow) -> io::Result<()> {
    let ToFollow {
        directory,
        meridian,
        instructions,
        ..
    } = follow;
    for place in agy_tui::PLUGINS {
        let taken = persons.join(place).join(agy_tui::PLUGIN);
        if taken.symlink_metadata().is_ok() {
            return Err(io::Error::other(format!(
                "agy has a plugin of yours in {}, and Meridian needs that name for its own. Move it away",
                taken.display()
            )));
        }
    }
    for place in agy_tui::LASTING {
        fs::create_dir_all(persons.join(place))?;
    }
    for place in agy_tui::OWN {
        let own = directory.join(place);
        // It fails where there is one, and so never adds to it.
        fs::create_dir(&own)?;
        for entry in entries(&persons.join(place))? {
            let is_own = agy_tui::OWN
                .iter()
                .any(|it| Path::new(it) == Path::new(place).join(&entry));
            if !is_own {
                let target = persons.join(place).join(&entry);
                let made = link(&target, &own.join(&entry));
                made.map_err(|why| {
                    io::Error::new(
                        why.kind(),
                        format!("can't make a link to {}: {why}", target.display()),
                    )
                })?;
            }
        }
    }
    let prompt = instructions.as_ref().map(fs::read_to_string).transpose()?;
    let plugin = directory.join(agy_tui::OWN[2]).join(agy_tui::PLUGIN);
    for (path, text) in agy_tui::plugin(&plugin, meridian, prompt.as_deref()) {
        fs::create_dir_all(path.parent().expect("it is in one"))?;
        fs::write(path, text)?;
    }
    Ok(())
}

/// None where there is no such directory.
fn entries(directory: &Path) -> io::Result<BTreeSet<PathBuf>> {
    match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        found => found?.map(|it| Ok(it?.file_name().into())).collect(),
    }
}

/// Empty where there is no such file.
fn text_of(path: &Path) -> io::Result<String> {
    match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        found => Ok(String::from_utf8_lossy(&found?).into_owned()),
    }
}

impl Links {
    /// Tell the daemon which conversation `agy` shows, for as long as this is polled.
    pub async fn follow(&self, client: &Client, home: Home, chat: ShimOf, agy: u32) -> Infallible {
        // There is nothing to hand over: it says that this chat takes nothing.
        let follower = ChatClient::start(home, chat.clone(), |_, _| ());
        let mut shown = None;
        loop {
            if let Some(native_id) = self.on_screen(agy)
                && shown.as_ref() != Some(&native_id)
                // One that the daemon doesn't take is told it again.
                && report(client, chat.clone(), native_id.clone()).await.is_ok()
            {
                follower.run(|chat| {
                    chat.switched(native_id.clone());
                    chat.takes_nothing(&native_id);
                });
                shown = Some(native_id);
            }
            sleep(if shown.is_some() {
                NEXT_LOOK
            } else {
                FIRST_LOOK
            })
            .await;
        }
    }

    /// Nobody knows while it holds two, as when it goes from one to the other.
    fn on_screen(&self, agy: u32) -> Option<String> {
        let held = open_in(agy, &self.persons.join(agy_tui::PRESENCE)).ok()?;
        let mut held = held
            .iter()
            .filter(|it| it.extension() == Some(OsStr::new("lock")));
        let native_id = held.next()?.file_stem()?.to_str()?;
        held.next().is_none().then(|| native_id.to_owned())
    }

    /// What the person changed that `agy` saved only for this launch, for them to read.
    pub fn left_behind(&self) -> Option<String> {
        let [_, config, plugins] = agy_tui::OWN;
        let says = |place: &Path, name: &str| {
            let text = text_of(&place.join(config).join(name));
            agy_tui::chosen(&text.unwrap_or_default())
        };
        let changed = agy_tui::REPLACED.into_iter();
        let changed = changed.filter(|it| says(&self.directory, it) != says(&self.persons, it));
        let changed = changed.map(|it| self.directory.join(config).join(it));
        let here = self.directory.join(plugins);
        let now = entries(&here).unwrap_or_default();
        let moved = now.symmetric_difference(&self.plugins);
        // Without ours, a person changed nothing of theirs.
        let moved = moved.filter(|it| *it != Path::new(agy_tui::PLUGIN));
        let left: Vec<_> = changed.chain(moved.map(|it| here.join(it))).collect();
        let left: Vec<_> = left.iter().map(|it| it.display().to_string()).collect();
        (!left.is_empty()).then(|| {
            format!(
                "what you changed in this chat's plugins, MCP servers or permissions for all projects counted for this chat \
                 alone: agy saved it in {}. To keep it, change it in agy itself, without Meridian",
                left.join(" and ")
            )
        })
    }
}

async fn report(client: &Client, chat: ShimOf, native_id: String) -> io::Result<()> {
    let report = ClientRequest::ReportConversation {
        native_id,
        shown: true,
        tool_use_id: None,
        // Its rules are those of the launch, in each of them.
        instructions: Some(HookedInstructions::OfTheTui),
        chat: Some(chat),
    };
    match client.ask(report).await? {
        ClientResponse::ConversationReported { .. } => Ok(()),
        other => Err(unexpected(&other)),
    }
}
