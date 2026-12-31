# Delegate work and get results

Hand a task to another agent, keep working, and read what it found.

```bash
meridian work path prompts/review.md      # prints the absolute path; creates parent dirs
# write the brief to the printed path, then paste that path literally:
meridian spawn --prompt-file /abs/work/path/prompts/review.md
meridian spawn wait p12                   # the spawn ID printed above
```

`work path` needs a work scope, which a session has (a person in a bare terminal gets
`No active work scope is resolvable`; write the file anywhere and pass its path).
`meridian spawn` detaches by default and prints the spawn ID (`p12`); `spawn wait p12` waits for it and prints its report. An
agent inside a session can run `spawn wait` with no ID: it waits for every spawn that session
started and prints each report as it ends. That includes a spawn you launched from a script or CI:
inside it, the form waits for the spawn's own children. At your own terminal it refuses, since no
session is asking, and tells you to name the spawns. Read a
finished spawn again with `meridian spawn show p12`, and its whole conversation with
`meridian session log p12`.

## Why a prompt file and a separate wait

**A file beats `-p`.** A brief of any length has no shell quoting to survive. The file in the
work directory outlives your context: after a compaction or a restart you can reread what you
asked for, and the next agent can too. Use `-p` for a sentence, and for follow-ups to a
spawn. `--prompt-file -` reads stdin. Write the file after your last `work switch`, because the
work path follows the current work item ([work.md](work.md)).

**Detached spawns survive their terminal.** A foreground spawn blocks your turn until it
ends and dies with your terminal. A detached spawn runs in its own session: closing the
terminal that started it leaves it running. You can launch several, keep working, and wait for them
together. A primary runs `wait` in its harness's background execution, so it keeps working
and answering you while it blocks. Do not poll with `spawn show` or `session log`; `wait`
returns when results are ready. In [interactive agy](harnesses.md#what-an-interactive-session-can-do),
launch with `--bg` through the tool and end your turn instead. The watcher wakes the session
when results are ready.

If a script needs the child's exit code, pass `--no-bg` for that invocation or set
`MERIDIAN_SPAWN_AUTO_BG=false` in the script's environment. A detached launch reports
whether submission succeeded, not whether the child succeeded. An agent passes `--bg`
so the launch detaches even when automatic detachment is off.

Pass `--goal "..."` to state the exit condition the spawn must reach. A goal is a
checkable end state ("`pytest tests/auth` passes"), not a restatement of the task.

## Attach files and reuse a brief

`-f` puts a file in front of the agent with the launch, so it doesn't spend a turn finding and
reading it. Repeat it for more; the brief still comes from `--prompt-file` or `-p`:

```bash
meridian spawn --prompt-file review-brief.md -f src/main.py -f docs
```

A text file goes in whole, up to 100 KiB. A directory goes in as a tree of its files. A larger or
binary file is only named, for the agent to read from disk. Relative paths resolve against the
spawn's task directory, `kb:notes/auth.md` names a file in the knowledge base, and
`meridian -f` does the same for a primary.

When you send the same task about different things, write the brief once with `{{NAME}}`
placeholders and fill them at launch:

```markdown
Review {{AREA}} for {{CONCERN}}.
Report each finding with its file and line.
```

```bash
meridian spawn --prompt-file review-brief.md --prompt-var AREA=src/auth --prompt-var CONCERN="error handling"
meridian spawn --prompt-file review-brief.md --prompt-var AREA=src/api --prompt-var CONCERN=@concerns.md
```

`KEY=@FILE` takes the value from a file (not with `--machine`). A placeholder with no value stops
the launch, naming it, so a half-filled brief never runs. Add `--dry-run --json` and read
`composed_prompt` to see the filled brief.

## Choose the agent and model

```bash
meridian spawn subagents                 # recommended agents, their models and backups
meridian spawn subagents session-miner   # what one runs on now, and its other models
meridian spawn -a session-miner -p "What did I decide about the config format?" --dry-run
```

A plain `meridian` session with no profile can delegate. If your session can spawn,
`meridian spawn subagents` shows its
[`subagents` list](agents.md#let-an-agent-start-other-agents), or this built-in when there's
no list:

- `session-miner` finds and quotes what the user said in past Meridian sessions. It is read-only and returns its quotes in its report.

Run `meridian spawn subagents --all` to see other installed profiles, including ones from
packages, such as `explorer` and `web-researcher` from
[meridian-base](https://github.com/haowjy/meridian-base). A project profile in `.mars-src/agents/` with the same name replaces the built-in; a built-in beats a package or `~/.mars` copy unless
`spawn.builtin_agents = false`. To turn the built-in off and use a package's or `~/.mars` copy
instead, see [Built-in agents](reference/configuration.md#built-in-agents).

Omit `-a` for a general bounded task; the child runs with no profile and cannot spawn.
Use `-a AGENT` to pick a profile and `-m MODEL` to override its model for one spawn. When an
agent's models carry notes on when to pick each, the list prints them under the agent
([an example](agents.md#see-your-agents-and-pick-a-model-for-one-run)).
The built-in doesn't pin a model. Set `default_model` under `[settings]` in `mars.toml` to
pick your default rather than inheriting the harness's. Set a Mars `[agents.session-miner]`
overlay to pick a cheaper model for just that agent:

```toml
# mars.toml, if haiku runs on a harness you have set up
[agents.session-miner]
model = "haiku"
```

An agent whose profile sets [`cross-family: lab`](reference/agent-profile.md#cross-family)
avoids running on a model from the same lab as the spawning session: when its default shares your
session's lab, a fresh spawn takes the first eligible backup from another lab instead (in the
profile's `models` order, skipping `no-fallback` entries and unavailable models). Pass `-m MODEL`
to override it for one spawn, or turn it off for every agent with `cross-family = []` under
`[settings]` in `~/.mars/config.toml` ([how](reference/agent-profile.md#cross-family)).
`meridian spawn subagents NAME` shows the substitution before you launch:

```text
reviewer runs on neon (gemini-4-neon) · agy · medium, in place of its default opus (same lab as your model)   [~/project/.mars/agents/reviewer.md]
```

From a bare terminal or a session whose launch model Meridian does not know, `cross-family` does
not apply, the agent keeps its normal model resolution, and `meridian spawn subagents NAME` prints
`cross-family (lab) did not apply because this session's model is unknown.`.

[Agents](agents.md) covers choosing and changing models. See [spawn capability](reference/agent-profile.md#platform-rules)
for which launches may delegate.

## Preview with `--dry-run`

`--dry-run` resolves everything and runs nothing: model, harness, why it was routed there,
the project and write roots, the exact harness command, and a `Permissions:` block that
lists what the harness will enforce. Run it before the first spawn of a new agent.

Codex takes its prompt over a connection, not on its command line. Its preview shows the
`codex app-server` command, then the requests Meridian sends it: `baseInstructions` is the
agent profile, `developerInstructions` is what Meridian adds, and `turn/start` carries your
task. A continue or fork that changes those instructions also shows `thread/inject_items`, the
[message that replaces them](harnesses.md#changing-the-agent-or-model-of-a-codex-session). Each is in the JSON under `harness_requests`. To read the profile and skills as the
agent will get them:

```bash
meridian --json spawn -a NAME -p "x" --dry-run | jq -r '.harness_requests[0].params.baseInstructions'
```

OpenCode takes its prompt the same way. Its preview shows the `opencode serve` command, without
the requests.

Values known only at launch show as placeholders, such as `<port>`, `<thread>` and the spawn
ID `dry-run`.

A setup failure (an unknown agent, a model no installed harness can run) prints the same
way and exits 1. A dry run exits 0.

## Read the result

| Command | Reads |
| --- | --- |
| `meridian spawn wait [ID...]` | Blocks, then prints status and report. `--no-full` drops the report body; `--fail-fast` returns on the first failure; `--yield-after-secs N` yields a retry checkpoint after N seconds |
| `meridian spawn show ID` | Status, model, duration, `Agent:`, `Work:` and the report |
| `meridian spawn status ID` | The same without the report body (`--full` adds it) |
| `meridian spawn list` | Recent spawns, running and finished; see [See what ran recently](#see-what-ran-recently). Filter with `--view`, `--status`, `--profile`, `--work`, `--primary`, `--global` |
| `meridian spawn children [ID]` | Direct children |
| `meridian live` | This project's running primary sessions, or every project's with `--global`; see [See which sessions are live](#see-which-sessions-are-live) |
| `meridian spawn tree [REF]` | A primary and the spawns under it; see [See what a session spawned](#see-what-a-session-spawned) |
| `meridian spawn trace` | The work item's spawns as Markdown for a pull request |
| `meridian spawn report show ID` and `report search "text"` | One report, or a search across all reports |
| `meridian spawn stats [REF]` | Runs, outcomes, cost and duration of a spawn and everything it spawned, or of the whole project |
| `meridian session log REF` | The conversation's last 8 turns, in about 8 KB; see [Read a transcript](#read-a-transcript) |
| `meridian session search "text" [REF]` | One session, or the whole project; `--workspace`, `--global`, `--work` widen it |
| `meridian session browse` | Interactive list: Space opens a transcript, `l` the fork and `--from` lineage, `/` searches transcripts; TERM is the terminal it ran in, see [Go back to the terminal a session ran in](#go-back-to-the-terminal-a-session-ran-in) |

When you call `{"args":["spawn","wait","p12"]}` through the Meridian MCP tool,
the wait may return a **Still pending** checkpoint before your harness's tool
timeout. Re-run the wait with the same ID to collect the result. This cap also
applies if you ask for a longer `--yield-after-secs` or `--timeout`; a shorter
explicit `--timeout` still fails as it does in a shell. Shell waits are unchanged.

### Watch a Rust spawn run

While a spawn is working, `attach` in the Rust build shows new tool calls as short, plain-text
lines. Use it to see which command or file the agent just reached without flooding the terminal
with tool output. A failed call gets an error line if the CLI reports one.

```bash
meridian-next spawn --bg --harness claude --prompt "Run the tests and report what failed"
meridian-next attach p1  # use the handle printed by spawn
```

For the full conversation, including tool results, open it in the native CLI with
`meridian-next attach --tui p1`. Use the native transcript to read past a tool result preview;
the CLI itself may keep very long output in a separate file named in the result.

### Read a transcript

`meridian session log` reads a chat or spawn by **turns**: each user prompt, each idle
injected message (a finished spawn, peer message, or wake), each setup/compaction summary,
and all of the assistant's work until the next input is one numbered turn. Use it when a
spawn's report leaves something out (the commands it ran, the test output, where a cancelled
run stopped) or to see what a human decided in another chat.

```bash
meridian session log p12                 # newest turns (up to 8), in 8 KB
meridian session log c30 --around 24     # turn 24 and its neighbours
meridian session log c30 --expand 25     # turn 25's items (earlier messages, tool calls)
meridian session log c30 --expand 25.2   # item 25.2 in full (whole tool input and output)
meridian session log c30 --tools         # tool calls across the session (or a given range)
meridian session log c30 --user          # only what the user said
```

Each turn prints its **last message whole**. A page stays within 8 KB (so it fits in one read,
including through the Meridian MCP tool) by showing fewer turns rather than cutting message
text; a single turn over 8 KB still prints whole. Navigation (`Earlier:`, `Later:`) sits in the
header so a reader that cuts off long output at the bottom never loses commands. When an
assistant turn has hidden work, one line under its last message counts it and gives the
`--expand` command:

```text
[25] assistant
Chapter 6 drafted, 1,850 words.
(2 earlier messages, 4 tool calls: meridian session log c30 --expand 25)
```

An assistant turn with no text names up to 5 tool calls it ran (`verb target`) with its
`--expand` command. On a spawn, the header names the agent, how the run ended
(`# Session p12 · reviewer · failed (exit 1)`), and `Report: meridian spawn report show p12`
when a report exists.

Turns are numbered once across the whole session, so turn 24 is turn 24 on every page and in
`meridian session search`. A page runs back across a compaction like any other turn, and the
compaction's summary is a setup turn of its own that always prints whole (if a summary is too
large to fit alongside the focus turn, the page drops it rather than cutting it, and `Earlier:`
or `Later:` lands on it). Out-of-range turn or item numbers clamp to the nearest turn or item
with a one-line note instead of failing. The header lists the compaction turns, so
`--from 18 --before 31` reads the turns between two compactions. Its `Later:` stays inside
that range until it reaches turn 31, then continues past it:

```text
# Session c30
42 turns · showing 35-41 · Earlier: meridian session log c30 --before 35
Compactions: [18] · [31]
```

| Flag | Gives |
| --- | --- |
| `--limit M` | Maximum turns (or items with `--tools`/`--expand`) per page (default 8 on turn views); alone, the newest M |
| `--around N` | Turn N (or item `N.K` with `--tools`, item `K` with `--expand`) with its neighbours: up to 8 (or `--limit M`), filled outward within 8 KB |
| `--from N` | From turn N on (item `K` with `--expand`, turn `N` or item `N.K` with `--tools`). With `--before B`, the range from N to just before B |
| `--before N` | Ending just before turn N (item `K` with `--expand`, `N` or `N.K` with `--tools`); the header's `Earlier:` command uses it |
| `--expand N` | Page over turn N's numbered items `N.K` (text, tool calls, mid-turn injected messages) within 8 KB |
| `--expand N.K` | Item `N.K` in full: whole tool input and whole tool output, or whole message |
| `--user` | Only the user's turns, with the same turn numbers |
| `--tools` | List only tool calls (whole session by default, or the given range), paged by item within 8 KB, numbered `N.K` |
| `--no-truncate` | Drop the 8 KB page budget: print every turn or item asked for |
| `--raw` | With `--expand N` or `--expand N.K`, print raw transcript content and metadata (no readability cleanup) |

To export a whole session to markdown, use `meridian session export REF`. To find a term, use `meridian session search TEXT REF` rather than piping a page to `grep`: it
searches every turn and item whole and prints the `--around N` or `--expand N.K` command that
opens each match.

`spawn wait` takes `--metadata` for model, cost, tokens and duration inline; `spawn show`,
`status` and `wait` take `--verbose` for internals. `--format json` is for scripts. Fields of the JSON output (`idle`, `activity`,
`run_boundary`, `failure_pointer`) are in [reference/commands.md](reference/commands.md).

`spawn stats` answers what a delegated tree cost and how often its runs failed. It takes any
reference: a chat ID counts from the run in that chat, and an ID from another project reads
that project. `--session` counts only the runs in one chat, and a spawn ID there means the
chat that spawn continues in:

```bash
meridian spawn stats c123            # the run in c123 and every spawn below it
meridian spawn stats p12 --flat      # p12 alone
meridian spawn stats --session p12   # every run in p12's chat
```

A reference that names nothing fails with a not-found error rather than printing zero runs.

To find what an earlier spawn concluded, search the reports instead of redoing the work, then
read the one that matches:

```bash
meridian spawn report search "rate limit"   # every report in this project
meridian spawn report show p12
```

`report search "text" --spawn REF` searches one spawn's reports instead of the project's. Like
`report show --spawn`, a reference on a saved machine runs the search there, so you can look
through a remote spawn's reports without opening a shell on it:

```bash
meridian spawn report search "timeout" --spawn mini/p3
```

Inside a spawn, printing a terminal report (`show`, `status --full`, `report show`) marks
its completion notice as read, so it is not delivered again. `--no-observe` reads without
marking, for when something else is the real recipient.

### See what a session spawned

Every spawn carries a label: its `--goal`, else its `--desc`, else its prompt's first Markdown
heading (or first line when it has none), skipping fenced code blocks. `spawn list` and `spawn children` print it as the last
column, so ten `coder` rows on one model can be told apart. Pass `--desc` when the prompt's
heading wouldn't say what the spawn is for.

`spawn tree` shows a primary and what it spawned. With no `REF` it shows your own session's
primary; a chat or spawn ID shows that one instead:

```console
$ meridian spawn tree
c21545 / p22546  tech-lead (claude-opus-5-5)  [running]
├─ p22547  design-lead  claude-fable-5-2  succeeded  10m36s  +review  (+1 nested)  fold the answers into the design
├─ p22550  coder        claude-opus-5-5   running    6m16s                         lane A: mux terminal
└─ p22551  coder        claude-opus-5-5   running    6m14s   +testing              lane B: spawn tree and trace

5 spawns (3 running, 2 succeeded)
PR trace: meridian spawn trace
```

Each row is the spawn, its agent and model, its status, how long it ran (so far, while it
runs), the skills its spawner asked for with `--skills`, and its label. A fork or continue that
took its skills from the source session, or a spawn an older build started, shows `-` for
skills; `--all-skills` shows every skill each spawn loaded instead.
Only direct children are listed: deeper ones are counted as `(+N nested)`, and `--depth N` or
`--depth all` opens them. A spawn continued in place is one row marked `(N launches)`.

In a terminal narrower than the table, the tree leaves out skills, then the nested and launch
marks, then the model, then the duration, and shortens labels to fit, so each spawn stays on one
line. Output that goes to a pipe or a file keeps every column whole, so `meridian spawn tree |
less -S` or a redirect to a file shows them all; `--json` gives every field.

`--work SLUG` keeps the spawns of one work item. Without a `REF` it shows every primary that the
item's spawns ran under, and spawns whose primary is gone go under `(no primary)`.

`spawn trace` prints the same history as Markdown for a pull request. It covers every spawn of
your current work item (`--work` names another), wherever it ran: other worktrees, other
branches, and sessions that have since ended, with the spawns nested under them. It reads only
Meridian's records, so it works without git:

```console
$ meridian spawn trace
<!-- meridian:spawn-trace session-views -->
**Spawn trace**, work item `session-views`: 4 spawns

- c21545 tech-lead (claude-opus-5-5)
  - p22547 design-lead (claude-fable-5-2): fold the answers into the design
    - p22548 reviewer (claude-opus-5-5) [failed]
  - p22551 coder (claude-opus-5-5) [running]: lane B: spawn tree and trace
```

A line shows the spawn's `--goal` or `--desc` when its spawner set one, and its status when it
didn't succeed. It never shows prompt text: a prompt can name a private project or path, and a
pull request is often public. An `@name` in a label is printed as code, so posting the trace
doesn't notify that GitHub user. Edit the comment to say what each spawn did, and carry those words
over when you replace it.

Paste the trace into the pull request body, under its references, and refresh it after each
review round. If you post it as a comment
instead, the first line is a marker, so you can find your earlier comment and replace it rather
than posting a second one:

```bash
meridian spawn trace > trace.md
id=$(gh api 'repos/{owner}/{repo}/issues/123/comments' --paginate \
  --jq '.[] | select(.body | startswith("<!-- meridian:spawn-trace")) | .id' | head -n1)
if [ -n "$id" ]; then
  gh api -X PATCH "repos/{owner}/{repo}/issues/comments/$id" -F body=@trace.md
else
  gh pr comment 123 --body-file trace.md
fi
```

When one work item produced several pull requests, `--checkout PATH` keeps only the spawns that
worked inside that checkout, and `spawn trace p12 p30` traces exactly those spawns and what they
spawned. A trace of named spawns names no work item in its header, since they may belong to
several, and it doesn't take `--work`. `--json` prints the trace as data, with the Markdown in `markdown`.

### See which sessions are live

`meridian live` lists the primary sessions running on this machine for the project you are in,
so you can see which ones are working, which wait on you, and which you can message. Add
`--global` to see every project's at once, when you come back and don't know what is still
running where:

```console
$ meridian live --global
LIVE PRIMARIES (this machine · 4 reachable)

CHAT    PROJECT       AGENT                           WORK           STATE            CHILDREN  TERM
c21569  live-probe-h  claude-haiku-5-5                -              idle             -         live-probe-h
c21568  live-probe    claude-haiku-5-5                -              working          -         probe:tmux
c21559  voluma        product-lead (claude-opus-5-5)  -              idle 17m (warm)  -         -
c21545  meridian-cli  tech-lead (claude-opus-5-5)     session-views  idle 3m (warm)   1 active  -

Message: meridian message <chat_id> "..."  (add --wake if it is held)
More: --details (spawn, agent, harness, cwd, attach)
```

Inside a project the title names it, `LIVE PRIMARIES (meridian-cli on this machine · 1 reachable)`,
and the last line gives the `--global` command. In a folder that isn't a project (no
`meridian.toml` or `mars.toml`, and no Meridian session has run there), `meridian live` lists
every project. `-C PATH` or `--project ID` lists another one.

STATE says what the session is doing:

| State | Means |
| --- | --- |
| `working` | A turn is running |
| `waiting on you` | The harness is asking you something, such as a permission |
| `idle 17m (warm)` | Idle for 17 minutes, its prompt cache still warm: a message is cheap |
| `idle 47m (COLD)` | Its prompt cache has expired: a message re-reads the whole conversation, so `meridian message` holds it unless the session is [small](notifications.md#small-sessions-may-go-cold), you add `--wake` or you set [`wake = "always"`](messaging.md#choose-when-a-message-wakes-a-session) |
| `idle` | Idle, with no turn timed yet |

A session whose message socket can't be reached keeps its state and adds `, no route` (for
example, `working, no route` or `idle 47m (COLD), no route`). When every row shows `, no route`,
`meridian live` most likely ran in a sandbox that blocks access to their message sockets
(under `~/.meridian/s/`), and the footer says so; run it through the `meridian` MCP tool, or
from a terminal, to check reachability.

`(you)` marks the session that ran the command. CHILDREN counts the spawns running under the
session at any depth; `meridian spawn tree <chat>` shows them. TERM is the tmux
`session:window` or herdr terminal the session runs in, recorded when Meridian started it, so a
session started before 0.35.1 shows `-`.

In a terminal narrower than the table, `meridian live` leaves out TERM, then CHILDREN, then
AGENT, and shortens AGENT and WORK, so each session stays on one line; an empty column goes
first. With typical rows, an 80-column terminal keeps every column but TERM and CHILDREN, and a
60-column one keeps CHAT, PROJECT, WORK and STATE; `--details` still shows each agent and
model. Piped or redirected output keeps every column (`meridian live | less -S`).

`--details` adds a block per session with its spawn ID, agent and model, harness, working
directory and the
command that puts your terminal on it (see
[Go back to the terminal a session ran in](#go-back-to-the-terminal-a-session-ran-in)):

```text
c21568
  spawn:   p22569
  agent:   claude-haiku-5-5
  harness: claude
  cwd:     /tmp/live-probe
  attach:  tmux -S /tmp/tmux-1000/liveprobe attach -t %0
```

`meridian live --json` prints the same rows as `meridian spawn list --primary --view active --json`,
and `meridian live --global --json` the same as `meridian spawn list --global --primary --json`.
Each primary row carries `chat_id`, `reachable`, `active_children`, `is_caller`,
`mux_terminal`, `harness` and `cwd`, so a script can pick a session to message without
parsing the table. The list has no row limit. `meridian live --machine NAME` lists every
project's sessions on a saved machine, or one project's with `--project ID` added; see
[Reach another machine](messaging.md#reach-another-machine).

### See what ran recently

`meridian live` shows only running primaries. To find a spawn that already finished, or see how
the last few went, use `meridian spawn list`: this project's 20 most recent spawns of every
status, with the running ones first.

```console
$ meridian spawn list --limit 4
SPAWN   CHAT    AGENT                           WORK           STATE           DURATION  DESC
p22551  c21550  coder (claude-opus-5-5)         session-views  running         6m14s     lane B: spawn tree and trace
p22546  c21545  tech-lead (claude-opus-5-5)     session-views  idle 3m (warm)  1h22m     -
p22547  c21546  design-lead (claude-fable-5-2)  session-views  succeeded       10m36s    fold the answers into the design
p22540  c21539  reviewer (gpt-6.3-astra)        -              failed          1m18s     Review the export format
(4 of 318 shown — use --limit to see more)
```

CHAT is the chat the spawn is in, which `meridian message` and `meridian session log` take. STATE
is a running primary's state in the words `meridian live` uses, and any other spawn's
[status](#statuses-and-exit-codes). DURATION is how long it ran, or has run so far.

Narrow it to what you are looking for, or raise the limit:

```bash
meridian spawn list --view active          # only what is running, spawns included
meridian spawn list --failed --limit 50    # what went wrong lately
meridian spawn list --work auth-fix        # one work item
meridian spawn list --global               # running spawns in every project
```

In a terminal narrower than the table, the list leaves out DURATION, then WORK, CHAT and AGENT,
and shortens the rest to fit.

## Pick up earlier work

Four flags start a session from earlier work. Each takes a spawn ID (`p12`), a chat ID
(`c123`), a raw harness session ID or a symbolic reference (below). Inside a Meridian session
`--fork`, `--fork-fresh` and `--from` default to your own spawn ID.

```bash
meridian --from c123                  # fresh primary carrying c123's typed flags and local task dir
meridian spawn --from c123 -p "..."   # fresh child carrying c123's typed flags (not [primary] agent)
meridian --from c123 -a reviewer      # reviewer's profile outranks c123's choices
meridian --fork c123                  # branch c123's transcript with its agent, model, skills and checkout
```

**The inheritance rule:** `--from` carries only what was chosen explicitly for the first source
session — the flags typed for it (`-a`, `-a ""`, `-m`, `--harness`, `--effort`, `--approval`,
`--sandbox`) when it belongs to the same project (same committed project ID locally or on a
saved remote `<machine>/<id>`, or the same ad-hoc directory locally). Everything else comes from
current config and profiles. Typed flags always win. A typed `-a` naming an agent other than the
source's chosen agent puts that agent's profile above the source's choices; otherwise the
source's choices sit above the profile. `--from` carries no skills. Meridian prints an
`Inherited from <ref>:` note listing what came from the source.

So when nobody typed an agent for the source, `meridian --from c123` starts in today's default:
`primary.agent`, else the one the project's packages name, even if `c123` ran with no agent. Add
`-a ""` to start with none.

- **`--fork`:** continues a native transcript, so it additionally pins the source's harness,
  checkout (offering to relocate to the project root in a terminal, or failing with a relocate
  command otherwise), agent (including no agent if it ran without one, and failing with a
  `--fork-fresh REF -a <agent>` hint if a named profile is missing), model (whatever chose it, to
  keep the prompt cache warm) and resolved skills (only when the running agent is the source's).
- **`--fork-fresh`:** keeps the fork's pinned harness, checkout and same-agent skills, and
  otherwise follows `--from`. If the source's agent is missing, it warns and falls back to the
  default agent without carrying the fork's skills onto the fallback.
- **`--from`:** starts fresh with no transcript. A primary also takes a local same-project
  source's task directory unless `--task-dir` or `--work` is passed (warning and falling back if
  it is gone; a remote path is never used locally); a child `meridian spawn --from` keeps its
  parent's task directory unless `--task-dir` is passed. A source in another project, an ad-hoc
  project on another machine, or a remote source whose checkout moved carries only the prompt
  reference. An inherited model or harness that cannot run here (for example a harness excluded
  by `[spawn] deny_headless_harnesses`, an unknown alias, or a model incompatible with a typed
  `--harness` or `-a`) is skipped by Mars with a warning.

| Flag | What you get | Use it when |
| --- | --- | --- |
| `--continue p12 -p "..."` | The same transcript, checkout (offering to relocate in a terminal, or failing with a relocate command if gone) and spawn ID (`p12` stays `p12`) | The agent has more to do on the same task. Its prompt cache is still warm, so it is the cheapest and fastest way back |
| `--fork p12 -p "..."` | A new session branched from `p12`'s transcript, pinning its harness, checkout, agent, model, resolved skills, and explicit effort/approval/sandbox | You want to try a second approach, or ask a different question of the same context, without changing what `p12` knows |
| `--fork-fresh p12 -a reviewer -p "..."` | A branch pinning `p12`'s harness and checkout, with `--from` inheritance and `-a`, `-m`, and `--skills` allowed to override (keeping the source's resolved skills only when the agent stays the same) | The context is right but the agent or model should differ. The system prompt changes, so the cache is colder |
| `--from p12 -p "..."` | An independent session whose prompt carries references to `p12`, not its transcript, inheriting what `p12` chose explicitly (not skills) when in the same project (and for a primary, its local task dir) | The transcript grew too long, or the new task needs a clean start. The agent reads what it needs with `session log` |

`--continue` needs a prompt; without one it exits 1, because resending the original prompt
would redo the task. If you type `--fork p12 -a reviewer` (or supply `-m` or `--skills`),
Meridian notes that it is using `--fork-fresh` and takes the new settings.

The same four work on a primary: `meridian --continue c123`, `meridian --fork`,
`meridian --fork-fresh -a ...` and `meridian --from`. A primary prints its chat ID when it
ends. A bare `meridian --continue` opens `meridian session browse` to pick one. A native
`/resume` inside a harness is followed on a best-effort basis; `--continue CHAT` and
`session browse` are the reliable routes because they record which run owns the chat.

Pass `--from` more than once to start from several sessions at once, as in
`meridian --from c12 --from c15`: each source gets its own reference block in the prompt, the
new session inherits its default launch settings from the first source, and it joins the first
source's work item that belongs to this project.

A source's launch settings, work item and task directory carry only in its own project; when
you start in another project, `--from` carries only the prompt reference (and a local source's
work folder by path):

```bash
cd /other/project && meridian -a AGENT --from cNNN
```

`--from` also tells the new spawn where the old one stopped: for a chat or primary it
shows the session and the report of the spawn that ran it, or, with no report, the catch-up
steps (the work item's state, `session log <chat> --limit 20`, then `session search`).
`<machine>/<id>` reads a session on a saved machine; that machine sends the same block, never
the transcript.

`--continue` refuses when the chat is held: a run that started in `c123` keeps its lock
until the process exits, even after `/clear` moved the conversation to `c130`. Meridian
waits about two seconds, then names the holder. Wait for it to exit, or branch with
`--fork c123`. The other `--continue` errors are in [troubleshooting.md](troubleshooting.md).

### Decide whether to continue a session

`meridian session export REF` writes the whole conversation as Markdown, and starts it with a
triage block: whether the session still runs, the command that continues or forks it, the
`--from` command that starts fresh from it, the terminal it ran in with its attach command, what
it was first asked and where it ended. Write it to a file and read the top to decide whether to
pick the session up, hand it to a new session or leave it:

```console
$ meridian session export c21569 > c21569.md
$ head -20 c21569.md
# Session bceb64bc-9fe7-4d19-930c-bd73e770e5e6

- Source: claude transcript

- Date: 2026-12-08T01:05:41Z

## Triage

- State: stopped
- Continue it: `meridian --continue c21569 -C /tmp/live-probe-h`
- Start fresh from it: `meridian --from c21569 -C /tmp/live-probe-h`
- Terminal: herdr live-probe-h, attach with `hc attach t13h`

### What it was asked

> Run this bash command and nothing else: for i in $(seq 1 40); do sleep 1; done; echo done

### Where it ended

> The command finished and printed `done`. It waited 40 seconds.
```

A running primary can't be continued while it runs, so its block offers `--fork` instead. For a
spawn the commands are `meridian spawn --continue` and `--from`, and a running spawn's block
says to message it. Each command is on one line, ready to paste; outside the session's project,
`-C` is added so a new or forked session starts in that project. For a spawn, "What it was
asked" quotes its brief: the launch facts and `--from` context Meridian put above the brief
are left out. The asked and ended turns are cut at 15 lines; the full text follows in the
transcript.

### Go back to the terminal a session ran in

A primary you start inside tmux or herdr records the terminal it ran in, so you can return to
it, for example to restart a stopped session where it was. `meridian session browse` shows it
in the TERM column: the tmux `session:window`, or the herdr terminal's name. Space opens the
session, and its `attach` line is the command that puts you on that terminal from where you
are now:

```text
 c1002  claude
 term main:review  work -
 attach tmux -S /tmp/tmux-1000/default switch-client -t %12
```

From inside the same tmux server the command is `switch-client`, which moves your client
to the pane. From outside tmux it is `attach`, and from inside a different tmux server it is
`env -u TMUX tmux -S … attach -t …`, which opens the pane nested in your current one (tmux
refuses a nested attach while `TMUX` is set). For herdr it is `hc attach <id>`. A command
wider than the terminal wraps onto more lines rather than being cut off. Run it, then `meridian --continue c1002` in that terminal. Meridian doesn't
type the command for you: the record says where the session started, not what that terminal
shows now, and a restarted tmux server numbers its panes from `%0` again. A session recorded
by Meridian 0.35 or older shows its tmux name with no `attach` command, since only the name was
kept. `session browse --json` returns the record as `mux_terminal` (`kind`, `id`, `socket`,
`name`).

### Spawn references

A command that names one spawn or session (`spawn show`, `wait`, `cancel`, `stats`, `--continue`,
`--from`, `standing`, the `session` read commands) takes a spawn ID, a chat ID or a recorded
raw harness session ID. `--from`, `--fork`, `--fork-fresh`, `meridian --continue` (not `spawn
--continue`) and `session log`, `search` and `export` also take the ID of a session you started
without Meridian: after quitting plain `claude`, `meridian -a AGENT --from <the ID it printed>`
starts a new session that can read the old one. Of these references, `meridian message` takes
spawn and chat IDs, not harness session IDs or selectors; see [Messaging](messaging.md) for its
other addresses. A chat ID names the run live in that chat now, else the spawn that ran it. A
reference that names nothing fails with one not-found error. `--continue`, `--fork`,
`--fork-fresh`, `--from`, `standing` and the spawn and `session` read commands also take the
selectors below. A spawn or chat ID is found from any project, except one issued before
machine-wide IDs (0.28); that ID, a harness session ID or a selector looks only in the current
project, so pass `-C <project>` for one from another project.

| Reference | Resolves to |
| --- | --- |
| `@latest` | The most recently created spawn |
| `@last-failed` | The most recent `failed` spawn |
| `@last-completed` | The most recent `succeeded` spawn |

`meridian message` needs an address, not a selector. Use the spawn or chat ID to
[message a finished spawn](messaging.md#the-spawn-has-finished).

## Work precedence

A spawn attaches to a work item in this order: `--work SLUG` (always wins), then the
ambient session's active item, then the item of the spawn or chat named with `--from`.
So `--from` for context never pulls a spawn out of the item you are in.

## End a spawn

```bash
meridian spawn cancel p12          # inside a session: your own spawn or one below it
meridian spawn cancel-all          # your descendants, excluding primaries
```

If a sibling or ancestor owns the target, Meridian names the owner to message. From a terminal
with no session context, you can cancel a managed spawn across sessions or on another machine. To cancel a live
primary, add `--force`. Bulk cancellation takes `--work SLUG` to narrow the set and
`--include-primaries` to include primaries. To cancel across sessions, run
`meridian spawn cancel-all --include-others` from a terminal with no session context.

Two commands are for the agent inside a spawn that stays open between turns to wait for
something:

- `meridian spawn done` closes the spawn when its turn ends, cancelling spawns it still
  has running and stopping its background tasks.
- `meridian spawn rearm --reason "waiting on CI"` keeps it open. The reason shows in
  `spawn show`. The next check comes 270 seconds after it goes idle, and only when nothing
  visible is running; `--long` waits until the idle limit, for a wait Meridian can't see, such
  as remote CI.

Before a Codex or OpenCode spawn closes, Meridian asks it to check its report against what you
asked for. That report is kept: a bare "Done." in answer to the check is left out. If the spawn
rearms instead, it has said its work isn't finished, so once it goes idle Meridian asks where things
stand, and its reply closes the spawn unless it rearms again. Everything it writes after a rearm is
added below the report, after a `---` line, so `meridian spawn report show ID` has the first report,
any progress notes and the final one, in order. A [message you send it](messaging.md) is different:
the answer replaces the report, and what follows is added below that answer. If the spawn ends
its turn before Meridian can confirm delivery, Meridian adds the reply rather than risk replacing
the report with a reply to something else.

## Statuses and exit codes

| Status | Meaning |
| --- | --- |
| `running` | The spawn exists and its runner holds it |
| `succeeded` | It finished without error |
| `failed` | It finished with an error |
| `cancelled` | Cancelled before or during execution |
| `timed_out` | It exceeded its runtime budget |

`--view` takes `recent` (default) or `all` for every status, `active`, `running`, `completed`, `failed`,
`cancelled` or `timed_out`. Older builds wrote `queued` and `finalizing`; they are not
filters. A `failed` or `timed_out` spawn that ran an agent prints a line pointing at
`meridian spawn subagents AGENT` for when the model or harness is the cause (quota, outage,
sign-in). When the account ran out of quota or credit, the failure also says so, with the command
that continues the spawn once the account works again:
[Out of quota or credit](troubleshooting.md#out-of-quota-or-credit).

A primary launch exits with the status Meridian recorded: the harness's exit code, `0`
for a clean quit, `128+N` when a signal N killed the harness. A signal that cancels Meridian
itself stores and exits the same number: SIGTERM `143`, SIGHUP `129`, SIGINT `130`. A
foreground `meridian spawn` cancelled by a signal ends `cancelled` with those numbers.
A harness that ends itself with SIGTERM also gives `143`; tell the two apart by the spawn's
`cancelled` status.

## Other flags

`--desc "label"` names the spawn in dashboards. `--task-dir PATH` sets the checkout for this
spawn only ([work.md](work.md)). `--approval`, `--sandbox`, `--network`, `--yolo` set
permissions for one launch; [reference/agent-profile.md](reference/agent-profile.md) says which
harness honors which. `meridian spawn -h` lists every flag.

To let one spawn's shell reach only the hosts its task needs, name them:

```bash
meridian spawn --prompt-file brief.md --sandbox workspace-write \
  --network allowlist --network-allow github.com --network-deny gist.github.com
```

Check the `network:` line of `--dry-run`: how completely a harness enforces the list varies
([network rules](reference/agent-profile.md#permissions-by-harness)).

A child inherits the caller's sandbox when it leaves the sandbox unset. If it leaves
network unset, Meridian takes the stricter of the caller's network policy and the
network default for the child's final sandbox. For example, a read-only session can run `meridian spawn -a "" -m MODEL -p "Review this
file"` to start a profile-free child that stays read-only. Meridian prints what the child
inherited. An explicitly weaker policy is refused; pass `--sandbox read-only` or choose a
profile that fits the caller's floor.
