# The hub

Joining one, trust, draining, and the hub's own server.

- **A hub is a server where one person's machines find each other.** A *home* is one Meridian state directory, and to
  a hub one machine, with an ID in `machine.json` and a signing key in `hub/device.key`, where the hub that it is in stands too. A *copy* or *clone* is a
  second home with the same ID and key. When both run, the hub shuts both out (*quarantine*) until its owner runs `hub
  unquarantine`. A machine that *drains* starts nothing new. A machine's *kind* is `machine`, a computer of the
  owner's, or a sandbox (`Kind::Sandbox`), a throwaway one.
- **`src/hub/` holds the protocol and the hub server** (`meridian-next hub serve`).
  The daemon's side of the connection is `daemon/link.rs`.
- **Nothing a hub says is authority, and none of it decides which machine is meant.** A machine is named by its ID, or
  by a name that this machine holds: its own in `machine.json`, and those in `trusted-peers.json`
  (`Daemon::machine_called`). What the hub calls it is only shown. A name that means two is refused.
- **`hub/device.key` alone says whether this machine is in a hub, and in which**: address, ID and certificate, written in one go with the
  key that this hub has taken. So no state has one without the other, and `[hub]` in `config.toml` has only what a person sets: tags,
  and what other machines may do here. A key that is to replace it waits in `next`, and until a hub has taken that, this machine is what
  it was.
- **Whatever changes that file's key or hub holds what `Daemon::change_hub` returns** meanwhile, and only
  `follow_hub` starts the link. Else a mere `hub status` during `leave` connects with the key that is being given up,
  and that undoes the leaving at the hub.
- **A machine is one key for good.** It keeps `hub/device.key` when it leaves, and joins the next hub with it, so those that trust it needn't
  do so again. A hub gives an ID that it knows another key only after its owner has revoked the one before, as after a lost key; so never
  make a new key where the old one may still count. A home that was copied is a machine of its own once its `machine.json` is deleted.
- **A machine's kind is in what its key signed.** So `hub join --kind` with another one makes a new key, which the hub takes only after
  the old one was revoked. Without `--kind` a machine joins as what it was before: another default would cost a sandbox its key.
- **Only the owner changes anything about the hub.** A new `hub` request is for the owner alone unless it only reads,
  and none has a `remote_scope`. `token create`, `revoke` and `unquarantine` go to the hub, which can't tell who asks,
  so the command line refuses an agent those. **The hub's address never goes into a shared message or problem**: it can
  hold a password, so it stands only in `HubStatus::url`, which is cleared for non-owners.
- **Draining is checked where work begins** (`takes_new_work`), right before the process is journaled. A new way to
  start or wake a CLI has to check it too. `drained` is worked out, never stored.
- **An enrollment token stays on the machine that enrolls.** Never send it or suggest it as an argument, and print it
  only in `token create`.
