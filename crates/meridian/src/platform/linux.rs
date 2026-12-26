use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Stdio};

/// Start the daemon as a transient user service, so that it isn't in the control group of whoever
/// started it and doesn't end with that. False when no user service manager took it.
pub fn start_service(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> bool {
    let mut command = Command::new("systemd-run");
    command.args([
        "--user",
        "--quiet",
        "--collect",
        "--working-directory=/",
        "--property=Type=exec",
        // By default the service's end would kill everything it started, workers included,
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
    command
        .arg(OsStr::new("--"))
        .arg(image)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
