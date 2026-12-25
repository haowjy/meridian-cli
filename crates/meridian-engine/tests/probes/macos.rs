use crate::unix::{Group, MARKER, Stray, has_marker, helper, worker_outlives_killed_daemon};
use crate::wait_until;
use std::io;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// From `<sys/proc_info.h>`; the libc crate doesn't have it.
const PROC_PGRP_ONLY: u32 = 2;

/// Seconds and microseconds since the epoch.
fn birth(pid: u32) -> io::Result<(u64, u64)> {
    // SAFETY: the kernel writes at most the size it is given into `info`.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = size_of_val(&info) as i32;
        let written = libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        );
        if written != size {
            return Err(io::Error::last_os_error());
        }
        Ok((info.pbi_start_tvsec, info.pbi_start_tvusec))
    }
}

fn sysctl(name: &mut [i32], buffer: &mut [u8]) -> io::Result<usize> {
    let mut size = buffer.len();
    // SAFETY: the kernel writes at most `size` bytes into `buffer` and updates `size`.
    let result = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as u32,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(size)
}

/// Every string the kernel returns after the arguments: the environment, then possibly the
/// loader's own `name=value` strings. Where macOS hides an environment, this succeeds without it.
pub fn read_env(pid: u32) -> io::Result<Vec<String>> {
    let mut argmax = [0u8; 4];
    sysctl(&mut [libc::CTL_KERN, libc::KERN_ARGMAX], &mut argmax)?;
    let mut buffer = vec![0u8; i32::from_ne_bytes(argmax) as usize];
    let size = sysctl(
        &mut [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32],
        &mut buffer,
    )?;
    let truncated = || io::Error::new(io::ErrorKind::UnexpectedEof, "short KERN_PROCARGS2");
    let (count, rest) = buffer[..size].split_first_chunk().ok_or_else(truncated)?;
    let argc = i32::from_ne_bytes(*count) as usize;
    // The executable's path, NUL padding, then `argc` arguments, some possibly empty.
    let path_end = rest
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(truncated)?;
    let padding = rest[path_end..]
        .iter()
        .position(|byte| *byte != 0)
        .ok_or_else(truncated)?;
    Ok(rest[path_end + padding..]
        .split(|byte| *byte == 0)
        .skip(argc)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect())
}

/// Names only: the values may be the CI job's secrets.
fn names(env: &[String]) -> Vec<&str> {
    env.iter()
        .map(|entry| entry.split('=').next().unwrap_or_default())
        .collect()
}

fn executable(pid: u32) -> String {
    let mut buffer = vec![0u8; 4096];
    // SAFETY: the kernel writes at most the size it is given into `buffer`.
    let length =
        unsafe { libc::proc_pidpath(pid as i32, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        return io::Error::last_os_error().to_string();
    }
    String::from_utf8_lossy(&buffer[..length as usize]).into_owned()
}

fn group_members(pgrp: u32) -> Vec<u32> {
    let mut pids = [0i32; 1024];
    // SAFETY: the kernel writes at most the size it is given into `pids`.
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_PGRP_ONLY,
            pgrp,
            pids.as_mut_ptr().cast(),
            size_of_val(&pids) as i32,
        )
    };
    assert!(bytes >= 0, "proc_listpids: {}", io::Error::last_os_error());
    pids[..bytes as usize / size_of::<i32>()]
        .iter()
        .filter(|pid| **pid > 0)
        .map(|pid| *pid as u32)
        .collect()
}

#[test]
fn probe_macos_read_env_normal_child() {
    const ATTEMPT: &str = "probe-mac-1";
    let group = Group::spawn(helper(&["sleep", "30000"]).env(MARKER, ATTEMPT)).unwrap();
    group.ready();
    let born = birth(group.pid()).expect("read the birth time");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let env = read_env(group.pid()).expect("KERN_PROCARGS2");
    let readable = has_marker(&env, ATTEMPT);
    probe!(
        "normal child {}: born {}.{:06}, {} strings, marker readable={readable}",
        group.pid(),
        born.0,
        born.1,
        env.len()
    );
    assert_eq!(birth(group.pid()).unwrap(), born);
    assert!(now.as_secs().abs_diff(born.0) < 60);
    assert!(readable);
}

#[test]
fn probe_macos_read_env_cleared() {
    let group = Group::spawn(helper(&["sleep", "30000"]).env_clear()).unwrap();
    group.ready();
    let env = read_env(group.pid());
    match &env {
        Ok(env) => probe!("cleared environment: Ok, strings named {:?}", names(env)),
        Err(error) => probe!("cleared environment: Err({error})"),
    }
    assert!(
        !env.unwrap_or_default()
            .iter()
            .any(|entry| entry.starts_with(MARKER))
    );
}

#[test]
fn probe_macos_read_env_system_binaries() {
    const ATTEMPT: &str = "probe-mac-sys";
    let sip = Command::new("/usr/bin/csrutil").arg("status").output();
    probe!(
        "csrutil: {}",
        sip.map_or_else(
            |error| error.to_string(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned()
        )
    );
    // The shells wait on their stdin, which the probe holds open. `node` comes from PATH and stands
    // for what isn't Apple's: the CLIs themselves run on it, or are signed as it is.
    let commands: [&[&str]; 6] = [
        &["/bin/sleep", "30"],
        &["/usr/bin/env", "sleep", "30"],
        &["/usr/bin/python3", "-c", "import time; time.sleep(30)"],
        &["/bin/bash", "-c", "read line"],
        &["/bin/zsh", "-c", "read line"],
        &["node", "-e", "setTimeout(() => {}, 30000)"],
    ];
    let (mut readable, mut unreadable, mut failed, mut skipped) = (0, 0, 0, 0);
    for argv in commands {
        let mut command = Command::new(argv[0]);
        command.args(&argv[1..]).env(MARKER, ATTEMPT);
        let group = match Group::spawn(&mut command) {
            Ok(group) => group,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                probe!("{}: skipped, not installed", argv[0]);
                skipped += 1;
                continue;
            }
            Err(error) => panic!("{}: {error}", argv[0]),
        };
        // `env` and Apple's python3 become another program first.
        std::thread::sleep(Duration::from_secs(2));
        let result = read_env(group.pid());
        let running = executable(group.pid());
        match result {
            Ok(env) if has_marker(&env, ATTEMPT) => {
                readable += 1;
                probe!("{} (running {running}): marker READABLE", argv[0]);
            }
            Ok(env) => {
                unreadable += 1;
                probe!(
                    "{} (running {running}): Ok but marker HIDDEN, strings named {:?}",
                    argv[0],
                    names(&env)
                );
            }
            Err(error) => {
                failed += 1;
                probe!("{} (running {running}): Err({error})", argv[0]);
            }
        }
    }
    probe!(
        "system binaries: readable={readable} hidden={unreadable} errno={failed} skipped={skipped}"
    );
}

#[test]
fn probe_macos_pgrp_enumeration() {
    const ATTEMPT: &str = "probe-mac-pgrp";
    let mut group =
        Group::spawn(helper(&["spawn-child", "30000", "--exit-leader"]).env(MARKER, ATTEMPT))
            .unwrap();
    let leader = group.pid();
    let survivor = Stray {
        pid: group.ready()[1],
        marker: ATTEMPT,
    };
    group.await_exit();
    let before = group_members(leader);
    probe!(
        "leader {leader} exited, not collected: group lists {before:?}, leader listed={}",
        before.contains(&leader)
    );
    assert!(before.contains(&survivor.pid));
    group.reap();
    let after = group_members(leader);
    let readable = survivor.alive();
    probe!("leader collected: group lists {after:?}, survivor's marker readable={readable}");
    assert_eq!(after, [survivor.pid]);
    assert!(readable);
    drop(survivor);
    let emptied = wait_until(Duration::from_secs(5), || group_members(leader).is_empty());
    probe!("survivor killed: group empty after {emptied:?}");
    assert!(emptied.is_some());
}

#[test]
fn probe_macos_worker_outlives_daemon_and_starts_daemon() {
    worker_outlives_killed_daemon("probe-mac-worker");
}
