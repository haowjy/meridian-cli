# Quint models

Each model is a protocol that is hard to test, written down so that a machine can try every order of
events. `<name>.spec.json` ties it to the Rust it describes. It names the functions and types, and
records a hash of each and of the model. `check-specs` fails when either changed since, comments and
formatting aside, and runs the model:

```sh
cargo xtask check-specs --all      # what CI runs; without --all, only models the branch touches
cargo xtask spec-approve shim_protocol --no-verify
```

When it fails, compare the model with the code and change the one that is wrong. Only then approve:
that records that you compared them.

What runs, and what it covers:

- **Always, in CI too: the scenarios and a random search.** It takes seconds and goes many steps deep, but
  a rare order of events can escape it.
- **At an approval without `--no-verify`, and with `check-specs --verify`: a check that misses nothing within its
  bounds.** It takes minutes and needs Java. Without Java it fails. The manifest's `verify` says which one:
  - `maxSteps`: Apalache checks every history of the first few steps, and none that is longer.
  - `"backend": "tlc"`, with an `init` and a `step`: TLC visits every state, however many steps away, of a smaller
    version that the model defines for it. What only happens in the larger one, it can't find.

| Model | What it is about |
|---|---|
| `shim_protocol` | a daemon, its shims and their CLIs, on one machine |
| `remote_spawn` | a spawn on another machine: the journals of both, and the connections between them |
| `chat_delivery` | a person's chat that is given reports: the daemon's journal, the client inside the CLI, and the CLI |

## A daemon and its shims

The engine's tests replay histories that this model made. After a change to the model, make them again
(`crates/meridian-engine/tests/fixtures/README.md`), or they go on testing the old one.

To run it by hand, from the
repository root with Quint 0.35.1:

```sh
npx --yes @informalsystems/quint typecheck specs/shim_scenarios.qnt
npx --yes @informalsystems/quint test specs/shim_scenarios.qnt --max-samples=1
npx --yes @informalsystems/quint run specs/shim_protocol.qnt \
  --invariant=safety --max-samples=10000 --max-steps=40
```

Use `--init=initRunning --step=runningStep` to start the search in an
open execution, or `--init=initOwed --step=owedStep` to start with one or two owed
reports. The seeded states are reachable prefixes of the scenario tests.

- `shim_protocol.qnt`: the daemon journal, socket, shim log and lock,
  native process, cancel coverage, answers and assignment outcomes.
- `shim_engine.qnt`: message and execution events interpreted by both log
  writer and log reader.
- `shim_delivery.qnt`: what is owed, what became of each report, and which are due (`receipts.rs` and `due` in
  `deliver.rs`). The root's second child has only a report that is ready or not, which is enough for a batch whose
  members meet different fates.
- `shim_scenarios.qnt`: exact interleavings, including regressions for D48.

The journaled intent is the reservation: which reports go together, by a numbered command or by the answer to a wait,
is written in one append before anything is sent. Each report's fate is its own. The command has `may_join = false`,
which says whether the message can join a running execution, not whether later ones can join the one that it starts.
Only the frozen events decide an outcome, so a reader skips one it doesn't know, in the middle of an execution too.

A report has arrived once the CLI has saved the message with it, or once a client has said that it printed the answer to
its wait. When nobody can tell, it is sent once more and marked. A second unknown fate releases the parent's assignment
at that moment, and the report shows as one that may not have arrived until a wait takes it.

A cancelled report becomes ready only after final log reconciliation; physical cancellation can complete first.

Coarser than the code: one wait at a time, no limit to a batch's size, and no other thread that takes over a child.
Permission requests (`permissions.rs`) aren't in it: none is sent again when its fate is unknown. They put off the end of
an assignment only while there is one to send (`Daemon::next_step`), which is once for each, or again when it is proved
not to have arrived.

Simulations check safety for bounded histories, not liveness or the
OS/filesystem implementation.

The model has one process for each start. Where a shim runs a CLI once more before that, to make a fork
(`shim/fork.rs`), that run isn't in it: it is sent no message and settles nothing. `tests/forks.rs` cancels one.

## A person's chat

`chat_delivery.qnt` is about reports that go into a conversation in which a person types. It takes what is owed from
`shim_delivery.qnt`, as the code takes it from `receipts.rs`; `offers.rs` is what comes with it. The client is Meridian's
plugin inside Claude and Pi, the shim of Codex's or OpenCode's server, and the program beside `agy`. **The daemon's rules and those of the clients outside of the CLI are tied to the code. The
plugin's aren't**: `clients/chat.ts` in the engine keeps them, and `cargo xtask check-clients` plays the same orders of events against it
and against `shim/chat.rs`. Whoever changes one compares it with the other.

What must hold: only a text that was saved in the conversation that asked consumes a report; no other conversation gets it;
one that may have arrived is sent again only with a mark, offered twice at most, and never while the client that was asked
about it may still say that it arrived; nothing of ours starts a turn after Esc, a refused permission, a switch or a start,
until the person's next prompt (in `agy` it may after an Esc, and then says that the stopped work stays stopped); and from every state no report stays reserved once everything runs again. For each
`Rule` a scenario leaves it out and shows which of these breaks.

The CLIs differ in two things, and OpenCode in a third. **What "not found" proves:** in Pi's session a row that isn't found was never there. In Claude's a
compaction may have hidden it, so there it is "nobody can tell". In Codex's file it proves something only to the client of the process
that had the offer, once the turn that it belongs to has ended in the file or the server has ended. In OpenCode's inbox it never proves
anything, as an undo deletes what the model has read. In `agy`'s database it proves something to the client of the process that had the offer,
once the turn has ended there or `agy` has. **How a text gets in:** Claude and Pi
get a line that is filled later. Codex takes the text with the request that starts the turn, refuses that beside another turn, shows it
and saves it, in three steps between which anything may end. OpenCode saves it, begins the turn and only then answers. `agy` gets a message without a text, which begins a
turn, and its hook the text; whoever begins the next turn takes what is held, so the message may begin one with nothing in it.

**OpenCode takes a turn in beside another**, so the client has a gate (`GateKeepsApart`): it asks whether something is in the way, gives that
up when a request of the person's comes, and lets theirs wait while a post is on its way that may begin a turn. Theirs pass in the order in which they
came: an Esc ends the hold of the prompt before it (`LaterEndsTheHold`), or a report would go to a turn that the person has stopped. A turn that the server begins by itself in
that moment still gets the report, which the model allows (`nothingJoinsAnothersTurn` is about the person's turns there). A post whose
answer is lost holds nobody up. One that went along begins nothing; any other may begin its turn at any time after, so then nothing of ours starts there any more; `mixed` leaves those out.

The random search has two reports, six texts and four processes of the CLI, TLC one report, three texts and two. Coarser than the code:

- What the client says arrives at once or not at all. What the daemon says may be on its way for any time.
- That the person has the box in use, and that a prompt has waited long enough, can happen at any moment.
- A second TUI in the same conversation isn't in it: then neither is given anything. What stays of it is that the next one may
  have loaded the conversation before the last one's rows were saved (`LooksAfresh`).
- A question about an offer is there as soon as the client is, and answered at any time after. That one is still on its way
  when the person goes to another conversation isn't in it: it names its conversation, and `clients/chat.ts`
  answers only while that is shown.
- A plugin that is reloaded in the middle of a turn waits for the person's next prompt. In the model that turn's end lets it
  start one too.
- An `agy` that nobody can reach, and a database that nobody can read, or in part only, aren't in it. Nothing starts there, or nothing
  is given. Nor is what the client says of that (`Chat::lacks`), whatever goes on: it opens nothing.
- That a turn of `agy`'s has failed its client reads later, when the next may have begun (`EveryEndCounts`). Of one that ended by itself it
  hears at once in the model. Before it sends `agy` a message it reads once more. A turn that fails between the two is followed by one of ours
  without a text, which the model doesn't count as one.
- That `agy` has summed a report up after the model answered to it counts in the model as one that nobody can tell of.
- Held messages and permission requests aren't either. They go with an offer as its reports do, and none is sent again
  when its fate is unknown.
- That an agent interrupts its own `spawn wait` is one that ends without `Printed`.

## A spawn on another machine

`remote_spawn.qnt` was written before the code, for step 6a of the rewrite (`hub.md` in its design). It
departs from that design where the design was wrong or needed more than it has to. In `crates/meridian/src/daemon/`,
`run_there.rs` is the parent of the model and `run_for.rs` the target. `tests/remote_spawn/one_side.rs` plays the other
side by hand and names the rule that each test is about.

The parent is the machine that asks, the target the one that runs the spawn. **Whoever owes something asks
until it is answered:** the parent for a start or a cancel, the target for a report, which it sends by itself.
An answer is the acknowledgement, so there is no other.

**How a spawn stands before it is over is news and says nothing about its outcome.** The target sends it as it does a
report when the spawn begins to wait for somebody or goes on, and has it in its answers to `Known` and `Cancel`. Neither
side journals it or owes it, and the parent ends nothing by it, also when it says that the spawn is over: the report does.
So the model leaves it out. A parent also asks `Known` again while the target refuses it, which to the model is a parent
that was restarted: `heard` is empty then too.

Both sides call it by the start and not by the thread's name, which a target that was set back gives again. What a target
says of a start, as news and as a report, ends with that start: what its owner has the thread do later is never in it.

**Either machine can be set back to an older copy**, by a backup or a snapshot, and then neither would tell the other
what it had said before. So the parent asks what became of a start that was accepted, by its key, once whenever its daemon
starts or the target connects anew. The target either has it, and then owes its report again if that had been taken, or
never runs it, and then the spawn ends as failed. The start itself is never sent again for that: it could run twice. A start
or a cancel that comes again makes the report owed in the same way.

| Who | Writes | Before | Only for these |
|---|---|---|---|
| parent | asked: the spawn's key, the machine's ID, the whole input | it sends the start | yes |
| parent | that the target has it | it stops asking for it, also after a restart | yes |
| parent | cancel | it sends the cancel | no |
| parent | told that the machine can't be reached | nothing else: the same line is the notice | yes |
| parent | the end: the report, that it never ran, or that the owner gave up, which is a cancel too | it answers a report, or tells anyone | no |
| target | accepted, with the parent's machine ID and the spawn's key as the request key | it answers the start | no |
| target | started | the CLI runs | no |
| target | cancel | it answers the cancel | no |
| target | ended, with the report | it sends the report | no |
| target | taken: the parent has answered | it counts as owing nothing, or forgets | yes |
| target | owed again: the parent has asked after it | it answers that it has it | yes |

A report is owed when there is an end and no `taken`, so that needs no record. Neither does a cancel that
overtakes its spawn, nor a refusal. The target only remembers those: a request sent earlier can't outlive the
process it was sent to, and a later one isn't sent. That holds for as long as

- there is no way to resume a TLS session between two machines, nor early data;
- each side listens only to the last connection that it opened for a spawn;
- what is remembered or on disk is forgotten only when it was last asked about longer ago than a request may
  be on its way. So a target closes a connection whose request doesn't arrive in time (`REQUEST_LIMIT`).

**Nothing forgets yet:** no code deletes threads or request keys, so `forgetAsked` and `forgetSpawn` have none. Whoever
builds that has `KeepWhatIsOwed` and `ForgetInQuiet` to keep. It also has to
keep a start's key for as long as an older copy of the parent may come back, or that one starts it a second time; the model
leaves such histories out (`setBackAsked`, `forgetSpawn`). The key is random, as a machine that is set back to an older copy
gives its handles again.

The rest of the rules are the `Rule`s in the model. For each there is a scenario that leaves it out and shows
which invariant breaks, so a rule can be dropped once its scenario no longer fails.

The random search has two spawns, four connections at a time, two inputs and up to three keys for each machine. TLC
visits every state of the small version (`initSmall`, `stepSmall`), 48 million, in a quarter of an hour or more on 24
threads. It sets no machine back: whoever changes what follows when one is runs the same from `initSetBack`, which has 179
million states and took two hours on a busy machine. The command is `npx --yes @informalsystems/quint@0.35.1 verify specs/remote_spawn.qnt --backend tlc
--init=initSetBack --step=stepSmall --invariant=safety`. Both leave out:

- a second spawn, so whatever two of them could do to each other, such as what drain counts;
- a third and fourth connection under way at once;
- another input under the same key;
- a second new key on the same machine.

To see the shortest history that breaks a rule, leave the rule out in `initSmall` and run it by hand:

```sh
npx --yes @informalsystems/quint@0.35.1 verify specs/remote_spawn.qnt --backend tlc \
  --init=initSmall --step=stepSmall --invariant=safety
```

`nobodyWaitsForEver` stands for liveness: from every state it lets both machines run and trust each other, sends what is due
once, and looks whether anyone still waits. So it says nothing about machines that never meet again.
A target whose parent is never trusted again owes it for ever. That holds up no drain: only what it can send counts, so
removing the trust is how its owner says that a parent won't come back.

Coarser than the code, so not checked here:

- A spawn has one assignment and no messages. A message to a running one is passed on once and joins it. To wake an ended
  one from the parent, the model has to be extended first; the code refuses it.
- The target makes the environment and asks Mars before it accepts. Until then the start has left no trace, so in the model
  it hasn't arrived.
- Reading a request, checking it, writing and answering are one step, and so are writing and starting. In the
  code nothing may be awaited between the check and the write. Between accepting and starting the target makes the
  shim, so trust, `[hub]`'s settings for other machines and drain are looked at again.
- A record is written whole or not at all. One that is set back can become anything that it can have been before, whether it
  was or not, and each spawn's is set back by itself. What is set back forgets, so the invariants count anew for it. A target
  that is set back to between accepting and starting does start the CLI again: what the first run changed there is gone too,
  except outside of the copy.
- Time is absent: being unreachable, forgetting and giving up can happen at any moment.
- That a machine can't be reached is told and written down in one step. The code writes it once the answer to a wait is
  out, so a daemon killed in between tells it again. While nobody waits, nobody is told.
- From the end on, the report goes to the parent's agent as a local one does (`shim_delivery.qnt`).
- Trust that is removed while a CLI runs doesn't end it. Those settings and limits are left out.
