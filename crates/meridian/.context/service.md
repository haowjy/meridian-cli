# How a daemon is started

From a command, from a shim, and as the home's service.

- **`Home::start_daemon` is the one place a daemon is started from** (`transport.rs`), and whether a home has a
  service is said by a file in the home alone (`Home::has_service`), never by what the system has.
- **A daemon has to see the CLIs' processes**, or it takes each for dead. So none is started from a sandbox that hides
  them, as `agy`'s does on Linux (`platform::pid_namespace`): the spawn's shim starts it.
- **The exit code of `daemon --service` is what the system goes by**: 0 only when it was told to stop. The unit, the
  plist and `tasks.rs` each say so; change them together.
- **A stop request's connection closes only after the daemon has marked its index stopped, closed it and released
  `daemon.lock`.** The daemon drops the other requests with its local tasks, which happens before that.
