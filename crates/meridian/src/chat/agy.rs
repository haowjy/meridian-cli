//! What a chat in Antigravity needs of the program that starts it, as `agy` takes neither a plugin nor a server for one launch: a
//! directory in the place of the person's `~/.gemini`, and somebody who looks which conversation is on the screen.
//!
//! **The directory is made for one launch, and never changed or deleted.** Everything in it but Meridian's plugin is a link to
//! the person's own, so what is saved in there is theirs. Nothing here writes to a path that may be a link, and whoever deletes
//! the directory deletes the links alone (`platform::link`). A conversation remembers paths in it, of files that a tool wrote.
//!
//! **`agy` may move the person's files only in their own home.** What it makes directly in the launch's directory counts for that
//! launch alone, and then links from their home would lead into it. So it has to have set up theirs before there is any
//! link ([`set_up`]).
//!
//! It is made here and not by the daemon, since this program has the person's environment, and so their home.

use crate::client::{Client, unexpected};
use meridian::shim::client::Client as ChatClient;
use meridian::transport::Home;
use meridian::wire::{ChatLaunch, ClientRequest, ClientResponse, HeldUp, ShimOf, ToFollow};
use meridian::{is_link, link, open_in};
use meridian_engine::adapter::{HookedInstructions, agy_tui};
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::ffi::OsStr;
use std::fs;
use std::future::pending;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// How often to look for the first conversation, whose agent may call Meridian a second after it began.
const FIRST_LOOK: Duration = Duration::from_millis(250);
/// The person takes longer than that to write the first prompt after they changed to another one.
const NEXT_LOOK: Duration = Duration::from_secs(1);
/// It takes about a second, and five where it finds no way to its server.
const SET_UP_LIMIT: Duration = Duration::from_secs(30);

pub struct Links {
    /// The person's own.
    persons: PathBuf,
    /// The launch's, in its place.
    directory: PathBuf,
    /// All that stands directly in the launch's own directories, by its path there. Of a link, what it leads to.
    made: BTreeMap<PathBuf, Option<PathBuf>>,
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
    if !is_set_up(&persons) {
        set_up(&persons, launch)?;
    }
    let name = format!("{}-{}-{}", agy_tui::PLUGIN, launch.handle, launch.proc_num);
    let made = lay(&persons, &follow, &name)?;
    Ok(Some(Links {
        persons,
        directory: follow.directory,
        made,
        shim_key: follow.shim_key,
    }))
}

fn is_set_up(persons: &Path) -> bool {
    agy_tui::IS_SET_UP
        .iter()
        .all(|it| persons.join(it).exists())
}

/// Have `agy` itself set up the person's home, as it does when they start it.
fn set_up(persons: &Path, launch: &ChatLaunch) -> io::Result<()> {
    let refused = |why: String| {
        io::Error::other(format!(
            "agy has yet to set up {}, and must not do that in a chat of Meridian's, where it would move your files: {why}. \
             Start agy once by itself and quit it, then start the chat again",
            persons.display()
        ))
    };
    let mut agy = Command::new(&launch.program)
        .args(agy_tui::SET_UP)
        .current_dir(&launch.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|why| refused(why.to_string()))?;
    let start = Instant::now();
    while agy.try_wait()?.is_none() {
        if start.elapsed() > SET_UP_LIMIT {
            let _ = agy.kill();
            let _ = agy.wait();
            break;
        }
        sleep(Duration::from_millis(20));
    }
    match is_set_up(persons) {
        true => Ok(()),
        false => Err(refused(format!(
            "`agy {}` didn't do it",
            agy_tui::SET_UP.join(" ")
        ))),
    }
}

/// What it made: [`Links::made`]. The plugin in it has this name.
fn lay(
    persons: &Path,
    follow: &ToFollow,
    name: &str,
) -> io::Result<BTreeMap<PathBuf, Option<PathBuf>>> {
    let ToFollow {
        directory,
        meridian,
        instructions,
        ..
    } = follow;
    let taken = persons.join(agy_tui::INSTALLED);
    if taken.symlink_metadata().is_ok() {
        return Err(io::Error::other(format!(
            "agy has a plugin of yours in {}, and Meridian needs that name for its own. Move it away",
            taken.display()
        )));
    }
    let config = persons.join(agy_tui::CONFIG);
    if agy_tui::is_off(&text_of(&config)?) {
        return Err(io::Error::other(format!(
            "{} turns off `{}`, Meridian's plugin, without which it can't open a chat in agy. Take that out of `plugins` there",
            config.display(),
            agy_tui::PLUGIN
        )));
    }
    for place in agy_tui::LASTING {
        let place = persons.join(place);
        fs::create_dir_all(&place).map_err(|why| unlinked(&place, directory, &why))?;
    }
    let mut made = BTreeMap::new();
    let ours = [agy_tui::OURS, agy_tui::REGISTERED];
    made.extend(ours.map(|it| (it.into(), None)));
    for place in agy_tui::OWN {
        let own = directory.join(place);
        // It fails where there is one, and so never adds to it.
        fs::create_dir(&own)?;
        made.insert(place.into(), None);
        for entry in entries(&persons.join(place))? {
            let path = Path::new(place).join(entry);
            let is_own = agy_tui::OWN
                .iter()
                .chain(&ours)
                .any(|it| path == Path::new(it));
            if !is_own {
                let target = persons.join(&path);
                link(&target, &directory.join(&path))
                    .map_err(|why| unlinked(&target, directory, &why))?;
                made.insert(path, Some(target));
            }
        }
    }
    let prompt = instructions.as_ref().map(fs::read_to_string).transpose()?;
    let registered = Some(persons.join(agy_tui::REGISTERED)).filter(|it| it.exists());
    let files = agy_tui::files(
        directory,
        name,
        meridian,
        prompt.as_deref(),
        registered.as_deref(),
    );
    for (path, text) in files {
        fs::create_dir_all(path.parent().expect("it is in one"))?;
        fs::write(path, text)?;
    }
    Ok(made)
}

/// The chat isn't opened then: without one of their files it could run what their hooks or permissions forbid.
fn unlinked(target: &Path, directory: &Path, why: &io::Error) -> io::Error {
    let advice = match why.kind() {
        io::ErrorKind::NotFound => "It leads nowhere. Repair it, or move it away".to_owned(),
        io::ErrorKind::CrossesDevices => format!(
            "Windows links a file only within one drive, and {} is on another one. Set MERIDIAN_NEXT_HOME to a directory on the \
             drive of your .gemini",
            directory.display()
        ),
        _ => {
            "See to it that you can read it and that its drive is NTFS, or move it away".to_owned()
        }
    };
    let target = target.display();
    let text =
        format!("this chat can't have your {target}: {why}. {advice}, then start the chat again");
    io::Error::new(why.kind(), text)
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
        let mut looks = self.look(agy);
        let mut shown = None;
        // It comes again with each look, so one that the daemon doesn't take is told it once more.
        while looks.changed().await.is_ok() {
            let seen = looks.borrow_and_update().clone();
            if let Some(native_id) = seen
                && shown.as_ref() != Some(&native_id)
                && report(client, chat.clone(), native_id.clone())
                    .await
                    .is_ok()
            {
                follower.run(|chat| {
                    chat.switched(native_id.clone());
                    chat.lacks(&native_id, Some(HeldUp::NotWithThisCli));
                });
                shown = Some(native_id);
            }
        }
        // The chat goes on without.
        pending().await
    }

    /// What is on the screen, said at each look. On a thread of its own: a look may take long, or never end
    /// (`platform::open_in`), and nobody may wait for that, least of all the end of the chat.
    fn look(&self, agy: u32) -> watch::Receiver<Option<String>> {
        let (seen, looks) = watch::channel(None);
        let presence = self.persons.join(agy_tui::PRESENCE);
        spawn(move || {
            while !seen.is_closed() {
                let shown = on_screen(agy, &presence);
                let pause = match shown {
                    Some(_) => NEXT_LOOK,
                    None => FIRST_LOOK,
                };
                seen.send_replace(shown);
                sleep(pause);
            }
        });
        looks
    }

    /// What of this launch isn't the person's own by now, for them to read: a link that was replaced or is gone, and what is new.
    pub fn differs(&self) -> Option<String> {
        let mut paths: BTreeSet<_> = self.made.keys().cloned().collect();
        for place in agy_tui::OWN.map(Path::new) {
            let here = entries(&self.directory.join(place)).unwrap_or_default();
            paths.extend(here.into_iter().map(|it| place.join(it)));
        }
        let differing = paths.iter().filter_map(|path| {
            let here = self.directory.join(path);
            let what = match self.made.get(path) {
                Some(Some(target)) if is_link(target, &here) => return None,
                Some(None) => return None,
                Some(Some(_)) if here.symlink_metadata().is_ok() => "is another one than yours",
                Some(Some(_)) => "is gone here",
                None => "is only here",
            };
            Some(format!("{} {what}", path.display()))
        });
        let differing: Vec<_> = differing.collect();
        (!differing.is_empty()).then(|| {
            format!(
                "this chat's {} differs from yours, and that counts for this chat alone: {}. It is kept in {}. What is to count \
                 everywhere, set it in agy itself, without Meridian",
                agy_tui::PERSONS,
                differing.join(", "),
                self.directory.display()
            )
        })
    }
}

/// Nobody knows while it holds two, as when it goes from one to the other.
fn on_screen(agy: u32, presence: &Path) -> Option<String> {
    let held = open_in(agy, presence).ok()?;
    let mut held = held
        .iter()
        .filter(|it| it.extension() == Some(OsStr::new("lock")));
    let native_id = held.next()?.file_stem()?.to_str()?;
    held.next().is_none().then(|| native_id.to_owned())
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
