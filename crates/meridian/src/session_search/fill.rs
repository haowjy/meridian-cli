//! `session index`: brings the index of conversations up to date and ends. An import starts one, and so does a search that finds something new
//! or changed ([`start`]). One runs at a time, apart from whoever started it.
//!
//! It asks the daemon which conversations there are and looks at the files of all of them, so it also finds what was said without
//! Meridian. What it has read is kept every two seconds ([`KEEP`]), each conversation whole or not at all, and that is what a kill costs.

use super::index::{Index, Known, delete_others, delete_own, is_damaged};
use super::{Kept, Key, Scope, conversations, units};
use crate::client::Client;
use meridian::image::Image;
use meridian::limits::Origin;
use meridian::transcripts::{self, Place};
use meridian::transport::Home;
use meridian::wire::{ClientRequest, now_ms};
use meridian::{ShimLock, be_low_priority, detach_daemon};
use meridian_engine::adapter::HarnessKind;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub const ANEW: &str = "--anew";
/// Set when started in the background so it never resurrects a daemon that was stopped meanwhile.
const BACKGROUND: &str = "MERIDIAN_NEXT_SEARCH_BACKGROUND";
/// What was read is kept so often.
const KEEP: Duration = Duration::from_secs(2);

pub const USAGE: &str = "\
usage:
  meridian-next session index [--anew]

  Bring the index for `session search` up to date. Searches do that by themselves, in the background; this shows what goes wrong.

  --anew                  delete it first, and make it again from all conversations";

/// Start one in the background, unless one runs. It gets nothing of this program's: no agent's identity, as it goes on after that.
pub fn start(home: &Home, anew: bool) -> io::Result<()> {
    if matches!(ShimLock::is_free(&home.run("search.lock")), Ok(false)) {
        return Ok(());
    }
    let mut args = vec!["session".into(), "index".into()];
    args.extend(anew.then(|| ANEW.into()));
    let mut environment = home.environment();
    environment.push((BACKGROUND.into(), "1".into()));
    detach_daemon(&Image::own(home)?.path, &args, &environment, None).map(drop)
}

pub async fn run(anew: bool) -> io::Result<ExitCode> {
    let home = Home::from_environment()?;
    let client = Client {
        origin: Origin::owner(),
        machine: None,
        asks_person: false,
        may_start: std::env::var_os(BACKGROUND).is_none(),
    };
    // The home's directories are the daemon's to make.
    client.ask(ClientRequest::Ping).await?;
    let Some(_lock) = ShimLock::try_acquire(&home.run("search.lock"))? else {
        println!("The index is being brought up to date already.");
        return Ok(ExitCode::SUCCESS);
    };
    be_low_priority();
    let state = home.root.join("state");
    if anew {
        delete_own(&state)?;
    }
    let all = Scope {
        global: true,
        ..Scope::default()
    };
    let (mut may_begin_again, mut problem) = (true, None);
    let (mut index, mut kept, mut total_read) = loop {
        let kept = conversations(&client, &all).await?;
        let done = Index::open_or_make(&state).and_then(|mut index| {
            let read = go_through(&mut index, &kept, &mut problem)?;
            Ok((index, read))
        });
        match done {
            Ok((index, read)) => break (index, kept, read),
            Err(why) if is_damaged(&why) && may_begin_again => {
                may_begin_again = false;
                delete_own(&state)?;
            }
            Err(why) => return Err(why),
        }
    };
    if total_read > 0 {
        kept = conversations(&client, &all).await?;
        total_read += go_through(&mut index, &kept, &mut problem)?;
    }
    // On Windows a search may still have one open.
    let _ = delete_others(&state);
    println!(
        "{} read, of {} in all.",
        transcripts::count(total_read, "conversation"),
        kept.len()
    );
    match problem {
        Some(why) => Err(why),
        None => Ok(ExitCode::SUCCESS),
    }
}

/// Read what is new or has changed, the newest first. Returns how many were read in this round.
fn go_through(
    index: &mut Index,
    kept: &[Kept],
    problem: &mut Option<io::Error>,
) -> io::Result<usize> {
    let mut kept_at = Instant::now();
    let mut known = index.known()?;
    let mut stores: HashMap<(HarnessKind, &str), Option<HashMap<String, Place>>> = HashMap::new();
    let mut read_here = 0;
    for it in kept {
        let places = stores
            .entry((it.key.cli, &it.key.store))
            .or_insert_with(|| {
                transcripts::places(it.key.cli, Path::new(&it.key.store))
                    .map_err(|why| *problem = Some(why))
                    .ok()
            });
        let was = known.remove(&it.key);
        let Some(places) = places else {
            continue;
        };
        let place = places.get(&it.key.id);
        if !is_changed(it, was.as_ref(), place) {
            continue;
        }
        read_here += 1;
        index.begin()?;
        read(index, it, place)?;
        if kept_at.elapsed() > KEEP {
            index.keep()?;
            kept_at = Instant::now();
        }
    }
    for gone in known.values() {
        index.begin()?;
        index.forget(gone)?;
    }
    index.mark_checked(now_ms())?;
    index.keep()?;
    Ok(read_here)
}

fn path_of(place: Option<&Place>) -> String {
    match place {
        Some(Place::Files(files)) => files
            .first()
            .map(|it| it.to_string_lossy().into_owned())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn is_changed(kept: &Kept, was: Option<&Known>, place: Option<&Place>) -> bool {
    let Some(was) = was else {
        return true;
    };
    match place.and_then(Place::stamp) {
        Some(stamp) => stamp != was.stamp || path_of(place) != was.path,
        // Looked for once after each time that its thread did something.
        None => !was.missing || kept.updated_ms > was.seen_ms,
    }
}

fn read(index: &mut Index, kept: &Kept, place: Option<&Place>) -> io::Result<()> {
    let Key { store, id, .. } = &kept.key;
    // Both are from before it is read: what comes while it is being read makes it changed again.
    let seen_ms = now_ms();
    let stamp = place.and_then(Place::stamp).unwrap_or_default();
    let path = path_of(place);
    index.replace(&kept.key, &path, &stamp, seen_ms, |tell| {
        let Some(place) = place else {
            return false;
        };
        let Ok(Some(transcript)) = transcripts::find_at(kept.key.cli, Path::new(store), id, place)
        else {
            return false;
        };
        units::read(transcript, tell).is_ok()
    })
}
