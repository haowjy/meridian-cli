# Choose, change and write agents

An agent is a markdown profile: a model list, skills, tool limits and a system prompt. This page
shows how to see which agents you have, run one on a different model, change which models it
uses, turn a model off, write a new one, make one the default for `meridian`, and limit what it can do. The
examples run in the project [getting started](getting-started.md) builds (`meridian-base`), from
a plain terminal.

```bash
meridian spawn subagents --all            # every agent the project has
meridian spawn subagents explorer         # what one runs on, and the other models it can use
meridian spawn -a explorer -m opus -p "Review the diff on this branch" --bg
```

## See your agents and pick a model for one run

`meridian spawn subagents --all` lists every agent the project has, then what each alias it names is
for (the lines below are shortened; `meridian-base` gives `cold-reader`,
`explorer`, `kb-lead`, `session-miner` and `subagent`):

```
- explorer [luna → haiku]: Spawn to find what bears on a question in an area of files and history too large to search yourself; ...
- kb-lead [opus; backups sonnet, haiku]: Spawn when a change settles, after its review fixes land, ...
- subagent [luna → sonnet; backup haiku]: Spawn for a bounded task no specialist agent fits. Pass the full task and the context it needs.
What each model alias is for:
  haiku: Summaries, classification, notes and light parallel subagents.
  opus: Orchestration, conversation, writing, and judging code quality and direction.
  sonnet: Daily implementation, frontend polish, documents and bounded review.
In brackets: the model a spawn runs on now (after an arrow, in place of the default before it), then its backups in the order tried (cached, not checked). -m MODEL runs one spawn on another model, listed here or not.
More: meridian spawn subagents NAME (every model an agent lists, and why one can't run).
```

The name before the bracket is what `-a` takes, and every model in the bracket is what `-m`
takes. A spawn started now runs on the first model, unless the bracket opens with an arrow:
then it runs on the model after the arrow, and the one before it is the default that can't run.
`luna → haiku` means the default `luna` can't run in this project (it routes to a harness that
isn't installed, that the project doesn't link, or that the project denies with
`[spawn] deny_headless_harnesses`), so its backup `haiku` runs instead. The models after
`backups` are the ones a launch tries next, in order, when the running one is down; only backups that can run are shown. `can't
run` means no model on the list can. The bracket comes from cached data: a model it shows can
still fail at launch, and `meridian spawn subagents NAME` then says why.

An agent whose models carry a [`when` note](#change-an-agents-models) lists those notes under it, so
you can match the model to the task without another command. In a project with a `coder` that lists
`opus`, `neon` and `helium`, plus `astra` on request, it looks like this:

```
- coder [opus; backups neon, helium]: Spawn for open-ended or harder implementation ...
  opus: New features and from-scratch builds.
  neon: Fix rounds, polish, and simplifying existing code.
  astra (on request): 3D and visual scenes, and hard problems with a finish line it can check.
```

For a fix round you would add `-m neon`. A model marked `(on request)` never runs unless you pass
`-m`, so it isn't in the bracket. `helium` has no `when`, so it has no line, and neither does a model
that can't run here.

Under the agents, each alias named above, on-request ones included, appears once with its
`description` and `note` from `[models.NAME]` in Mars config: what the model is like whichever
agent runs it. A bracket can also name a raw model ID, such as `opencode-go/deepseek-v4.1-flash`; it
has no alias, so it has no description and no line in the key.
`(primary)` marks a lead, which gets its own session (`meridian skills handoff__meridian`); spawn
one only when nobody will steer it.

Without `--all`, a session that can spawn sees its agent's
[`subagents`](#let-an-agent-start-other-agents) list, or the
[built-in `session-miner`](spawning.md#choose-the-agent-and-model) if it has no list. A plain shell
also sees `session-miner`. The list is advice: a spawner can launch any installed agent with
`meridian spawn -a NAME`. Use `--all` to inspect every installed agent, including
`model-invocable: false` ones, even from a session that cannot spawn.

Name one agent to see its whole list of models, including those that can't run and on-request ones
with no `when`:

```
$ meridian spawn subagents explorer
explorer runs on haiku (claude-haiku-5-5) · claude, in place of its default luna   [.mars/agents/explorer.md]
Change it for one spawn with -m:
  luna      default  can't run: `codex` is not a target of this project
  deepseek  backup   can't run: no installed, permitted harness offers `deepseek`
  hydrogen  backup   can't run: no installed, permitted harness offers `hydrogen`
  haiku     backup   Summaries, classification, notes and light parallel subagents.
Any model a harness here runs works with -m, on this list or not: meridian mars models aliases (aliases and what each is for), meridian mars models list (harness models; --all adds hidden ones).
```

Each row shows what the model is for on this agent (the profile's `when` for it, when it has
one), then what the model is like (its description). Pick the model by the first and write its
brief by the second.

The path in brackets is the file that decided the list: the installed profile, or the config
file whose overlay replaced the list or set `model` (`~/.mars/config.toml`, `mars.toml` or
`mars.local.toml`; an overlay that only appends with `"..."` leaves the profile's path). Each other entry is a **backup** (tried in order when the entries
before it can't run) or **on request** (it runs only when a caller asks, with the note saying when
asking is worth it). Pass `-m` to run one spawn on any of them:

```bash
meridian spawn -a explorer -m sonnet -p "Map the retry layer" --dry-run
```

`--dry-run` prints the resolved model, harness and command without starting a session (it still
needs `-p` or `--prompt-file`). A model you name with `-m` is the one that runs; it is never
swapped for a backup. `-m` is the way to try a model once. To change what an agent uses every
time, edit its list as below.

`-m` isn't limited to the agent's list: it takes any alias or model ID a harness here runs.
`meridian mars models aliases` lists the aliases with what each is for, and
`meridian mars models list` the models your harnesses offer (`--all` adds the hidden ones).

## Change an agent's models

Don't edit `.mars/agents/`: a package update replaces it (saving your copy under
`.mars/conflicts/`). Write an `[agents.NAME]` table in
Mars config instead, and it survives package updates. The three files, lowest first:
`~/.mars/config.toml` (every project you open), `mars.toml` (this project, committed) and
`mars.local.toml` (this project, your machine only). Each edits the list the one below produced.
Every file with a `models` line carries the version floor:

```toml
[settings]
min_mars_version = "0.42.0"
```

**Move the default.** `model` puts that model first and keeps the previous default as the first
backup (the same list as `models = ["sonnet", "..."]`, where `"..."` stands for the list below). To
drop the previous default instead, use `{ model = "old", drop = true }` beside `"..."`, or a
`models` list without `"..."`.

```toml
[agents.explorer]
model = "sonnet"
```

**Add a model that runs only on request, with a note.** `"..."` stands for the package's list, so
the agent keeps following the package when it changes its list. A line without `"..."` replaces
the list.

```toml
[agents.explorer]
models = [
  "...",
  { model = "opus", no-fallback = true, when = "Rare full step-back review" },
]
```

`meridian spawn subagents explorer` then shows, after the profile's own entries:

```
  haiku     backup      Summaries, classification, notes and light parallel subagents.
  opus      on request  Rare full step-back review
```

A plain name after `"..."` is a backup, tried last. `no-fallback = true` makes the entry
on-request: it is never the default and never a fallback. `when` is what a lead agent reads to
decide whether to ask for it, and `meridian spawn subagents` prints it under the agent. Give every
on-request model a `when`: without it, that list leaves the model out. A note that holds for a model wherever it runs (a quota, a privacy
rule) goes on the alias instead: `[models.opus]` with `note = "Team quota: at most 3 at once"`.

**Let the CLI write it.** These commands write the same lines and keep the file's comments:

```bash
meridian mars agents set explorer --models 'haiku,...'     # default first; "..." is the package's list
meridian mars agents set explorer --models 'haiku,...' --user-config   # in ~/.mars/config.toml
meridian mars models alias fable claude-fable-5-2 --harness claude \
  --note "Escalation only; slow and costly." --for explorer
```

`agents set` takes plain names, so edit the file for a `when` or `no-fallback`. `models alias
--for explorer` adds the alias to the agent's list as on-request (`--backup` or `--first` place it
elsewhere).

**The alias trap.** In a project whose packages define no aliases (`meridian-base` does, so you
won't see it there), any `[models.NAME]` table replaces *all* of Mars's built-in aliases (`opus`, `sonnet`, `haiku`, `codex`, `gpt`, `gemini`). An agent whose default is one of
them can then no longer run. With a package whose `reviewer` lists `sonnet`, `haiku` and `opus`,
adding only

```toml
[models.fable]
harness = "claude"
model = "claude-fable-5-2"
```

gives `meridian spawn subagents reviewer`:

```
reviewer can't run: model fallback candidates exhausted for `sonnet`; no alias or model named `sonnet` exists. ...
  sonnet  default       can't run: no alias or model named `sonnet` exists. ...
```

and `meridian mars models aliases` lists only `fable`. `meridian mars models alias` writes such a
table, so it does the same. Name a model that already has an alias (`meridian mars models
aliases` lists them), or define your own `[models.*]` only when you also define every alias your
agents use.

Backups, replacing the list, keeping a model to one harness and the full merge rules are in
Mars's `config/choosing-models.md`, in the docs folder `meridian mars -h` prints. The overlay's
other fields (`effort`, `sandbox`, `approval`, `network`, `tools`, `append_instructions`) are in the
[overlay reference](reference/agent-profile.md#overlays-agentsname) and
[your own instructions](reference/agent-profile.md#your-own-instructions-append_instructions).

## Turn a model off for every agent

When a model shouldn't run at all (its cost, its quality, or a lab you don't want reading your
code), disable it once instead of editing every agent's list. In your user file it holds in
every project, and a project can't turn the model back on:

```toml
# ~/.mars/config.toml
[settings]
min_mars_version = "0.52.1"
disabled-models = [{ model = "neon" }]
```

```bash
meridian spawn -m neon -p "Say hi" --dry-run
```

```
Spawn setup failed before initialization: model `gemini-4-neon` is disabled by { model = "neon" } in /home/you/.mars/config.toml
```

`model` takes an alias or a model name. `neon` is an alias `meridian-base` defines, and an alias
covers every version its pattern takes, not only the one it names today: `gemini-3-neon` is off
too, on any provider, and so is a later `neon` the alias moves on to. Any other value turns off the
one model of that name.

Aliases come from packages and config files, so in a project where none defines `neon` the entry
turns off nothing but a model literally called `neon`. A spawn and `meridian mars sync` warn
there:

```
warning: { model = "neon" } in /home/you/.mars/config.toml disables nothing: `neon` is not an alias here, and Mars knows no model of that name
```

To cover such projects too, match the name itself: `{ model-glob = "gemini-*-neon*" }`. The
other kinds of entry are `{ lab = "openai" }` (every model that lab made) and
`{ provider = "openrouter" }` (every route through that provider). Entries in
`~/.mars/config.toml`, `mars.toml` and `mars.local.toml` add up.

What an agent does when its model is off:

- **Its default is off:** it runs its next backup, and the launch warns.
  `meridian spawn subagents NAME` says why:

  ```
  explorer runs on haiku (claude-haiku-5-5) · claude, in place of its default neon   [~/code/app/.mars/agents/explorer.md]
  neon is off: model `gemini-4-neon` is disabled by { model = "neon" } in /home/you/.mars/config.toml
  ```

- **A backup is off:** it is left out of the lists. `meridian mars agents show NAME` names it.
- **Every model on its list is off:** the agent can't run. It never falls back to the
  harness's default.
- **It lists no model:** the harness picks its own, which Mars can't check, so the launch warns.

`min_mars_version` stops an older standalone `mars` from skipping the entry: before 0.52.0 it
ignores `disabled-models`, and 0.52.0 refuses a file with a `model` entry. The list governs what
Meridian launches and what `meridian mars sync` writes into agent files, not a model you switch to
inside a running session. Matching rules and edge cases are under "Disable models, labs, or
providers" in Mars's `config/choosing-models.md`, in the docs folder `meridian mars -h` prints.

## Change an agent's skills

To give an installed agent a skill of yours, or take one away, edit its skill lists in an
`[agents.NAME.skills]` table instead of copying its file. The agent keeps following its package,
and the same three files apply as for [models](#change-an-agents-models), each editing the lists
the one below produced:

```toml
# mars.toml
[settings]
min_mars_version = "0.55.9"

[agents.kb-lead.skills]
load = ["...", "house-style", { skill = "story-memory", drop = true }]
available = ["...", "my-notes"]
```

`load` holds the skills the agent starts with, `available` the ones it may load when it needs
them. `"..."` stands for the list below, `{ skill = "x", drop = true }` takes `x` out of it, a list
without `"..."` replaces it and `[]` clears it. A list you leave out stays as it is. Use the skill's
installed name, after any `rename`. The overlay installs nothing: a skill it adds must already be
installed here, from `.mars-src/skills/` or a package, or `meridian mars sync` warns
`missing-skill`. Check the result with a dry run:

```bash
meridian mars sync
meridian --json spawn -a kb-lead -p "hi" --dry-run   # "skills" lists what the agent loads
```

`min_mars_version` stops an older standalone `mars`, which would ignore the table.

**In a package**, add your skills to a dependency's agent for everyone who installs your package
with `[package.agents.NAME]` in the package's `mars.toml`. It also takes `append-instructions`,
text added to the agent's prompt:

```toml
[package]
requires-mars = ">=0.55.9"

[package.agents.kb-lead]
append-instructions = ["...", "Record what a chapter establishes with `/story-memory`."]

[package.agents.kb-lead.skills]
load = ["...", "story-memory"]
```

Sync installs the agent with the added skills, and the agent's `[agents.NAME.skills]` overlays
apply on top: a project can still drop what a package added. The rules for names and for several
packages extending one agent are under "Extend a dependency's agent" in Mars's
`config/mars-toml.md`, in the docs folder `meridian mars -h` prints.

### Give a skill to one run

To try a skill, or for a task that needs one this once, name it when you start the agent instead of changing the agent:

```bash
meridian spawn -a coder --skills house-style,testing -p "Add the export button"
```

The agent starts with the full text of these skills after its own instructions, as if its profile had them under `load`.
The next new run doesn't have them. `--skills` can be given more than once, and `meridian --skills house-style` starts a session of
your own with it.

**In `meridian-next`**, the rewrite that isn't released yet, `--skills` works without an agent too:

```bash
meridian-next spawn --skills testing --prompt "Which of these tests are slow, and why?"
meridian-next --skills house-style
```

- The first starts an agent that has nothing but the skill, in whichever harness Mars picks. Name one with `--harness`. The
  second is a chat with Claude.
- Each skill brings along what its `SKILL.md` names: the skills under `skills:`, and the agents under `subagents:`, which also give the
  right to [start other agents](#let-an-agent-start-other-agents).
- A skill that isn't installed is left out, with a warning. That goes for [the bundled ones](#the-bundled-skills) too, which
  `meridian-next` doesn't have yet.
- A continued spawn or chat keeps its skills, and a fork has its parent's, so `--continue` and `--fork` take no `--skills`. A
  session that starts `--from` another gets none of that one's: name them again.

## Let an agent start other agents

An agent that runs as a spawn can start other agents only if one of these is so:

- its profile, or a skill that it is started with, lists `subagents`
- its profile has `mode: primary`
- its profile sets `capabilities.spawn: true` under `harness-overrides.meridian-cli`

To let an installed one delegate, for example so a tester can hand a long check to a helper, give it
a list in your config:

```toml
# mars.toml
[settings]
min_mars_version = "0.55.12"

[agents.prober]
subagents = ["session-miner"]
```

`prober` is now offered `session-miner` when it runs `meridian spawn subagents`, and may start
agents, as if its profile had the list. The same three files apply as for
[models](#change-an-agents-models), and each edits the list the one below produced:

- `["...", "reviewer"]` keeps the list below and adds `reviewer`.
- `["...", { subagent = "coder", drop = true }]` keeps it without `coder`.
- `["reviewer"]` replaces it.
- `[]` empties it. A spawn of that agent can then start nothing, unless something else in the list
  above lets it. One you open yourself with `meridian -a NAME` can still start agents.

The list decides what the agent is offered and whether it may start agents at all. It doesn't limit
which: an agent that may start agents can start any installed one by name. A profile that sets
`capabilities.spawn: false` still can't start any, whatever you list. A package can't change this
list for another package's agent.

Check the list, then what a spawn would get:

```bash
meridian mars agents show prober                 # subagents: session-miner
meridian spawn -a prober -p "hi" --dry-run       # the prompt tells it to run `spawn subagents`
```

A name that isn't installed stays in `agents show` and is left out of what the agent is offered,
with no warning. The change reaches new spawns and forks. A session you `--continue` keeps the list
it started with, in `meridian spawn subagents` too. An `agy` conversation keeps the agent
and the list it had when Meridian first tracked it, even when you reopen it with plain `agy` or from
a session of another agent.

**In `meridian-next`** a session keeps the rights that it started with too. To have a spawn that
`spawn list` shows as `warm` use its profile as it is now, run `meridian-next config reload --force`,
then `meridian-next spawn --continue p7 --prompt "..."`.

If Meridian has no recorded profile for an `agy` conversation's agent, it uses the installed one. If
Mars can't find or read that either, the conversation can't start agents until that is fixed and
`agy` is restarted.

## Write an agent

An agent in `.mars-src/agents/` belongs to your project. `meridian mars sync` installs it into
`.mars/agents/`, where Meridian reads it. Start a project with `meridian mars init` if it has no
`mars.toml` (it writes only that file), then create the profile:

```markdown
---
name: reviewer
description: Reviews a change for correctness and regressions; reports findings, edits nothing.
models:
  - sonnet
  - haiku
skills:
  - sessions__meridian
tools:
  edit: deny
  write: deny
sandbox: read-only
network: deny
---

You review changes. Report findings with severity. Do not edit files.
```

Save it as `.mars-src/agents/reviewer.md`, then install and check it:

```bash
meridian mars sync
meridian spawn subagents reviewer
```

```
reviewer runs on sonnet (claude-sonnet-5-5) · claude   [.mars/agents/reviewer.md]
Change it for one spawn with -m:
  sonnet  default
  haiku   backup
```

The `description` is what `spawn subagents` shows a lead, so write it as the sentence that tells
the lead when to pick this agent. The body below the frontmatter is the agent's system prompt.
Commit `.mars-src/` and `mars.toml`; `.mars/` is build output.

The fields you will use most:

- **`models`**: the default first, then backups. An entry can be a mapping:
  `{model: opus, no-fallback: true, effort: high, when: "Hard design calls"}`. On-request entries
  carry `no-fallback: true` and a `when`. (`model:` is the older spelling of a one-model list.)
- **`subagents`**: the agents this one may delegate to. A non-empty list makes the agent
  spawn-capable and tells it to run `meridian spawn subagents` before delegating. Write it on a
  lead: `subagents: [coder, reviewer]`. To change an installed agent's list, use
  [your config](#let-an-agent-start-other-agents).
- **`skills`**: skills loaded into the system prompt. Use `load:` for what the agent needs on
  every turn and `available:` for skills it may load itself.
- **`tools`**, **`sandbox`**, **`network`**, **`approval`**: limits, see
  [below](#limit-what-an-agent-can-do).
- **`mode: primary`** marks a lead; the default is `subagent`.

`meridian skills prompt-authoring__meridian` has Meridian's guidance on writing the prompt body.
Every field is in the [field table](reference/agent-profile.md#frontmatter-fields). Mars's
project-items page (`project-items.md` in the same docs folder) covers the rest of your own
items: skills, MCP servers and hooks, `adopt` for a file that already sits in `.claude/`, and how
an item of yours replaces a package's item of the same name.

### The bundled skills

Meridian's own guidance ships inside the binary. `meridian skills list` shows it:

| Skill | Use it when |
|---|---|
| `work__meridian` | an effort needs a shared work item or an owned lifecycle across sessions |
| `messaging__meridian` | another running session needs a short coordination message |
| `notify__meridian` | a human decision, blocker or finished task needs attention |
| `handoff__meridian` | a brief must launch a new interactive Meridian lead |
| `escalation__meridian` | a delegated agent is refused access or needs a wider boundary |
| `sessions__meridian` | what the human chose must be recovered from past sessions |
| `md-validation__meridian` | checking Markdown links or Mermaid diagrams |
| `prompt-authoring__meridian` | writing agent profiles or skills |

Name one in `skills: load` to give an agent its full text on every turn, or pass
`--skills work__meridian` on one spawn. An agent that does not load one still sees its trigger
line and reads it with `meridian skills NAME`. In a package (not in `.mars-src/`), a profile that
names a bundled skill needs `uses-providers = ["meridian"]` under `[package]`, or `meridian mars
check` fails with `skill-ref.provider`. The load rules and the lead-only skills are in
[Skills](reference/agent-profile.md#skills).

## Make an agent the default for `meridian`

You may not need to: when a package you installed names the agent to start in, plain `meridian`
starts it. To see what you get and where it comes from:

```text
$ meridian config get primary.agent
primary.agent: muse [source: package (writing)]
```

To start in another agent every time, name it in `meridian.toml`. Your choice beats the package's:

```toml
[primary]
agent = "product-manager"
```

`meridian config set primary.agent product-manager` writes the same line, and `meridian config reset
primary.agent` removes it, so the package chooses again. For one launch, use `meridian -a NAME`.

To start with no agent, even though a package names one, set it to an empty string:

```bash
meridian config set primary.agent ""   # every launch in this project
meridian -a ""                         # this launch only
```

Meridian uses the first of these that is set, and an empty value counts as set:

1. `-a`
2. `MERIDIAN_AGENT`
3. `meridian.local.toml`, then `meridian.toml`, then `~/.meridian/config.toml`
4. The first package in the project's `mars.toml` that names an agent. Before the project's first
   `meridian mars sync` there is no answer yet; a launch syncs first, then asks.

If none of them names one, `meridian` starts the harness with no profile. `meridian --dry-run`
prints the result as `Agent: muse (default of package writing)`.

- A session you continue or `--fork` keeps the agent it had, or none. `--from` and `--fork-fresh`
  start in this default unless the source session was started with `-a` or `-a ""`. `MERIDIAN_AGENT`
  is part of the default, so it never changes the agent of a session you continue or `--fork`.
- Spawns don't use this default: a spawn without `-a` has no agent, unless `MERIDIAN_AGENT` names one.
- If the default names an agent that isn't installed, Meridian warns and starts with no profile. A
  name typed with `-a` or set in `MERIDIAN_AGENT` stops the launch instead.
- Up to 0.44, `meridian init --add` wrote the package's agent into `meridian.toml`. That line still
  counts as your choice. Run `meridian config reset primary.agent` to follow the package instead.

If you write a package, name its lead in the package's `mars.toml`, so nobody has to find out which
of your agents to open first:

```toml
[package]
name = "writing"
version = "0.2.0"
schema = 1
requires-mars = ">=0.56.2"

[package.primary]
agent = "muse"                         # agents/muse.md in this package
```

It must be an agent the package ships itself; `meridian mars check` fails on any other name. When a
later release names another agent, your users move to it when they upgrade.

Meridian no longer reads `primary.model` or `primary.harness` (it warns
`Ignoring 'primary.model' ... delete it`). The primary's model comes from the agent's `models`
list or an `[agents.NAME]` overlay ([above](#change-an-agents-models)), and `-m` sets it for one
launch. `primary.effort` and the other keys are in [configuration.md](reference/configuration.md).

## Limit what an agent can do

Run `meridian spawn -a NAME --dry-run -p x` to see what this harness enforces. Its `Permissions:`
block lists each rule with the native flag Meridian used, and marks every gap `partial` or
`unsupported`. The same lines are `permission_report` in `--json`. For the `reviewer` above on
Claude:

```
Permissions:
  [native] tools: edit = deny -> --disallowedTools Edit,Write,NotebookEdit
  [native] tools: write = deny -> --disallowedTools Write
  [platform] platform: tools agent = deny -> --disallowedTools Agent,SendMessage,ListAgents
  ...
  [partial] sandbox: read-only -> ... confines Bash subprocesses only, not Edit/Write; ...
  [partial] network: deny -> ... processes in the same sandbox can still connect over its private TCP loopback, so deny is partial on Linux; ...
```

Read it before you rely on a profile. The four fields do different jobs and do not stand in for
each other:

| Field | Limits | Example |
|---|---|---|
| `tools` | which tool calls the model may make | `edit: deny`, `'bash(git push *)': ask` |
| `sandbox` | what a call that runs may touch on disk | `read-only`, `workspace-write` |
| `network` | whether shell commands may connect | `deny`, or `allowlist` with `network-allow: [github.com]` |
| `approval` | when the harness stops to ask | `default`, `confirm`, `auto`, `never` |

`edit: deny` removes the edit tools, but an allowed shell can still write with redirection; use
`sandbox` to confine the filesystem, and where the report says the sandbox is partial, deny every
tool that can write too. To allow only one command, write an allowlist: `'*': deny` beside
`'bash(rg *)': allow`. The strictest matching rule wins on every harness. A profile's rules
guard a cooperative agent against mistakes; they are not a boundary against an agent trying to
break out.

**In `meridian-next`**, the rewrite that isn't released yet, `approval` and the tools and commands that `tools` denies
hold. `sandbox` and `network` don't yet, `ask` counts as `deny`, and a list of the only tools it may use isn't applied.
`meridian-next spawn -a NAME --prompt x --dry-run` names each rule that the harness can't be held to, and starts nothing.

To change a package's agent for your project without editing it, put the same keys in an
overlay:

```toml
[agents.coder.tools]
"bash(git push *)" = "ask"
```

What each harness does with each field is in
[Permissions by harness](reference/agent-profile.md#permissions-by-harness), and the
project-wide `[settings.tools]` rules are in
[Project-wide tool rules](reference/agent-profile.md#project-wide-tool-rules).

## Where next

- [spawning.md](spawning.md) covers delegating a task to an agent and reading its result.
- [reference/agent-profile.md](reference/agent-profile.md) holds every profile field, the
  permission matrix and the overlay fields.
- [troubleshooting.md](troubleshooting.md) covers an agent that "can't run".
