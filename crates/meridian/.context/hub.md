# The hub

Joining one, trust, draining, and the hub's own server.

- **A hub is a server where one person's machines find each other.** A *home* is one Meridian state directory, and to
  a hub one machine, with an ID in `machine.json` and a signing key in `hub/device.key`. A *copy* or *clone* is a
  second home with the same ID and key. When both run, the hub shuts both out (*quarantine*) until its owner runs `hub
  unquarantine`. A machine that *drains* starts nothing new. A machine's *kind* is `machine`, a computer of the
  owner's, or a sandbox (`Kind::Sandbox`), a throwaway one.
- **`src/hub/` holds the protocol and the hub server** (`meridian-next hub serve`).
  The daemon's side of the connection is `daemon/link.rs`.
- **Nothing a hub says is authority, and none of it decides which machine is meant.** A machine is named by its ID, or
  by a name that this machine holds: its own in `machine.json`, and those in `trusted-peers.json`
  (`Daemon::machine_called`). What the hub calls it is only shown. A name that means two is refused.
- **Whatever changes the device key or `[hub]` holds what `Daemon::change_hub` returns** meanwhile, and only
  `follow_hub` starts the link. Else a mere `hub status` during `leave` connects with the key that is being given up,
  and that undoes the leaving at the hub.
- **A machine is one key for good.** It keeps `hub/device.key` when it leaves, and joins the next hub with it, so those that trust it needn't
  do so again. A hub gives an ID that it knows another key only after its owner has revoked the one before, as after a lost key; so never
  make a new key where the old one may still count. A home that was copied is a machine of its own once its `machine.json` is deleted.
- **A request that depends on what `config.toml` says at this moment calls `reread_user_configuration` first.** All
  others go by the files' modification times, which miss a change made a moment ago.
- **Only the owner changes anything about the hub.** A new `hub` request is for the owner alone unless it only reads,
  and none has a `remote_scope`. `token create`, `revoke` and `unquarantine` go to the hub, which can't tell who asks,
  so the command line refuses an agent those.
- **Draining is checked where work begins** (`takes_new_work`), right before the process is journaled. A new way to
  start or wake a CLI has to check it too. `drained` is worked out, never stored.
- **An enrollment token stays on the machine that enrolls.** Never send it or suggest it as an argument, and print it
  only in `token create`.
