use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use meridian_harness::LogRecord;

pub use meridian_hold_client::{
    Admission, Body, Identity, KILL_GRACE, Launch, Lock, Reader, Record, Writer, admit,
    lock_status, warm_deadline,
};

use crate::{platform, state::End};

pub fn start(
    holder: &Path,
    log: &Path,
    socket: &Path,
    cwd: &Path,
    argv: &[String],
    env: BTreeMap<String, OsString>,
) -> Result<Launch> {
    let file = meridian_hold_client::create_locked_log(log)?;
    super::crash("after_log_created");
    let launch = meridian_hold_client::spawn_holder(holder, log, file, socket, cwd, argv, env)?;
    super::crash("before_holder_answer");
    Ok(launch)
}

pub fn sweep(identity: &Identity) -> Result<bool> {
    let pid = i32::try_from(identity.harness).context("harness pid out of i32 range")?;
    platform::sweep(pid, &identity.harness_birth)
}

// Called only after the writer lock is free. A damaged record cannot certify exit.
pub fn fault_exit(log: PathBuf, mut identity: Option<Identity>) -> Result<End> {
    let mut incomplete_cleanup = true;
    if let Ok(mut reader) = Reader::open(log) {
        loop {
            match reader.next_record() {
                Ok(Some(Record {
                    seq: 1,
                    body: Body::Start(start),
                    ..
                })) => {
                    identity.get_or_insert(start);
                }
                Ok(Some(Record {
                    body: Body::Log(LogRecord::Exit(exit)),
                    ..
                })) => {
                    return Ok(End {
                        code: exit.code,
                        signal: exit.signal,
                        incomplete_cleanup: exit.incomplete_cleanup,
                        reason: None,
                    });
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    // A holder cannot release the harness before logging start.
                    incomplete_cleanup = reader.seq != 0 || identity.is_some();
                    break;
                }
                Err(_) => break,
            }
        }
        if let Some(identity) = identity {
            incomplete_cleanup = !sweep(&identity)?;
        }
    }
    Ok(End {
        code: None,
        signal: None,
        incomplete_cleanup,
        reason: Some("holder exit could not be replayed".into()),
    })
}
