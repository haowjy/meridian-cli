use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Stdio};

/// Whether systemd keeps this user's services when the user has logged out everywhere. What `loginctl` sets is a file.
pub fn lingers() -> bool {
    Path::new("/var/lib/systemd/linger")
        .join(super::login_name())
        .exists()
}

/// The user's systemd ends then, with all that is in its control group: the daemon and, `setsid` or not, its shims. That is
/// so with the service and without, as [`start_service`] too starts it there.
pub fn ends_at_logout() -> Option<(&'static str, &'static str)> {
    // SAFETY: it only reads this process's user.
    let manager = format!("/user@{}.service/", unsafe { libc::geteuid() });
    let groups = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let is_in_it = groups.contains(&manager);
    (is_in_it && !lingers()).then_some((
        "logging out of this machine everywhere ends Meridian's daemon and every agent it runs",
        "To have them go on, and the daemon start with the machine, run: loginctl enable-linger",
    ))
}

/// Start the daemon as a transient user service, so that it isn't in the control group of whoever
/// started it and doesn't end with that. Returns the service's name, and `None` when no user service manager took it.
pub fn start_service(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> Option<String> {
    // The same process may start one more.
    let now = std::time::UNIX_EPOCH.elapsed().ok()?.as_nanos();
    let unit = format!("meridian-detached-{}-{now}", std::process::id());
    let mut command = Command::new("systemd-run");
    command.arg(format!("--unit={unit}")).args([
        "--user",
        "--quiet",
        "--collect",
        "--working-directory=/",
        "--property=Type=exec",
        // By default the service's end would kill everything it started, shims included,
        // and OOMPolicy=stop would stop the daemon when one agent is OOM-killed.
        "--property=KillMode=process",
        "--property=OOMPolicy=continue",
    ]);
    if let Some(log) = log {
        let mut property = OsString::from("--property=StandardError=append:");
        property.push(log);
        command.arg(property);
    }
    command.env_clear();
    for variable in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        command.envs(std::env::var_os(variable).map(|value| (variable, value)));
    }
    for (name, value) in env {
        // By name only, so that no value shows in the process list.
        let mut option = OsString::from("--setenv=");
        option.push(name);
        command.arg(option).env(name, value);
    }
    let started = command
        .arg(OsStr::new("--"))
        .arg(image)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    started.then_some(unit)
}
