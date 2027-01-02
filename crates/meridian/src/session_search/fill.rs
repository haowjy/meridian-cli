//! `session index`: brings the index of conversations up to date and ends. An import starts one, and so does a search that finds something new
//! or changed ([`start`]). One runs at a time, apart from whoever started it.
//!
//! It asks the daemon which conversations there are and looks at the files of all of them, so it also finds what was said without
//! Meridian. What it has read is kept every two seconds ([`KEEP`]), each conversation whole or not at all, and that is what a kill costs.

use super::index::{Index, Known, Missing, delete_others, delete_own, is_damaged};
use super::{Kept, Key, Scope, conversations, units};
use crate::client::Client;
use meridian::image::Image;
use meridian::limits::Origin;
use meridian::transcripts::{self, Place};
use meridian::transport::Home;
use meridian::wire::{ClientRequest, now_ms};
use meridian::{ShimLock, be_low_priority, detach_daemon};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub const ANEW: &str = "--anew";
/// After so long it asks again what there is, newest first: a first fill takes minutes, and its person goes on meanwhile.
const TURN: Duration = Duration::from_secs(2);
/// Once it isn't brisk any more, what was read is kept so often.
const KEEP: Duration = Duration::from_secs(2);
/// What was said just now is in by then, and a search waits for that. Whatever takes longer keeps nobody from working.
const BRISK: Duration = Duration::from_millis(300);

pub const USAGE: &str = "  meridian-next session index [--anew]
      Bring the index for `session search` up to date. Searches do that by themselves, in the background; this shows what goes wrong.
      --anew                       delete it first, and make it again from all conversations
";

fn lock(home: &Home) -> PathBuf {
    home.run("search.lock")
}

/// Whether one is at it now.
pub fn is_running(home: &Home) -> bool {
    matches!(ShimLock::is_free(&lock(home)), Ok(false))
}

/// Start one in the background, unless one runs. It gets nothing of this program's: no agent's identity, as it goes on after that.
pub fn start(home: &Home, anew: bool) -> io::Result<()> {
    if is_running(home) {
        return Ok(());
    }
    let mut args = vec!["session".into(), "index".into()];
    args.extend(anew.then(|| ANEW.into()));
    detach_daemon(&Image::own(home)?.path, &args, &home.environment(), None).map(drop)
}

pub async fn run(anew: bool) -> io::Result<ExitCode> {
    let begun = Instant::now();
    let home = Home::from_environment()?;
    let client = Client {
        origin: Origin::owner(),
        machine: None,
        asks_person: false,
    };
    // The home's directories are the daemon's to make.
    client.ask(ClientRequest::Ping).await?;
    let Some(_lock) = ShimLock::try_acquire(&lock(&home))? else {
        println!("The index is being brought up to date already.");
        return Ok(ExitCode::SUCCESS);
    };
    let mut kept = conversations(&client, &Scope::everything()).await?;
    let state = home.root.join("state");
    if anew {
        delete_own(&state)?;
    }
    let mut may_begin_again = true;
    let mut filling = Filling {
        brisk_until: Some(begun + BRISK),
        ..Filling::default()
    };
    loop {
        let done = Index::open_or_make(&state).and_then(|it| filling.go_through(it, &kept));
        match done {
            Ok(true) => break,
            Ok(false) => {}
            Err(why) if is_damaged(&why) && may_begin_again => {
                may_begin_again = false;
                delete_own(&state)?;
            }
            Err(why) => return Err(why),
        }
        kept = conversations(&client, &Scope::everything()).await?;
    }
    // On Windows a search may still have one open.
    let _ = delete_others(&state);
    println!(
        "{} read, of {} in all.",
        transcripts::count(filling.read, "conversation"),
        kept.len()
    );
    match filling.problem {
        Some(why) => Err(why),
        None => Ok(ExitCode::SUCCESS),
    }
}

#[derive(Default)]
struct Filling {
    brisk_until: Option<Instant>,
    read: usize,
    /// Why a store couldn't be looked at. The others can.
    problem: Option<io::Error>,
}

impl Filling {
    /// Read what is new or has changed, the newest first. Returns whether that was all.
    fn go_through(&mut self, mut index: Index, kept: &[Kept]) -> io::Result<bool> {
        let until = Instant::now() + TURN;
        let mut kept_at = Instant::now();
        let mut known = index.known()?;
        let mut stores: HashMap<(&str, &str), Option<HashMap<String, Place>>> = HashMap::new();
        for it in kept {
            let places = stores.entry((&it.key.cli, &it.key.store));
            let places = places.or_insert_with(|| {
                let places = transcripts::places(it.cli, Path::new(&it.key.store));
                places.map_err(|why| self.problem = Some(why)).ok()
            });
            let was = known.remove(&it.key);
            let Some(places) = places else {
                continue;
            };
            let place = places.get(&it.key.id);
            if !is_changed(it, was.as_ref(), place) {
                continue;
            }
            self.slow_down();
            self.read += 1;
            index.begin()?;
            read(&mut index, it, place)?;
            if kept_at.elapsed() > KEEP || self.brisk_until.is_some() {
                index.keep()?;
                kept_at = Instant::now();
            }
            if Instant::now() > until {
                index.keep()?;
                return Ok(false);
            }
        }
        index.keep()?;
        for gone in known.values() {
            index.forget(gone)?;
        }
        Ok(true)
    }

    fn slow_down(&mut self) {
        if self.brisk_until.is_some_and(|it| Instant::now() > it) {
            self.brisk_until = None;
            be_low_priority();
        }
    }
}

fn is_changed(kept: &Kept, was: Option<&Known>, place: Option<&Place>) -> bool {
    let Some(was) = was else {
        return true;
    };
    match place.and_then(Place::stamp) {
        // What couldn't be read may have been so for a moment.
        Some(stamp) => stamp != was.stamp || was.missing == Some(Missing::Unreadable),
        // Looked for once after each time that its thread did something.
        None => was.missing != Some(Missing::Gone) || kept.updated_ms > was.seen_ms,
    }
}

fn read(index: &mut Index, kept: &Kept, place: Option<&Place>) -> io::Result<()> {
    let Key { store, id, .. } = &kept.key;
    // Both are from before it is read: what comes while it is being read makes it changed again.
    let seen_ms = now_ms();
    let stamp = place.and_then(Place::stamp).unwrap_or_default();
    let path = match place {
        Some(Place::Files(files)) => files.first().map(|it| it.to_string_lossy().into_owned()),
        _ => None,
    };
    let path = path.unwrap_or_default();
    index.replace(&kept.key, &path, &stamp, seen_ms, |tell| {
        let place = place.ok_or(Missing::Gone)?;
        let found = transcripts::find_at(kept.cli, Path::new(store), id, place);
        let found = found.map_err(|_| Missing::Unreadable)?;
        let transcript = found.ok_or(Missing::Gone)?;
        let read = units::read(transcript, tell);
        read.map(drop).map_err(|_| Missing::Unreadable)
    })
}
