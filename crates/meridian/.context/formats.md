# What other builds and programs were promised

Before you add or change anything that another build may read or write: a fact, a log event, a field or a value on disk or on
the wire, or a CLI. A build may be older or newer than whoever wrote what it reads.

- **What a home holds is read by every later build**, from `state-version` 11 on (`STATE_VERSION` in `transport.rs`). A home with another
  version than a build reads is refused, and nothing in it changes.
  - **Add freely** a fact, a log event or a field that an earlier build may ignore: it skips what it doesn't know, and then writes on
    below it. A new field is `#[serde(default)]` and left out while it is empty.
  - **Raise `STATE_VERSION`** for a fact without which a thread would be taken for something it isn't, for a new value of a field that is
    here (another status or reason), and for another name or meaning of anything. The new build still reads what is there.
  - **Another CLI needs no higher version, and neither does one that is dropped.** A build reads any CLI's name (`HarnessKind::Unknown`). It
    lists and shows such threads, says that it can't run that CLI, and starts nothing in them. Raise the version only for a CLI whose open
    chat isn't followed from inside its TUI (another `ChatClient` than `InTheTui`): an earlier build would follow the wrong program.
  - **A file that is written whole again loses what its writer doesn't know** (all of `hub/`, `confirmed.json`). A field
    there that must not be lost raises that file's own `v`, or `STATE_VERSION` where it has none.
  - What only the index has is no promise. Raise `index::VERSION` when a list shows something new, and it is made again from the journals.
- **Python Meridian uses the same home at the same time**, and a released one can't be changed after the fact. Each of these is as Python
  has it, so change it only together with that:
  - **A thread's ID is a claim in `machine/ids/`** (`ids.rs`), which one program alone can make. Never work an ID out from the index, a
    directory or a counter: the other program may have given it out.
  - **`machine.json` is made once and never written again** (`machine.rs`). Python renames a machine there, and keeps the fields that it
    doesn't know.
  - **A folder without a committed project ID is called `adhoc.<name>.<hash>`** (`id_of_folder` in `config/load.rs`), also one outside of any
    project. Writing a work item there also writes `projects/<id>/origin.json` once (`works.rs`), so Python's `doctor --prune` knows the
    folder still exists.
  - **Python changes `config.toml` under `locks/user-config.lock`.** Nothing here writes it. What ever does has to take that lock too.
  - **A work item is a folder with a `__status.json`** (`works.rs`), and both write it, under `projects/<project>/work-store.flock`. Keep
    every field that you don't know, and write all seven that Python needs, each time: it makes up one that is missing. A file
    that can't be read is refused and left for a person, as Python would take it for a new item's. **Two fields are this program's own**:
    `names`, every name that the item has had with the present one first, and `parent`, the folder of another item. Python keeps them and
    knows an item only by its folder.
  - **This program moves no item's folder**, as sessions work in it, but for one: an item that Python archived and that is opened again goes back, as Python
    takes whatever lies in the archive for done.
  - **An item's own links are `projects/<project>/work-items/<folder>/work` and `task`**, and a session's link leads to the first. So
    when Python moves the folder, it sets that one link right, and the sessions of both go on. Python makes the item's links anew under the new name when it
    renames one: then a session of this program has no work link until its next start.
  - **The link to what a session works on is `projects/<project>/sessions/<ID>/work`** (`Links` in `briefing.rs`). An ID is given out
    once, so no directory there is both programs', and Python passes over one that has none of its own files. The exception is a chat of Python's
    that was imported and is gone on with here: its `work` and `task` are set as Python sets them.

  Python's own are the rest of `projects/` and everything else: write nothing there, and take no lock there. `context/` is the home of the
  contexts that no setting places (`Contexts::default`), and a start makes what is missing of it. An import reads `projects/` (`python.rs`). This program's own are `state/`, `run/`, `secrets/`, `hub/`, `clients/`
  and `bin/meridian`.
- **The shim's part of `wire.rs` is a promise once `meridian-next` is released**: what its stdin carries, the
  greeting, the commands and the log's lines. A shim keeps its build while daemons are replaced, so either side may be
  the older one. Add a name; never change or reuse one.
- **The file with an agent's `Policy` and the words of its hook are read by another build than wrote them**: the hook's program is the one that is
  installed by then, and the file stays for as long as the CLI runs. Only ever add a field, and one that an older hook may pass over.
- **Only the log events in that promise may decide an outcome**, so a build can skip any other that it doesn't know. A
  CLI's shim takes the commands in `COMMANDS`, that of a server only `SERVER_COMMANDS`; check `ShimHello::commands`
  before sending any other.
- **Tool payloads stay in the feed.** The shim's log can carry a native JSON `input` on `tool.start` and `result` on
  `tool.end`. Neither is required, including in older logs. The ends share the call's `id` and, for a child call,
  `subagent` (the native scope that identified it). A preview has `truncated: true`, `original_bytes` and `preview`;
  see [which payloads can be cut](../../meridian-engine/.context/clis.md#tool-calls-in-the-feed).
  The journal keeps none of these fields. The state reader skips payloads before the tagged event is decoded,
  including after restart; forwarding still reads the original line.
- **A build refuses a start that it can't read all of**, from a program on its own machine and from another one: `LaunchOptions`,
  `SpawnRequest`, `ChatStartRequest` and what else a start is made of have `deny_unknown_fields`, and so has every type inside them, as it doesn't reach into those. Leave out a new field there where it has no value
  (`skip_serializing_if`), or an older build refuses every start. One for another machine is journaled as it was asked for (`There::start`): a build that
  doesn't know all of it still shows the thread, and doesn't send it. Everywhere else on the wire an unknown field is skipped: what an older
  build must not overlook there needs a new operation.
