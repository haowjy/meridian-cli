# meridian

`meridian-next`: Meridian's daemon, its shims and its command line, built beside Python Meridian. It has
its own home, `$MERIDIAN_NEXT_HOME` or `~/.meridian-next`, and never touches Python's: it reads
`MERIDIAN_HOME` only to refuse a home that is the same directory. Design: `processes.md` and `state.md` in
the Rust rewrite's design folder.

A **shim** is the process between the daemon and one CLI, as containerd's is for a container: it starts the
CLI, holds its input and output, writes its log, and runs on when the daemon restarts. The small `meridian`
put first on a CLI's `PATH` is a launcher (`Home::launchers`), not a shim.

- **The shim's part of `wire.rs` is frozen from the first release**: what its stdin carries, the greeting,
  the commands and the log's lines. A shim keeps its build while daemons are replaced, so either side
  may be the older one. Add a name; never change or reuse one.
- **The frozen events alone decide every outcome**, so a reader skips one it doesn't know. A CLI's
  shim takes the five commands and a server's only `SERVER_COMMANDS`; check `ShimHello::commands` before
  sending any other.
- **A shim is started from the daemon's own running file** (`platform::running_image`), never from the
  installed path, which may hold another build by then. macOS can't run a file that was replaced, so
  there it can still happen. The shim is told the installed path only to start a daemon from.
- **The shim logs that it took a command before it acts on it**, and the daemon journals
  `cli.authorized` before it sends `start`. Swapping either order lets a crash run something twice, or
  leaves a CLI nobody knows of.
- **The shim is the engine's host** (`meridian-engine`'s `core::Engine`): all it adds is the log, the pipes
  and the connection. A step's events are in the log before its lines go to the CLI, and one step is one
  write. An event exists once, in the engine's `events.rs`; `LogEvent` adds only what a shim alone knows.
- **After `harness.exited` an assignment ends only with its process.** Until cleanup is done nobody can say why the
  CLI died, and the lines just before it look like an ordinary failure.
- **The daemon leaves by itself once the path it was launched from holds another file** (`image.rs`), and
  finishes handing out launches first: no other daemon has those environments. It watches that path with its
  links, never the resolved one, and never takes one from a client.
- **A message to a closing CLI isn't accepted until the old CLI is gone.** So when the daemon is replaced
  meanwhile, the client asks the next one again, environment included, and nothing is lost. One whose client
  leaves first is dropped, with nothing journaled.
- **The daemon learns what a CLI did only from the log**, never from the connection, which says no more
  than "read it". So a restarted daemon catches up the same way.
- **A dropped connection means nothing; a free lock on the log means a dead shim.** After one, the log
  is read to its end before the process is declared ended.
- **`daemon/state.rs` decides and does no I/O.** What it says must follow from the journal, the log and,
  for a cancel, the journal of the thread it was asked of, so that a restarted daemon says the same.
  `start` and `close` are worked out there; every other command is journaled before it is sent.
  `tests/state_trace.rs` holds it to that, and to what the engine's core says, over generated lives of a
  thread. The module is public only for that test.
- **One journal line is one step.** Facts that must not be seen apart go in one `record` call, with the
  client's request key. An execution's text is written to `answers/` before the line that names it.
- **A thread is marked open in the index before its journal is written**, since a start reads only those.
  `Thread::append` is the one place that writes a journal, and does both.
- **Clients are answered once the open threads' journals are read; logs come after.** A log is read in
  pieces of 2 ms, one piece at a time for all threads (`Daemon::take_in`), because one long log would
  hold up everyone. Until `Thread::behind` is false the state is old: a request about that thread waits
  (`caught_up`), all but a cancel, and nothing is decided from it (`follow_up`).
- **What follows from a change is worked out from how things stand** (`Daemon::follow_up`: assignments that end,
  cancels that are complete), never in the path that saw the change. A write can fail, and that path runs
  once. Only a process's own end is tried again by its supervisor.
- **No text from an agent goes on the wire uncut.** A line there has 4 MiB at most, and one that is
  longer never arrives. `daemon/room.rs` cuts what a reply carries and names the file with all of it.
- **Who asks is settled in `daemon/callers.rs`, and what they may do in `daemon/requests.rs` with `limits.rs`**, after the request's last `await`
  and before anything is journaled: a cancel, or a link that leads elsewhere, makes an earlier answer old.
  A bad token is refused, never taken for the owner. A Python session inside one of our processes presents
  both and gets the narrower of the two.
- **A note is marked with its sender** (`Caller::introduction`). Nothing else tells an agent that it isn't
  its user speaking.
- **The daemon is one thread, and that is its lock.** Deciding and journaling may have no `await` between
  them, and no `RefCell` borrow may be held across one.
- **No environment is written to disk or to a log.** It goes from the caller to the shim's stdin.
- **One thread per process, not one per core**, in both runtimes: memory per running agent is what this
  has to win on.
- **A file is put in place with `platform::rename`**, never `fs::rename`: on Windows a virus scanner may hold it
  for a moment.
- **A chat's CLI has the terminal to itself** (`chat.rs`). `meridian-next` starts it, waits beside it and
  relays nothing, so the CLI runs on when `meridian-next` is killed. Its environment is made there, and only
  that of a chat whose TUI has a server goes to the daemon, for the server's shim. Of any other chat's, only the
  `MERIDIAN_*` variables that a launch reads go. A shell with job control takes the terminal back once `meridian-next` is dead, and
  Claude then exits: only a relay could prevent that.
- **A chat has no assignment, and its TUI no shim** (`State::is_chat`). The daemon waits for the process its
  record names (`follow_tui`) and never ends it. How it exited only `meridian-next` can say, being its
  parent, so without that the code stays unknown, and the chat's end counts as `ok`. It may say so after the
  process has ended (`chat_exited`). The wait has a thread of its own: chats last for days, and
  would use up the runtime's few blocking ones.
- **Codex's TUI is a client of a server, and that server has the shim** (`shim/server.rs`,
  `ProcessState::has_server`). It runs what the agent calls, so it gets the person's environment, and the
  TUI's own record is `<n>.tui.pid`. The process ends once both are gone: the daemon closes the server after
  the TUI, never before.
- **A server's shim never leaves by itself** (no `ALONE_LIMIT`): the person's TUI would lose its conversation
  to a daemon that is away. A TUI that disconnects means nothing either, as it may come back.
- **The proxy writes down a conversation before the TUI hears of it**, and changes no message. The daemon reads
  that log before it refuses a call or opens a chat again (`learn_conversation`, `catch_up_chats`), so
  a call can't be earlier than its conversation. It passes on none of the TUI's headers: one of them turns on
  compression, and then the proxy could read nothing.
- **Every user of the machine can reach the proxy and the server behind it**, so both take only who has the
  process's proxy secret. Codex gets its hash as an argument, and the TUI the name of the variable that holds it.
- **The proxy secret is not the token, and only the TUI's own environment has it.** The token says who calls, and
  what the agent runs has to have it; Codex also writes the server's environment into its shell snapshots. With
  the secret, those could drive the person's TUI.
- **A chat's token and proxy secret are never journaled**, though the answer to `chat_start` is: they are made
  again for a repeated request.
- **A chat is begun again under the same native ID when the harness has saved no session yet**
  (`is_session_saved`), as Claude does until there is a message. The client looks, as it has the person's
  environment.
- **A TUI moves between conversations, and its process stays the thread's that started it.** That thread's
  journal says what the process has `held` and what it has `shown`. Held decides who a call may act as, shown
  only what counts as open: never use one for the other. A late hook may be wrong about the screen.
- **A thread can have more than one running process** (`State::moved_on`): once its TUI shows another
  conversation, the chat can be opened again. Find a chat's process by its number (`State::running_process`), and
  write about one with `Thread::record_of`. `State::process` is the last one, which may not be the one meant.
- **Whether a chat is open is asked of all running TUIs** (`Daemon::open_in`), never of its own process, which
  may be elsewhere. A chat that began in another chat's TUI has none: its `thread.created` carries the recipe.
- **Every call from a TUI names its conversation** (`Origin::conversations`), and one that names none is
  refused, even when the TUI has been in only one: hooks may be off, and then nobody knows that it moved.
  Limits come from the process, whichever conversation is named.
- **`meridian-next mcp` never takes the conversation from its environment**, which names the one that Claude
  started the server in, for good. Codex names it in the call's `_meta`. Claude names only the call there
  (`claudecode/toolUseId`), and its `PreToolUse` hook has reported before which conversation that call is from.
- **The `PreToolUse` hook never answers about the call.** Any answer, even one that only changes the input, has
  a say in the person's permissions.
- **`tool_calls` is the one thing only the index has.** A call is asked for once, right after its hook, or when
  the person has answered its permission prompt. Losing the table refuses that call and nothing else.
- **A Python session inside one of our processes calls as that process's own thread**, since the conversations
  its harness names are its own and not ours.
- **A Claude conversation is reported only by a child of the recorded TUI**, which the daemon asks the system
  about. So the hooks run without a shell (`args` in the hook's settings), and the `meridian` tool can't report one.
- **A hub is a server where one person's machines find each other.** A *home* is one Meridian state directory, and to a hub
  one machine, with an ID in `machine.json` and a signing key in `hub/device.key`. A *copy* or *clone* is a second home with the same ID
  and key. When both run, the hub shuts both out (*quarantine*) until its owner runs `hub unquarantine`. A machine that *drains* starts nothing new.
  Its *kind* is `machine` or `sandbox`.
- **`src/hub/` holds the protocol and the hub server** (`meridian-next hub serve`). It may not import `src/daemon/`. The daemon's side of
  the connection is `daemon/link.rs`, which uses `dial.rs`, `socket.rs` and `retry.rs` from here.
- **Nothing a hub says is authority.** It says who is there. A peer's name, status and fingerprint in a frame are
  what the hub claims, so no trust may follow from them, and no frame may tell a machine what to do.
- **The bytes a signature covers are written down in `hub/keys.rs`**, and `tests/fixtures/hub-vectors.json` has
  examples that another implementation (OpenSSL) has checked. After a release a field can be added to a frame,
  but what is signed changes only together with its first field, which names the purpose and version. Otherwise an older hub would ignore the
  new field, and anyone could change it on the way.
- **`hub/presence.rs` decides and does no I/O.** `Hub::settle` carries out what it says. An enrollment is one
  file: how often a token was used is counted from the machines' files, so never keep a count beside them.
- **A machine is told that it is enrolled only once its file is written**, and the
  writing goes on when its connection ends meanwhile. Asked again, the hub gives the same answer.
- **What a machine still has to be told of the others is a set of their IDs, not a queue of frames.** The frame is made when it can be sent,
  so a machine that reads slowly takes no memory. Don't queue frames for it.
- **`hub/circuit.rs` decides about circuits and does no I/O**: `Relay` for the hub, `Ends` for a machine. The hub keeps
  what it must still say of a circuit in that circuit, and makes the frame when it can go. Never queue one: whoever
  opens and closes circuits without end would fill the memory for a machine that reads slowly.
- **A circuit counts for each of its two machines until it is over for that one** (`Port::circuits`). What the hub still
  holds for a machine is in circuits that count for it, which bounds that. Counting it for the other one too would let
  whoever reads nothing use up everybody it calls.
- **A machine is in the relay from its accepted `hello` until its connection ends** (`Relay::join`, `leave`), and no frame
  brings it back in: one that was revoked or driven out would use it.
- **There is no rule about slow readers of a circuit.** What was sent lies unread for as long as an answer is being made.
  Only a connection that takes no frame for 60 seconds is ended (`Sender::work`).
- **What a machine says of itself reaches the others once a second at most, and gets no more of a connection than its
  circuits** (`PACE` and `share` in `hub/server.rs`). Otherwise one machine uses up the connections of all.
- **Only `hub/peer.rs` makes a connection to a machine out of a circuit.** The hub can read and change what is in a
  `Stream`, and the name that comes with an `Incoming` is its word: it picks the fingerprint to require, and nothing else.
  Raw circuits can't be reached from outside `hub/`.
- **`connect` and `accept` take a `Trusted`: an ID and the fingerprint its owner approved.** The key that is shown is
  checked against that. An `Identity` would do as well and come from the hub.
- **A `Peer` ends as the other side said, or `CutOff`, and stays that way.** The hub's reason for ending a circuit never
  gets past `connect`: whoever believed "it isn't there" would send again what was acted on.
- **Every failed proof is one failure, `Failed::Unproven`, and its text advises nothing.** A machine with a new key looks
  the same as a hub that interferes, and a person who trusts the new key then trusts the attacker.
- **`peer::connect` returns only once the other machine has said that it took this one's key.** TLS's client is done
  before that. Returning earlier would send a request to somebody who may refuse it, and nobody could tell whether it
  was acted on.
- **Whoever is done with a `Peer` calls `shutdown`.** Without it the other side takes what it got for cut off, as it
  must, since a hub can cut it too.
- **The device key signs for TLS only through `SigningKey::sign_tls`**, which refuses anything that isn't TLS's. Give
  `rustls` no copy of the key: it would sign whatever it is asked to.
- **The connection to the hub takes little ahead of what is sent** (`platform::limit_unsent`). With the system's own
  buffers, a ping behind a large upload on a slow link is answered too late, and the connection is dropped.
- **A new daemon has a new instance ID, and one that comes back after another drove it out is a clone.** Never
  keep an instance ID on disk: every copy of the machine would have the same.
- **Silence is measured in bytes at the TCP connection** (`Heard`), below TLS and frames. Pings are WebSocket's
  own, and a hub answers them only while it reads.
- **A machine pings on a clock of its own, never put off by what it hears** (`hub/retry.rs`). The hub ends one that it
  doesn't hear for 45 seconds, however much it sends it.
- **The connection counts as there once the hub has named every machine** (`peers_end`), and what the hub said before
  is replaced as a whole at that moment (`Daemon::take_frame`). Whoever acts on "all machines" would else act on some.
- **A connection that ends without a word is tried again soon; a refusal is not** (`Ended::is_lasting`). Taking the
  first for the second keeps a machine away for five minutes whenever the hub restarts.
  A clone's refusal is tried again like that too: once its copy is gone nobody has to tell it.
- **`machine.json` is never made again when it is damaged.** The machine would get another ID. Only `leave` gives it one
  (`Machine::forget`), always: the hub goes on holding the old one for its key, and takes no other key for it.
- **A token stays on the machine that enrolls.** The hub gets its ID and an HMAC over what is signed, and keeps the ID
  and the HMAC's key (`hub/keys.rs`). Never send the token or suggest it as an argument, and print it only in `token create`.
- **Leaving is a signed frame on a connection opened for it**, in place of `hello`. A proxy that ends TLS can't forge it, and a
  copy can leave without connecting as the machine, which would drive out the original.
- **Leaving marks a machine and ends no key** (`Machines::leave`). A copy of its home may still have that key, and the hub
  can't know: whoever says a valid `hello` later is one, and it is as if nothing had been. So never refuse a key because it
  left, never remove such an entry after a while, and don't look for signs of a copy: each guess has locked an original
  out. Only `hub revoke` ends a key, and only the hub's owner a quarantine, whoever leaves.
- **A machine keeps what it hears of one that left or was revoked only if it trusts that one** (`Daemon::take_frame`).
  Those entries grow for ever, and it ends a connection on which a hub names more machines than it will hold.
- **Times cross the wire as how long until or since**, never as a time of day (`frame::until`, `frame::from_now`): two
  machines' clocks may differ by hours. Each side keeps them by its own clock.
- **Why to close a connection counts in the middle of a frame too** (`Sender::work`), and one frame may take a minute.
  Whoever has stopped reading would otherwise stay after it was revoked.
- **The hub's log is made in `hub/log.rs`**, a line for each event, and each refusal of the same proven key or token,
  and its leaving, once. Whoever has proved nothing is only counted, and nothing they sent is printed: they could fill the disk or
  write lines of their own.
- **A home without a `hub.url` has no link**: no task, timer or socket. `Daemon::follow_hub` starts and ends it
  from the last valid configuration, whenever `[hub]` in that has changed (`subscribe_hub`). A request that depends
  on what the file says at this moment calls `reread_user_configuration` first: the look at the files' times that
  serves everything else leaves out one that has only just changed.
- **`follow_hub` alone starts the link, and does nothing while the machine joins or leaves.** Whatever changes the key or
  `[hub]` holds what `Daemon::change_hub` returns, and once that is dropped the link follows the configuration again,
  after a failure too. Else a mere `hub status` during `leave` connects with the key that is being given up, and the hub
  takes that for a copy of the home and forgets that this one left.
- **`config/edit.rs` is the one place that writes to the person's `config.toml`.** It changes single keys and
  keeps comments, line ends, permissions and a link. Never write the file from parsed settings.
- **A private file is written whole by `transport::replace_private`** and nothing else, over a temporary file of a
  fixed name, so that a killed program leaves one at most. Beside a file of the person's that name could be theirs too:
  `replace` and `write_beside` use one that is only that call's.
- **`join` greets the hub, then writes the device key, then enrolls, then installs the service, then writes `[hub]`.
  `leave` tells the hub, then forgets the ID, then clears `[hub]`, then deletes the key, then removes the service.** Run
  again, either goes on from wherever it was killed. In another order the hub could know a key that nobody has. What the
  machine was is in the key's file, so after that kill only this says it right. A new key is deleted at once when the
  hub's own answer is no, never after one that can't be read; and one without `[hub]` is no membership.
- **Joining is two requests, `Enroll` and `Join`, with the service between them**, so that only the daemon that stays
  dials. From `Enroll` on, neither the service nor a slow hub makes the command fail: the answer says what is missing.
- **`run/hub.lock` is held by the command line for the whole of `join` or `leave`** (`turn` in
  `hub_commands/own.rs`), as the service is put in and removed outside the daemon. It must not be the service's own
  lock (`Home::service_turn`), which the daemon that is waited for needs.
- **`<home>/hub/` is read each time, and a damaged or newer file there is refused, never taken for an empty
  one** (`daemon/hub_files.rs`), but for `cache.json`. An empty `trusted-peers.json` would let a new key in under a trusted name.
- **A trusted peer is what `trusted-peers.json` says**: ID, fingerprint and name as approved. What the hub
  says of it is shown beside that and never replaces it. Look a name up there first (`Daemon::find`).
- **Only a record with the trusted fingerprint says a trusted machine's kind** (`Judged::record`). Don't store the
  kind: a fingerprint can be replaced without the hub, and then nobody here knows it. This machine's own kind is
  that of its identity, whatever `hub.kind` says by now.
- **`daemon/peers.rs` judges and does no I/O.** `check` is the one rule for what may be trusted together, used before
  writing and after reading. A second rule beside it could write a file that is refused from then on.
- **What looks like an ID is only ever an ID**, never a name (`TrustedPeer::is_meant_by`, `Machines::find`). A
  machine whose name looks like one is found by its ID alone.
- **A name that several machines of a hub have or had means none of them** (`Machines::find`): the owner's command lists
  them and wants an ID. A machine that left or was revoked gives up its name, so another often has it. If one of them
  were preferred, `hub revoke <name>` given twice could end the keys of two. For the same reason a next step that is
  printed on one computer for another names a machine by its ID.
- **A fingerprint is computed here from the signed record**, never copied from a frame, and a refusal never
  prints the right one: an agent or a script would only paste it back.
- **Whether a machine is trusted is read for each circuit, again when its turn comes, and never remembered**
  (`daemon/remote.rs`). Whatever ends a trust also calls `Daemon::end_dealings`: a connection that is there asks no more.
- **A request to another machine is an ordinary request on a connection of its own.** The daemon here checks its caller,
  dials, sends it on and passes back each answer (`daemon/forward.rs`). The other one settles who asks
  (`daemon/remote.rs`) and hands it to the same `serve_client` that local clients get. There is no second set of
  requests and no second dispatch: a new operation crosses once its row in `registry.rs` has a `remote_scope`. Before
  you give it one, take out in `make_portable` what means something on one machine only, such as a directory, or an
  environment, which is also secret.
- **Whom a request is from is settled by the connection** (`Via`). Only a connection with another machine may say
  `Claim::Elsewhere`, and it may say nothing else. That machine names which of its callers asks, and `authority` in
  `daemon/remote.rs` is the one table of what such a caller may do. It is applied again after every wait, with the trust
  and `[hub]` as they are then: so after an `await` call `identify_again`, or `admit` where a local caller needs no
  second look. An invalid config.toml leaves the last valid one in use here too.
- **The limits of another machine's agent come along only with a start** (`PortableLimits`), as they name a directory
  there. This machine takes the narrower of those and its own settings, and refuses what it can't hold a CLI to. For
  everything else such an agent is `Authority::AgentElsewhere`, which refuses whatever depends on limits: it looks and
  sends notes. Never read "it has no limits" as "it is the owner".
- **A spawn on another machine is an ordinary thread here**, `p9`, and one there, `p7`. The process of `p9` is supervised by
  asking that machine (`daemon/run_there.rs`), where a shim would be, and `Runs::There` in its state says so. Parents,
  lists, waits, cancels and drain work by `p9` alone, so give none of them a second path. That machine's half is
  `daemon/run_for.rs`: `p7` is an ordinary spawn that also owes a report.
- **Whoever owes another machine something asks until it is answered, and the answer is the acknowledgement**
  (`daemon/courier.rs`): this one its starts and cancels, the one that runs a spawn its report. `specs/remote_spawn.qnt`
  is the model of that. Compare any change to the two files with it: its scenarios show what each rule prevents.
- **"It never ran" needs an answer, or that nothing was ever sent.** A daemon that has only just started can't know the
  second, so it asks. No connection, a lost one and `not_trusted` say nothing, and it asks again.
- **What a machine has told another as final it must go on telling it**: a refusal, or the cancel of a start that hasn't
  come (`Daemon::settled_starts`). Memory is enough, since a start that was sent before can't outlive the daemon it
  was sent to. An answer that isn't meant to be final has to have the code `not_trusted`.
- **A start leaves no trace before the line that accepts it**: first the environment, then Mars, then the checks. So a
  lost connection repeats only that. Trust, `hub.remote_access` and drain are looked at right before that line, and
  again right before `cli.authorized` (`may_run_for`), with no `await` between looking and writing.
- **`remote.cancel` and `remote.report` need trust and the matching key, and nothing else.** With `hub.remote_access` on
  `off`, `p9` would otherwise wait for ever while the other machine works on. A cancel ends only what its start began,
  never what that machine's owner has had `p7` do since.
- **A spawn that was started from here has one name here.** `desk/p7` becomes `p9` where a request's machine is looked up
  (`Daemon::addressee`), and what desk says of `p7` is said of `p9` (`name_threads`). Otherwise rights and waits could be
  decided by a thread that this machine doesn't have.
- **What another machine says of a spawn while it runs is shown and never journaled** (`Thread::said`). `p9` is over only
  once its report is on disk here, whatever that machine has answered to a look.
- **A spawn for another machine gets the environment of this user's login shell** (`platform::LoginShell`), never its
  caller's or the daemon's. The shell has 10 seconds and is ended with all it started; what else it prints is skipped.
- **Between machines a bare handle is a thread of the machine that answers, and `<machine ID>/p42` one of another.** The
  journal, request keys and parents have that form too, so p42 there is never taken for p42 here. Only the daemon whose
  client asked turns IDs into names (`name_threads`). A new field that names a thread has to be in
  `ClientResponse::names_mut`, or a client is given a handle that means another thread here.
- **`live` answers from this daemon, also about other machines** (`daemon/live.rs`), and is never passed on. A machine is
  asked when somebody looks and not otherwise, for all its projects at once. The answer waits 25 ms for that and has
  what the machine said last if it isn't enough, with its age, since `live` may take 50 ms whatever the others do. Never
  wait for the hub or a machine there without that limit; only `--refresh` does.
- **`Daemon::join_others` is the one place where other machines' threads join a list of this one's.** It shows only what a
  machine said that is trusted now, with the key it is trusted for, and it matches projects only when their ID is shared
  on both sides. The cache can't add to that. A spawn that a machine runs for this one has its row already, that of its
  thread here, and is only told how it stands. Asked by another, each machine leaves out what others run for it.
- **`hub/cache.json` can be lost at any time**, so it is the one file there that is taken for an empty one when it can't be
  read. It is for a daemon that starts while another machine is away. Whatever ends a trust calls
  `Daemon::end_dealings`, which deletes it, and it is written again without that machine.
- **No client's request to another machine is sent twice, unless its row says `repeatable`.** `Daemon::reach` tries again only
  until there is a connection, as until then nothing was sent, and only while the other can be expected within seconds.
  When a connection is cut off later, the daemon closes its client's too, and `Client::ask` decides: it repeats, or says
  that the outcome isn't known and how to look.
- **A field that an older build must not overlook needs a new operation.** An unknown operation is refused with the
  advice to upgrade; an unknown field is skipped, as everywhere on the wire.
- **A machine that fails handshakes waits for its next** (`AFTER_FAILED`). A hub can repeat a trusted machine's opening
  without end, and each takes the daemon's one thread up to a millisecond.
- **Leaving a hub keeps the trusted peers.** Trust is in a machine's key, and a hub can't use it.
- **Draining is checked where work begins** (`takes_new_work`): in `begin`, `start_chat` and `wake`, right before
  the process is journaled, and in `profile`, before Mars is asked. A new way to start or wake a CLI has to check it too.
  `drained` is worked out, never stored: nothing runs, here or for this machine elsewhere, and no machine that is trusted
  waits for a report. `--retire-at` is only told to others: nothing happens at that time.
- **Only the owner changes anything about the hub**, by the rows of `registry.rs`. An agent, the `meridian` tool
  included, reads `status`, without the hub's address (`show_status`), and `list`. A new request there is the owner's
  unless it only looks, and none has a `remote_scope`. `token create`, `revoke` and `unquarantine` go to the hub, which
  can't tell who asks, so the command line refuses an agent those.
- **`command.rs` prints no answer**: it returns it, because the `meridian` tool's stdout is a protocol.
  `listing.rs` lays out the lists.
- **An operation is a variant of `ClientRequest` and a row in `registry.rs`**, and its tests hold the two
  together. The row says who may ask, also with `--force`, and whether the thread's log is read first, and `Daemon::permit` holds the caller to that right before the operation
  acts: don't check it again in a handler, which adds only what follows from the limits of a running process.
  Operations from before the registry keep their old `op` on the wire, since an older client knows no other.
- **A refused request is journaled in the thread that asked** (`Daemon::note_refusal`), once and then each time
  its count has doubled. For that its error has to be `PermissionDenied`, as `limits::refused` makes it,
  or `wire::refused_as` with a code of its own. A code belongs in `Refusal`, not only in the text.
- **A list never reads a journal** (`daemon/views.rs`): what it shows has to be a column of the index first.
- **Configuration comes from `Daemon::project_at`, for a directory, or `Daemon::project_of`, for a thread**, which
  look at the files' times and give the last valid reading. A thread that began outside any project stays
  outside, wherever its person is now. Take it once for each request, and never keep it across one: that is how a
  setting applies live. The caller's `MERIDIAN_*` variables go on top with `Project::with_variables`, for that
  request alone; an agent's never change what is the user's own to set. Where there never was a valid one, launches are refused, and `config show` still works.
- **What only narrows (`[spawn]`) counts from the project's files for everyone**, and so do `[timeouts]`. A
  sandboxed agent can edit those files, so its `[context]` and `[env]` come from the user's alone (`daemon/context.rs`, `Project::env_for`).
- **Where a `[context.*]` path leads is decided by `schema::place_context`** and nowhere else. The user's own may
  lead anywhere, a project's only to what is below its root, and one in a clone only to what is in that clone.
- **`[env]` goes only into processes that are being started**, below what the caller has set, and never sets a
  variable of Meridian's own. Like any environment, it isn't journaled.
- **A setting that holds a secret says so in its row of `KEY_CATALOG`** (`secret`), or `config show` gives it to
  every agent.
- **Mars is asked only for a thread with an agent**, in the caller's environment and never the daemon's
  (`daemon/launch.rs`). It may take seconds: afterwards the caller is identified, and a repeated request looked
  for, again. What it answers is kept in `inputs/` and stays the same until the model changes or
  `config reload --force` has asked for a new one, so that the prompt cache survives. The harness and the
  conversation never change with it.
- **An agent's sandbox narrows its limits for good, and one that can't be enforced is refused.** What else of its
  profile isn't applied yet is said in `Accepted::warnings`: take a name off that list once it is.
- What differs between systems is in `platform/`, and nothing outside asks which one it is on.
- **A directory that others can open is refused with the command that repairs the whole home**
  (`platform::private_directory`), never repaired silently. After a change to that command run it on a copied home,
  and then Meridian: on Windows one that looks right can leave the files with no access for anyone. Put links to a
  directory outside in that home, and compare its rights before and after: `icacls /T` goes through links, also with `/L`.
  Run it as another administrator too, for which a task that runs as SYSTEM will do, and look at the owner of the home
  itself afterwards: Meridian checks that of the directories in it, and wouldn't tell you.
- **What a daemon that can't start says goes to `run/daemon.log`, and whoever waits for it passes that on**
  (`transport::DaemonLog`). A person hears of nothing else.
- **Logging out can end the daemon and its agents**, a service or not (`platform::ends_at_logout`). Meridian says so
  and changes nothing: lingering is the person's setting.
- **Whether a home has a service is said by its mark alone** (`run/service`, `Home::has_service`), never by what
  the system has. The service's daemon runs only for a home with the mark, so what a killed installation or
  removal left in the system starts nothing. Installing writes the mark last; removing deletes it first.
- **`hub join` installs the service and `hub leave` removes it, from the command line** (`hub_commands/own.rs`),
  because the daemon that answers is stopped for the service's. Joining succeeds without a service, and says why
  there is none. A test that joins passes `--no-service`, or it makes a real service of whoever runs it.
- **`Home::start_daemon` is the one place a daemon is started from**, by one program at a time (`run/start.lock`). Whoever
  else needs one waits for that, so slow starts don't pile up. It is also all that a client in an agent's job on Windows
  has to go by: that job lets no daemon out, so the client starts none and the agent's shim does. A shim must therefore
  begin within the 5 seconds after which a client gives up, and it does so 1 to 3 seconds after it lost a daemon, also one
  that left before the shim had reached it.
- **A daemon that was started is waited for while its process runs**, up to `START_LIMIT`, whichever way it was started
  (`Home::comes`). Time alone says nothing: the first run of a new program took 3 to 7 seconds on an idle Windows PC with
  Defender on, and 33 on a busy one. For the service the system is asked (`platform::service::has_process`), and otherwise
  what `platform::detach` returned. A start that brought none counts towards the 5 seconds after which a client gives up.
- **With a service `start_daemon` starts that**, and a daemon without it only when none has come within three seconds and
  the system isn't running the service's program. A system may report a start that it never made, as Windows does while
  nobody is logged in. The service's daemon asks whoever holds the lock to stop, so the home always ends up with that one.
- **The exit code of `daemon --service` is what the system goes by**: 0 only when it was told to stop, and then
  it stays stopped until something needs it or the next login. Anything else is started again, ten
  seconds later at the soonest. The unit, the plist and `tasks.rs` each say so; change them together. Each
  `platform::service::start` cuts that pause short, or a client would wait it out after an upgrade.
- **`meridian-next service <home>` is what the system runs**, since launchd and the Task Scheduler hand on
  every variable that the person has set. It passes on only `Home::environment`. On Unix it then becomes the daemon. On
  Windows it stays and starts the daemon again when it ends, because the scheduler doesn't.
- **systemd may forget the unit only once the daemon has stopped** (`systemd::remove`). Without the unit's `KillMode` it ends
  every spawn that the service's daemon started. `Home::service_turn` keeps anyone from starting it meanwhile.
- **On Linux the unit's file is in the home**, and systemd has links to it. `systemctl disable` needs that file, so a
  home deleted before its service was removed leaves dead links in `~/.config/systemd/user`.
- **A test that kills something waits for what has been done, not for a time** (`Relay` in `tests/support/machines.rs`), and
  fails when no kill fell on a step. By the clock, every kill on a slow machine comes before anything has happened. Nor
  may a test depend on the session it runs in: `status` lists `ends_at_logout` only in some.
- `tests/service.rs` makes real services of whoever runs it. When a run was killed before it cleaned up, look for
  `meridian-daemon-*` in `systemctl --user list-unit-files`, `~/Library/LaunchAgents` or `schtasks /query`.
