# Agent profile fields and permissions

Reference for the frontmatter of an agent profile, what each harness enforces of its permission
fields, and the `[agents.NAME]` overlay that changes a profile without editing it. To choose a
model, change one or write an agent, start at [agents.md](../agents.md).

Meridian reads profiles from `.mars/agents/*.md`, which `meridian mars sync` compiles from Mars
packages and your own `.mars-src/agents/`. Never edit that directory; change the source or use an
overlay. `meridian mars list` shows the installed agents and skills (`--json` for scripts).

Mars looks an agent name up in the project's own `.mars-src/agents/`, then your own
`~/.mars/.mars-src/agents/`, then the profiles built into Meridian, then the packages the project
installs, then the packages you installed at the user level (`~/.mars/mars.toml`). It never reads a
target folder: a file committed as `.claude/agents/<name>.md` is only what Claude's own agent tool
sees, so move it into `.mars-src/` with `meridian mars adopt` for `meridian spawn` to run it too. Your own agent with a built-in profile's
name, in either `.mars-src/`, replaces it; otherwise Meridian's built-in wins over a package's copy unless
`spawn.builtin_agents = false`. The built-in subagent is `session-miner`; see
[when to use each](../spawning.md#choose-the-agent-and-model).
The separate `inbox-router` profile is what the
[meridian-comms](https://github.com/haowjy/meridian-comms) router starts to decide where an inbox
message goes. It cannot spawn and is not offered to other agents (`model-invocable: false`):
`meridian spawn subagents --all` lists it with scope `provided`. Its model, harness and effort are
set in [`[inbox.router]`](configuration.md).

A profile is a markdown file. The frontmatter sets routing and policy; the body is the agent's
system prompt, which replaces the harness's own coding prompt on Claude, Codex, OpenCode and Pi
([what Pi still adds](../harnesses.md#your-agent-replaces-pis-prompt)). Meridian adds
[a few working rules](../harnesses.md#working-rules-every-agent-gets) of its own in return. On
`agy` a native custom agent carries the body by default. A spawn without a native agent
file receives the body in its first stdin message; an interactive launch refuses the missing
file and asks you to sync. With `custom_agent = false`, a spawn receives the body in its first
stdin message and an interactive session receives it through the plugin hook.

```markdown
---
name: summarizer
description: Summarizes documents concisely.
models:
  - haiku
---

You summarize documents. Be concise. Return only the summary.
```

## Frontmatter fields

| Field | Type | Default | Purpose |
|---|---|---|---|
| `name` | str | filename stem | A label only. The filename is the agent's name everywhere, including `-a NAME`: `reviewer.md` is `reviewer`. Keep the two the same |
| `description` | str | `""` | One-line description shown in `mars list` and `spawn subagents` |
| `models` | list | none | The models the agent runs on: the first is the default, later entries are backups, and an entry with `no-fallback: true` runs only when a caller asks with `-m`. See [`models`](#models) |
| `cross-family` | str or list[str] | `[]` | Family categories in which a fresh spawn avoids matching its spawner's model. Today's category is `lab` (`cross-family: lab`, or a list for several categories): skip a same-lab default for the first eligible backup from another lab. Requires Mars `>= 0.46.0`. See [`cross-family`](#cross-family) |
| `model` | str | none | The older spelling of the first entry of `models`: an alias or concrete ID. A profile that sets `models` sets no `model` |
| `model-policies` | list | `[]` | Per-model override rules. With `models`, only glob rules belong here. See [`model-policies`](#model-policies) |
| `harness` | str | none | Force a harness: `claude`, `codex`, `opencode`, `pi` or `agy` (agy supports headless spawns and plugin-held interactive sessions) |
| `mode` | str | launch decides | `primary` or `subagent`; see [`mode`](#mode) |
| `standing-context` | bool | `true` | `false` launches the agent knowing only its brief: it is not told to run `meridian standing`, so it never sees standing orders or the work item's goal. See [`standing-context`](#standing-context) |
| `model-invocable` | bool | `true` | `false` hides the agent from `meridian spawn subagents` unless `--all` is given; `-a NAME` still works |
| `user-invocable` | bool | `true` | Accepted, with no effect on an agent: no harness's agent file carries it, and Meridian doesn't read it |
| `subagents` | list[str] | `[]` | The agents to offer in `meridian spawn subagents`. A non-empty list grants spawn capability unless explicitly denied. A spawner with no list is offered the built-in `session-miner`. The list is advisory; a spawner can launch any installed agent by name. `[agents.NAME] subagents` in Mars config [changes it](../agents.md#let-an-agent-start-other-agents) |
| `skills` | list[str] or `{load, available}` | `[]` | Skills loaded into the system prompt; the mapping form also lists skills the agent may load itself. See [Skills](#skills) |
| `tools` | map | none | Per-tool rules: `bash: allow`, `edit: deny`, `web: ask`. A map containing `'*': deny` is an allowlist. A scoped key such as `bash(rg *)` limits a rule to matching calls. MCP rules use `mcp(server)`, `mcp(server/tool)` or, for some calls of a tool, [`mcp(server/tool(parameter:value))`](#deny-an-mcp-call-by-its-parameter). See [Permissions by harness](#permissions-by-harness) |
| `sandbox` | str | none | `default`, `read-only`, `workspace-write` or `danger-full-access` |
| `network` | str | sandbox-derived | `allow`, `deny` or `allowlist`: whether shell commands may open connections. Unset denies under `read-only` and `workspace-write`, allows under `danger-full-access`, and leaves an unset or `default` sandbox harness-native. Built-in web tools stay under `tools: web` |
| `network-allow` | list[str] | `[]` | Hosts permitted by `network: allowlist`. Plain lists add across policy layers |
| `network-deny` | list[str] | `[]` | Hosts denied under `allow` or `allowlist`. Plain lists add and denies win |
| `effort` | str | none | `auto` (send none), `none` (reasoning off), `minimal`, `low`, `medium`, `high`, `xhigh` or `max`. Mars moves it to a level the model and harness take; see [Effort by harness](#effort-by-harness) |
| `approval` | str | none | When the harness stops to ask: `default`, `confirm`, `auto` or `never`. Schema v1 rejects `yolo` in an overlay or installed profile (`meridian mars migrate` rewrites authored profiles); Meridian's `--approval yolo`, `--yolo` and `MERIDIAN_APPROVAL=yolo` still mean `never` |
| `harness-overrides` | map | `{}` | Config for the resolved harness, plus Meridian's own `meridian-cli` block; see [Harness-native passthrough](#harness-native-passthrough) and [Meridian settings](#meridian-settings) |

`timeout` is not a profile field. Set the runtime ceiling in minutes with `--timeout`,
`MERIDIAN_TIMEOUT` or `primary.timeout` in `meridian.toml`.

### `mode`

```yaml
mode: primary    # top-level orchestrators, primary sessions
mode: subagent   # bounded workers, even when launched directly
```

An explicit mode applies regardless of how you launch the profile. If `mode` is omitted or
there is no profile, `meridian` (including `meridian -a NAME`) runs in primary mode, and
`meridian spawn` runs in subagent mode. Set `mode: subagent` when you want the profile to stay
a subagent even when you run it directly.

`meridian spawn subagents` tags explicit primary-mode agents `(primary)`. Mars's static views
still list a profile without `mode` as `subagent`; they don't know how you'll launch it.
A root launch (the session you
steer) receives the lead-only bundled skill triggers whatever its profile's mode, and so does a
primary-mode profile launched as a spawn. On Claude, a primary-mode spawn gets no five-minute TTL
override from Meridian: its cache lifetime comes from the session's environment or Claude's own
default, because these roles can wait on children longer than the spawn default. See Claude prompt
caching in [harnesses.md](../harnesses.md).

### `standing-context`

```yaml
# agents/reader-sim.md
standing-context: false
```

Some agents are only useful if they know nothing but their brief: a reader that must judge a
draft blind would be spoiled by the work item's goal ("fix chapter 3 so the betrayal feels
earned"). Every session Meridian launches is told to run `meridian standing` when it starts,
which prints the project's [standing orders](../work.md#standing-orders) and the work item's goal
and status. With `standing-context: false`, that line is left out of the agent's launch guidance.

Everything else stays: the work and task directory links, the knowledge base and context paths,
the chat and spawn IDs, and anything the caller passes on purpose, such as `--goal`, `--from` or
files named in the brief. A `--from` block still names the source's work item and goal, so leave it
off a blind spawn.

The harness itself still loads the repository's own `AGENTS.md` or `CLAUDE.md` (and Codex,
OpenCode and Pi their equivalents); this key can't stop that. Keep a goal you want hidden out of
those files.

The key is defined by Mars and read by every host that launches the profile, so set it at the
top level, not under `harness-overrides.meridian-cli`.

### `models`

```yaml
models:
  - opus
  - {model: sol, effort: high, when: "Proving invariants, brute-forcing edge cases"}
  - {model: fable, no-fallback: true, when: "Rare full step-back review"}
```

An entry is a model name (an alias, else a model ID, as `-m` takes it) or a mapping with `model`
and any of `when`, `no-fallback`, `effort`, `sandbox`, `approval`, `network` and `append_instructions` (`append-instructions`). The settings
apply when that model runs. `when` is a one-line guide for whoever picks a model;
`meridian spawn subagents` prints it under the agent when the model can run. `mars check` reports as errors a `model` or concrete
`model-policies` rule beside `models`, an empty `models`, a model listed twice, and `no-fallback`
on the first entry.

Mars reads `model` and the concrete `model-policies` rules as the same list: `model` is the first
entry and each rule that is not a glob is a following entry. `models` is the form to write.

### `model-policies`

Rules that apply when the resolved model matches a selector. Use them when one profile should
behave differently under different models, for example higher effort for a weaker one.

```yaml
model-policies:
  - match: {model-glob: "anthropic/*"}
    override: {sandbox: workspace-write}
  - match: {alias: sonnet}
    override: {effort: high}
```

| Selector | Matches on | Example |
|---|---|---|
| `model` | Exact canonical model ID | `model: anthropic/claude-sonnet-4-5` |
| `alias` | Exact alias used to select the model | `alias: sonnet` |
| `model-glob` | Glob against the canonical model ID | `model-glob: "openai/*"` |

Matching is first-match-wins by list order, with no specificity ranking. An `override:` sets only
`sandbox`, `network`, `approval`, `effort` and `append_instructions` (`append-instructions`); Mars fails to load a `mars.toml` rule with any
other key, and `meridian mars migrate` deletes `harness`, `autocompact` and `autocompact_pct` from
authored profile rules. Set compaction on the model alias ([Compaction](#compaction-by-harness))
and `harness` on the profile or the alias. A `model-glob` rule is override-only: it never becomes
a backup. `harness-overrides.meridian-cli.resident-rearm-budget` is a profile-level default, not
an override.

### Harness availability fallback

When a spawn names an agent and the default model cannot run (no alias of that name, or no
installed, permitted harness offers it), Meridian takes the next entry of `models` that can run,
instead of failing:

1. Start from the agent's `models` list as merged with any [overlay](#overlays-agentsname).
2. Skip entries with `no-fallback: true`; they run only when a caller names them.
3. Take the first remaining entry whose alias exists and whose harness is installed and permitted
   (`[spawn] deny_headless_harnesses` and `targets` rule harnesses out).
4. If none qualifies, fail with an error that names each model and why it can't run.

A profile on a machine with only Codex installed therefore runs a `[sonnet, codex]` list on
`codex`. `meridian spawn subagents NAME` shows the result before you spawn: `neon → terra` in the
list view means the default `neon` can't run and `terra` replaces it. A model you name with `-m`
is the one that runs; it is not replaced by a backup.

### `cross-family`

```yaml
# agents/reviewer.md
models: [opus, neon, astra, sol]
cross-family: lab
```

Use `cross-family: lab` (or a list such as `cross-family: [lab]` when naming several categories)
on roles like reviewers that should not run on a model from the same family as the session that
spawned them. Today the only category is `lab`; an unknown category is ignored with a
`cross-family.unknown` warning from `mars validate`. Mars reads a model's lab from its models.dev
`canonical_model_id` prefix (such as `anthropic/`, `google/`, or `openai/`), falling back to
Mars's model-ID rule (such as `claude-*`, `gemini-*`, `gpt-*`) when the model is not in the
catalog. Requires Mars `>= 0.46.0`; an older Mars fails with upgrade guidance when Meridian passes
`--spawner-model`.

When a fresh spawn starts the agent without `-m` and its default model is from the same lab as the
spawner's launch model, Mars walks the agent's `models` list in order with the same eligibility
rules as [Harness availability fallback](#harness-availability-fallback) (skipping
`no-fallback: true` entries and any entry whose alias is missing or whose harness is unavailable or
excluded) and picks the first eligible backup from another lab.

- If no eligible backup from another lab can run, selection falls back to the normal
  [Harness availability fallback](#harness-availability-fallback) order: the default runs if it
  can; if it cannot, Mars tries the remaining eligible entries in `models` order and fails with an
  error naming each model and why it can't run if none qualifies.
- `-m MODEL` skips cross-family substitution and resolves the model you name through normal alias
  and harness resolution, without falling back to a backup.
- A fresh `meridian spawn -a NAME` gets cross-family selection even when the profile sets
  `mode: primary`. Direct primary launches (`meridian -a NAME`), `--continue`, `--fork` (including
  `--fork-fresh`), and sessions whose launch model Meridian does not know skip cross-family
  selection and keep ordinary model resolution.
- Turn it off for every agent with `cross-family = []` under `[settings]` in `~/.mars/config.toml`
  (or a project's `mars.toml` / `mars.local.toml`), with `min_mars_version = "0.46.1"` in the same
  file. Agents a package adds later are covered too.
- Turn it on or off for one agent in `mars.toml`, `mars.local.toml` or `~/.mars/config.toml` with
  `cross-family = "lab"` or `cross-family = []` under `[agents.NAME]`. This beats `[settings]`, so
  one agent can keep it while the rest are off.

`meridian spawn subagents NAME` shows what a spawn from the current session will run and why a
same-lab default was passed over:

```text
reviewer runs on neon (gemini-4-neon) · agy · medium, in place of its default opus (same lab as your model)   [~/project/.mars/agents/reviewer.md]
```

For a `mode: primary` profile, the first line stays what `meridian -a NAME` runs, and a line below
reports when a fresh spawn from this session would substitute another lab's model. When Meridian
does not know the current session's launch model (for example in a bare terminal), the command
notes that `cross-family` did not apply:

```text
reviewer runs on opus (claude-opus-5-5) · claude · medium   [~/.mars/config.toml]
cross-family (lab) did not apply because this session's model is unknown.
```

## Compaction by harness

A profile has no compaction field. Mars takes `autocompact` (an absolute token value) and
`autocompact_pct` (a percentage) from the model alias, in `[models.<alias>]`. The primary session
also reads `primary.autocompact` and `primary.autocompact_pct` from `meridian.toml`, and
`--autocompact` / `--autocompact-pct` override both. The two are separate controls. An alias that
sets its own value wins over `primary.autocompact`.

| Harness | `autocompact` | `autocompact_pct` |
|---|---|---|
| **Claude** | `--autocompact <tokens>` for values from 100000 through 1000000 | `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE=<percent>` |
| **Codex** | `-c model_auto_compact_token_limit=<tokens>` | `-c model_post_turn_compact_threshold_percent=<percent>` |
| **OpenCode**, **Pi** | Not applied | Not applied |

Claude applies the percentage to its autocompact window, so both fields can be set together. A
Claude token value outside 100000-1000000 is not passed to the CLI. `--dry-run` reports every
applied value and every unsupported value or harness.

## Effort by harness

`effort` comes from `--effort`, `MERIDIAN_EFFORT`, the profile or an overlay, a matching
`model-policies` rule, `primary.effort` in `meridian.toml`, or the alias's `default_effort`
([precedence](#precedence)). The levels run `none < minimal < low < medium < high < xhigh < max`;
`none` means reasoning off, and `auto` sends no effort and overrides the lower layers.

Mars reads each model's levels from models.dev and the harness's own list. A level that is not on
both moves to the nearest one that is, a tie goes up, and a move never lands on `none` unless
`none` was asked. `meridian spawn --dry-run` and the launch print a warning when the level came
from `--effort` or `MERIDIAN_EFFORT`, for example ``effort `max` → `high`: `o3` takes low, medium,
high``. A level from a profile, an alias's `default_effort`, `primary.effort` or a stored spawn
moves without a warning; the resolved level shows in the dry-run command and `--json`. A model
that does not reason gets no effort.

| Harness | `none` | `minimal` through `max` |
|---|---|---|
| **Claude** | Claude Code cannot turn thinking off, so Mars moves `none` to `low` | `--effort <level>` |
| **Codex** | `-c model_reasoning_effort="none"` on a model that takes it | `-c model_reasoning_effort="<level>"` |
| **Pi** | `--thinking off` | `--thinking <level>` |
| **OpenCode** | Not applied | Not applied |

## Skills

`skills:` takes a flat list or a mapping. A flat list means every skill is loaded; a name in both
`load` and `available` counts as loaded.

```yaml
skills:
  load: [work__meridian, sessions__meridian]
  available: [review]
```

| How the agent gets the skill | What reaches the agent |
|---|---|
| `load` (or the flat list) | The skill's full text, in the system prompt after the profile body, when the conversation starts (on `agy`, Mars writes the text into the agent file; [a skill the file doesn't hold](../harnesses.md#the-profile-without---agent) comes in a spawn's first message, and an interactive session is told to load it) |
| `--skills NAME` on `meridian spawn` or `meridian` | Same as `load`, for that launch |
| `available` | The skill's name under `# Available Skills`, grouped by `metadata.type`. The agent loads it through the harness's own skill mechanism, such as Claude Code's Skill tool |

Each loaded skill is headed `# Skill: /<name>` with a line saying its text is already loaded and
where its resource files are, so an agent body can name `/solo-dev` although the skill is not in
the harness's skill list. That is the default, `experimental.skill_delivery = "inline"`; `named`
instead delivers one line per skill with its `SKILL.md` path
([experimental skill delivery](configuration.md)).

Set `model-invocable: false` on a skill that only some agents should have, and list it in those
agents' `skills`. They get it under `load` and under `available`, and other agents don't have it in
their `# Available Skills`. A harness has one skill list for all its agents, though, so the
skill stays on that list, where any agent can load it, while an agent there lists it under `available`, or under
`load` when Mars also writes that agent's native file. See
[`model-invocable`](https://github.com/haowjy/mars-agents/blob/main/docs/config/skill-compilation.md#model-invocable).

An exact `--continue` recomposes the system prompt from the launch snapshot, so edits to a profile
or skill apply on the next fresh launch, not mid-conversation. `--fork` keeps that identity too,
except the experimental skill delivery mode, which every fork takes from the current setting;
`--fork-fresh` is the branching form that picks up edits. Claude also
[keeps its own copy of the prompt](../harnesses.md#claude-keeps-its-own-copy-of-the-system-prompt),
which a fork does not reuse.

**Bundled skills.** Meridian's own guidance ships with the binary, and a launch reads it in
place. Every launch gets a compact `# Meridian skills` trigger list; the agent reads a skill with
`meridian skills NAME [RESOURCE-PATH]`, and `meridian skills list` shows the catalog. The bundled
skills are `escalation__meridian`, `handoff__meridian`, `md-validation__meridian`,
`messaging__meridian`, `notify__meridian`, `prompt-authoring__meridian`, `sessions__meridian`
and `work__meridian`. Handoff, notification, messaging, work-item, escalation and
prompt-authoring guidance carries `metadata.mode: primary`: its trigger appears in a root launch
whatever its profile's mode, and in a spawn only when the profile declares `mode: primary`.
Session mining and Markdown validation show to every profile. The `__meridian` suffix is Mars's
`name__source` spelling and stays stable across profiles. A profile that needs one on every turn
puts the suffixed name in `skills.load` (or passes `--skills`); it does not belong in
`skills.available`, because Mars does not project provided skills into harness-native skill
directories. A package that names one in its profiles sets `uses-providers = ["meridian"]` under
`[package]`, or `mars check` fails with `skill-ref.provider`. Skill authoring, variants and
`metadata.type` are in Mars's `config/skill-compilation.md`, in the docs folder `meridian mars -h`
prints.

## Your own instructions (`append_instructions`)

Use `append_instructions` (also spelled `append-instructions`) to add your own text to the prompt: for every run, for one model, or for one agent, without editing the package an agent comes from. Put it in `~/.mars/config.toml` to have it in every project. Unlike `prompting` on an alias (which advises the caller choosing a model), `append_instructions` is delivered to the running model itself.

Add text without discarding a lower layer's text by splicing `"..."`:

```toml
# mars.toml (requires Mars >= 0.52.0)
[settings]
min_mars_version = "0.52.0"
append_instructions = ["...", "Write reports in plain language."]

[models.terra]
append_instructions = ["...", "Keep running until every listed check has a result."]

[agents.coder]
append_instructions = ["...", "Run pytest before reporting."]

[[agents.coder.model-policies]]
match = { alias = "terra" }
override = { append_instructions = "Verify each edit with a targeted test." }
```

`meridian spawn -a coder -m terra` gets all four, in this order. With `-m opus` it gets the first and the third. An agent's entry or rule named by alias applies only when the run is started by that alias; `[models.terra]` text also applies when it is started by the full model ID.

**Where it can be set.** Six places accept `append_instructions`:

- `[settings]` in your own config (applies to every run, with an agent or without). A package can't set it.
- `[models.<alias>]` in Mars config or a package alias (applies whenever a run resolves to that alias's current model, whether started by alias or by full model ID).
- `[package.agents.<name>]` in a package's `mars.toml` (requires Mars `>= 0.55.9`; extends a dependency's agent for everyone who installs the package).
- `[agents.<name>]` in Mars config (applies to that agent on any model).
- An entry in an agent's `models` list, in config or a package profile.
- A `model-policies` rule's `override` (adds text for a model without changing the agent's default model).

**How pieces combine.** Every matching place is appended in order: `[settings]`, alias, agent overlay, then agent-on-model entry or `model-policies` rule. Within one place, a higher layer (`[package.agents.<name>]` < `~/.mars/config.toml` < `mars.toml` < `mars.local.toml`) replaces a lower layer's value; use `["...", "your text"]` to keep the lower layer's text, or `""` / `[]` to clear it. `meridian mars agents show NAME` and `meridian mars models` show the final text, each piece's source file, and any piece a higher layer replaced.

**How Meridian delivers it.** Meridian renders the pieces under a heading naming the resolved model (`# Instructions for <model>`) after Meridian's guidance blocks (and before `# Report` on spawns). That block rides `--append-system-prompt-file` on Claude, `developerInstructions` on Codex, the policy agent prompt on OpenCode, `--system-prompt` (with an agent) or `--append-system-prompt` (without one) on Pi, the first stdin message on headless `agy`, and the session hook on interactive `meridian agy`. `meridian --dry-run` and `meridian spawn --dry-run` show the rendered block. Plain `claude` or `codex` started outside Meridian with no agent gets nothing (native agent files carry the text for the model they name, except `.agy/agents/` which names no model and gets none).

**Resume and model changes.** The launch snapshot stores the resolved pieces:

- `--continue` on the same model replays the stored pieces. Sessions where `append_instructions` were not recorded (older builds, untracked sessions, or rows created by the `agy` plugin) resolve them on the next continue and store the result, using the alias the session was launched with while it still names the same model.
- `--continue -m MODEL` resolves `append_instructions` again with the recorded agent and the new model, and stores the result. A continued or forked Codex session keeps the instructions it started with, so Meridian [sends it the new ones](../harnesses.md#changing-the-agent-or-model-of-a-codex-session) as a message. On `agy`, the append-only transcript keeps earlier blocks alongside the new model's block, and the `# Instructions for <model>` heading distinguishes them; `/new` conversations in the same `meridian agy` process also receive the launch's text, and a conversation that runs as another agent doesn't.
- `--fork`, `--fork-fresh`, `--from` and fallback to a backup model resolve for the model finally chosen.
- Switching models inside a running harness (`/model`) does not change `append_instructions` mid-session.

## Harness-native passthrough

Mars selects `harness-overrides.<resolved-harness>` and passes the block to Meridian without
interpreting it. The block is applied as written and can change anything in Codex's config,
including providers and MCP server commands, so installing a package that carries harness
overrides is installing code you trust. Codex flattens nested mappings to dotted config keys and
emits TOML-compatible scalar, array and inline-table values as `-c` overrides. Network access is
not one of them: a profile that sets `sandbox_workspace_write.network_access` fails to launch; use
the profile's `network` field.

Meridian-owned Codex settings win: native entries that collide with its model, effort, sandbox,
approval, network, writable-root, tool-switch, agent, feature or notification config are skipped.
Meridian does not synthesize Codex MCP config, so `mcp_servers.*` entries pass through. A key
segment containing `.`, `=`, whitespace or quotes cannot be addressed by Codex's `-c` syntax and
is reported as unsupported and ignored. `--dry-run` shows each applied or skipped key, for example
`[native] native_config: some_key = true -> -c some_key=true`. Claude and Pi do not apply native
config; their report lists the key names as `[unsupported] native_config: ... -> not applied for
<Harness>`. `agy` does not apply native config either (keys in `harness-overrides.agy` are
ignored). OpenCode applies only `permission`: its denies and asks join the profile's tool rules
and the strictest match wins; its allows are ignored, and an `ask` or `deny` under `*` raises
every rule. A key named `native-config` inside the selected block is a literal root key and is
flattened like any other.

### Meridian settings

`harness-overrides.meridian-cli` is not a harness. Mars keeps the block in
`.mars/agents/<name>.md`, never lowers it into a harness file and never selects it for a launch;
Meridian reads it from the installed profile.

| Key | Type | Default | Purpose |
|---|---|---|---|
| `resident-rearm-budget` | int | none | Maximum `spawn rearm` grants; omitted means unlimited |
| `capabilities` | map | none | Meridian runtime capabilities. `spawn: false` withholds spawning even from a primary or an agent with a list; `spawn: true` allows it even for a subagent with no list |

```yaml
harness-overrides:
  meridian-cli:
    resident-rearm-budget: 3
    capabilities:
      spawn: false
```

## Permissions by harness

A profile has four separate permission fields:

- `tools` says which tool calls the model may make. `allow` runs a matching call without asking,
  `deny` blocks it, `ask` requires human approval where the harness supports it.
- `sandbox` limits what a call that does run may touch on disk.
- `network` decides whether shell commands may connect to the public internet, host services or
  local sockets. `allowlist` permits only `network-allow` hosts, less any `network-deny` hosts;
  `allow` can also carry denies. It does not decide built-in web tools; use `tools: web`.
- `approval` supplies the harness's fallback prompt behavior for calls that `tools` does not
  decide. It does not widen an allowlist or turn an explicit `ask` into `allow`.

These fields keep a cooperative agent inside its job: a reviewer that can't edit files, or a
worker that can't write outside the project by mistake. They are not a security boundary against
an agent trying to break out. `meridian spawn` has to run outside the harness sandbox to start
children, and it loads things a sandboxed agent can change, such as project hooks, a project
`.venv` or `PYTHONPATH`. An agent that plants code there gets it run unsandboxed the next time
`meridian spawn` runs. Don't rely on these fields to contain an untrusted agent or project.

The fields are not substitutes for one another. `edit: deny` removes edit tools, but an allowed
shell can still write with redirection. Use a sandbox for filesystem confinement; where a table
says the sandbox is partial or not enforced, also restrict every tool that can write.

```yaml
tools:
  'bash(rg *)': allow     # scoped key: pre-approves matching shell commands
  'bash(git push *)': ask
  edit: deny
sandbox: read-only
network: deny
approval: never
```

An allowlist can name exact hosts and IP addresses, `*.x` for subdomains only, and `**.x` for the
apex plus subdomains:

```yaml
network: allowlist
network-allow: [github.com, "*.github.com", "**.pypi.org", 127.0.0.1]
network-deny: [uploads.example]
```

Mars lowercases, sorts and deduplicates these sets. Plain lists add across user, project, local,
profile, overlay and launch CLI layers; a `{replace: [...]}` value clears lower entries where that
surface permits replacement. Denies win. An empty allowlist becomes `deny`. The host grammar,
precedence and replacement rules are in Mars's `config/agent-profiles.md` (the `network` field)
and `config/mars-toml.md` (adding to or replacing a permission list). If Mars predates the
bundle's `network_source` field, Meridian refuses the launch and asks you to upgrade; it names the
selected executable because Meridian's bundled Mars wins over `PATH`, and never falls back to a
harness network default.

A *spawn* is a headless agent launched with `meridian spawn`; a *primary* is the interactive
session started with `meridian`. Supported rules bind both. A profile limits the model, not the
human operating a primary: an OpenCode user can switch to another agent or choose "always allow"
in the TUI.

The tables below use **Native** when the harness carries the requested meaning, **Partial** when
only some of it reaches the harness, and **Not enforced** when it has no carrier. A specific rule
can still be unsupported because Mars has no native name for that capability. Run
`meridian spawn -a NAME --dry-run`: its `Permissions:` section is the per-launch report, with
each gap and the native flag or setting used (`permission_report` in `--json`). The same limits
apply when `approval` or `sandbox` comes from a CLI flag, an environment variable, an
[overlay](#overlays-agentsname) or Meridian config; `network` can also come from an overlay or a
model policy; `tools` comes from the profile plus any `[agents.<name>.tools]` overlay.

### Claude

| Field | Status | How |
|---|---|---|
| `tools` | **Native**, with caveats | Plain and scoped `allow`/`deny`/`ask` use native permissions; a whole-policy allowlist also limits `--tools`. A scoped `bash` `deny` or `ask` is also [checked before your own hooks change the command](#denied-commands-and-your-own-hooks). Claude checks file paths only through `Edit(path)` and `Read(path)`, so scoped `write`/`edit`/`notebook` rules become `Edit(path)` and scoped `read`/`glob`/`grep` rules become `Read(path)`: a scoped deny also refuses Claude's other file edits (or reads) at that path, and `--tools` still lists the tool itself (`Write`, `Grep`). An [MCP parameter rule](#deny-an-mcp-call-by-its-parameter) is **Not enforced** before Claude Code 2.1.352, and **Partial** when its version can't be read. A spawn's plain `bash: deny` under `approval: default` or `confirm` is **Partial**: Meridian carries it in Claude's `manual` mode so the platform grants can run, and that mode still auto-approves Read/Grep/Glob and Bash calls it classifies as read-only. Only a whole-policy `*: deny` allowlist uses `dontAsk`. |
| `sandbox` | **Partial** for `read-only` and `workspace-write`; **Native** for `danger-full-access` | The native sandbox confines Bash subprocesses, not Edit/Write. `danger-full-access` disables it. Meridian launches register the `meridian` MCP server outside the Bash sandbox. It accepts a fixed set of Meridian commands, not arbitrary shell calls. |
| `network` | **Native** in an enabled sandbox; **Partial** in the cases below; **Not enforced** under `danger-full-access` | External host filtering uses `strictAllowlist`, `allowedDomains` and `deniedDomains`; denies win, and `**.x` becomes Claude's pair `x` plus `*.x`. A finite allowlist disables local binding and Unix sockets from ordinary user settings unless it contains `localhost` or `127.0.0.1`; either entry enables Claude's coarse switches for all local binding and all Unix sockets, which is **Partial**. On Linux, host localhost is **Partial**: it is reachable only through Claude's proxy, and clients honoring `NO_PROXY` bypass it (`curl --noproxy '' ...` uses it). Strict deny is **Partial** on Linux because processes inside the same sandbox can still connect over its private TCP loopback. In the user settings root selected by `CLAUDE_CONFIG_DIR`, a non-empty `sandbox.network.allowedDomains` or either proxy-port key produces a warning naming the file, because it can widen access beyond Meridian's projection; the permission report and child guardrail compare only Meridian's projected policy. `deniedDomains` there is narrowing and is not modelled; project `.claude/settings*.json` does not widen the launch-local strict allowlist. The Meridian MCP server runs outside the Bash sandbox and has host network access. |
| `approval` | **Native** without an allowlist or `ask`; **Partial** with one | `auto` uses Claude's `--permission-mode auto`, where a classifier approves or refuses unmatched calls; `confirm` uses `manual`; `never` bypasses prompts. `deny` and `ask` rules hold under `auto`. Claude falls back to `manual` when the model or account does not offer `auto`, and a spawn's report then carries a warning. With an allowlist or `ask`, which stay authoritative instead of being bypassed, a profile that gates a tool through the mode (a plain `deny` or `ask` of Bash, or an unscoped `*: ask`) runs `auto` as `acceptEdits` or `manual`, and `dontAsk` for an allowlist, because the classifier would approve the gated calls. Under `auto`, a confined `sandbox` does not cover Edit/Write outside the working directories and `network: deny` does not cover WebFetch/WebSearch; the classifier decides those. |
| Platform rules | **Native** sub-agent and built-in-agent denies; **Partial** when built-in agents are enabled | Claude cannot deny generic `Agent` while retaining them. The MCP tool is allowed, and exact and prefix Bash grants cover only reads and completion. A matching native `deny` or `ask` wins over a grant; a Bash rule does not apply to an MCP tool call. The CLI checks spawn capability before a child launch. A dry run still checks the caller's sandbox floor. Adding Bash to a whole allowlist also exposes Claude's auto-approved read-only Bash class. |

### Codex

| Field | Status | How |
|---|---|---|
| `tools` | **Partial** | Exact unscoped `web`, `web_search` and `image` allow/deny rules use native switches; a `bash` allow needs none, since Codex's shell is on by default. A whole-policy allowlist turns off web search and image viewing, and so does an `ask` of either (Codex cannot ask, so the stricter result is off). Meridian installs a `PreToolUse` hook on the app-server whenever any shell rule could refuse a command: a `bash` or `*` deny, or an `ask`, scoped or not. A rule Mars reports as covered by a stricter one is not carried; the stricter one is. The hook is **Partial**: it splits a command on `;`, `&&`, `\|\|`, `\|`, `&` and newlines and wildcard-matches each segment, as Pi does. An allowlist (`*: deny`, or any rule that denies unmatched shell commands) needs every segment to match an allow and refuses `$`, backticks, redirection and other shell syntax, so it binds file reads too: allow the read commands the agent needs. It guards against accidents and is not a sandbox: wrapped, full-path or compound forms it does not see (`/usr/bin/uname -a`, `sh -c 'uname -a'`, `sudo git reset --hard`, `bash -c`, substitutions, subshells, scripts, interpreters, `git -C <dir> reset --hard`) get past a deny. The hook cannot ask, so an `ask` is a deny. An agent that can replace the Python interpreter turns the hook off, and `apply_patch` and MCP calls never reach it. A Codex without `hooks/list`, or one that does not list the hook as trusted and intact, refuses the launch. Scoped rules on other capabilities, and every other capability, are **Not enforced**. |
| `sandbox` | **Native** for every explicit non-default mode | An unset value is omitted and Codex chooses (`workspace-write` in a trusted project, `read-only` otherwise, unless the user's Codex config sets one). A spawn holds its children to a `read-only`, offline floor; a primary has none. Meridian launches register the `meridian` MCP server outside the shell sandbox; no rules files are written. |
| `network` | **Native** under `workspace-write` without hosts; **Partial** with hosts; **Not enforced** under `danger-full-access` | `allow` without denies sets `network_access=true`; `deny` or an empty allowlist sets `false`. Host sets use Codex's network proxy and one inline domain map: finite allows are `"host"="allow"`; `allow` plus denies adds `"*"="allow"`; denies are `"host"="deny"`. Any `allow` entry under `features.network_proxy.domains` in the child-selected `$CODEX_HOME/config.toml`, or in `.codex/config.toml` in the child cwd or an ancestor, produces a warning because it can widen access beyond Meridian's projection; a boolean `features.network_proxy` declares no domains and does not warn. Domain `deny` entries there are narrowing and not modelled. Host-map cases are **Partial** because Codex always leaves local services reachable. `read-only` stays offline in Meridian's projection and reports any `allow` or non-empty allowlist **Not enforced**. The Meridian MCP server runs outside shell network restrictions. |
| `approval` | **Native** for `auto` and `never`; **Partial** for `confirm` | `auto` is `approval_policy=on-request` plus `approvals_reviewer=auto_review`, set on every launch so `~/.codex/config.toml` does not decide it; `never` is `never`. A reviewer-approved request can escape the sandbox. Meridian does not use `--approve-for-me`: it refuses `--sandbox`. `confirm` is `on-request` with `approvals_reviewer=user` because Codex has no stricter mode: the user is asked, and a spawn refuses every request. Meridian sets the reviewer on every launch that can escalate, so neither `~/.codex/config.toml` nor a forked thread decides it. |
| Platform rules | **Partial** | Meridian disables Codex's built-in multi-agent feature; `[harness.codex] allow_builtin_agents = true` removes that rule. The `meridian` MCP tool is approved independently of shell rules and runs only supported Meridian commands. The CLI still enforces spawn capability, the sandbox and network floor, and whose spawns `done` and `rearm` may touch. Codex does not project the task-list deny. |

### OpenCode

| Field | Status | How |
|---|---|---|
| `tools` | **Native** on the selected `meridian-<profile>` config agent in V1 and V2, for spawns and primaries | Scoped rules and allowlists work. **Partial** in V2 where distinct `write` and `patch` meanings collapse onto `edit`; the strictest conflicting effect wins. |
| `sandbox` | **Not enforced** | |
| `network` | **Not enforced** except `allow` without denies | `allow` without denies is already satisfied because shell network is unrestricted; `allowlist`, deny exceptions and `deny` are not enforced. |
| `approval` | **Native** unless a `*` tool rule in the profile already decides unmatched calls | `confirm` asks in a primary and denies in a headless spawn; `auto` and `never` allow unmatched calls without prompting. An `ask` or `deny` under `*` in `harness-overrides.opencode.permission` raises the result; its `*: allow` is ignored. `default` leaves OpenCode's behavior, except an otherwise unrestricted spawn keeps Meridian's allow-all fallback. |
| Platform rules | **Native** sub-agent denies and exact/prefix Meridian-command grants | Meridian-command grants are decided before profile rules. |

### Pi

| Field | Status | How |
|---|---|---|
| `tools` | **Native** for mapped tools | Plain rules use `--tools`/`--exclude-tools`; scoped rules, allowlists and `ask` use Meridian's `meridian-permissions` Pi extension, which checks each simple command of a Bash call. A `*: deny` allowlist, a `bash: deny`/`ask` beside scoped Bash rules, or a scoped Bash `ask` also refuses shell syntax the extension cannot split (expansion, redirection, loops, here-docs). Scoped Bash denies are **Partial** when Bash allows unmatched commands (`bash: allow` or `*: allow`): a command the extension cannot split runs unchecked. |
| `sandbox` | **Not enforced** | |
| `network` | **Not enforced** except `allow` without denies | Same as OpenCode. |
| `approval` | **Not enforced** | This does not affect tool-level `ask`, which the extension enforces separately. |
| Platform rules | **Native** | Pi has no native sub-agent or built-in-agent tools, so those denies already hold. When a policy could restrict the shell, the extension grants exact and prefix Meridian commands. |

agy headless spawns:

| Field | Enforcement | Notes |
|---|---|---|
| Scoped `deny` | **Native** | Inline `--settings permissions.deny`; agy's permission matching limits still apply. A `bash` one is also [checked before your own hooks change the command](#denied-commands-and-your-own-hooks). |
| Scoped `ask` | **Partial** | Becomes deny, so the turn can report a refusal instead of ending at an unanswerable prompt. |
| Whole-tool denies / allowlists | **Native** only with a matching native agent file | Stale files are reported partial; no native agent means not enforced. |
| `approval: never` | **Native** | `--dangerously-skip-permissions` (omits `--sandbox`); deny rules remain effective. `yolo` behaves identically. |
| `approval: auto` | **Native** (partial on fallback) when sandboxed; **Not enforced** when headless unsandboxing overrides it | `--mode auto` forces agy's offline terminal sandbox on, so headless launches with `sandbox: danger-full-access` or outbound network use `--settings toolPermission=always-proceed` instead. Otherwise `--mode auto` runs; agy falls back to default when the account, terminal sandbox or admin controls do not allow it, and a spawn's report then carries a warning. |
| `approval: default` | Person's agy settings, or `proceed-in-sandbox` when headless and sandboxed | No `--mode` flag. Headless offline sandboxed launches (`workspace-write` or `read-only` with `network: deny`) set `--settings toolPermission=proceed-in-sandbox` so commands auto-proceed inside the sandbox (`deny` rules still hold). Auto-denied actions with an empty response fail the spawn. |
| `approval: confirm` | **Not enforced** | No mode asks before every edit. |
| `sandbox: workspace-write` / `read-only` | **Partial**; **Not enforced** with `approval: never`, or with outbound network under `default` / headless `auto` | `--sandbox` confines shell only; project and `/tmp` remain writable, and file tools and `BypassSandbox` commands agy approves run outside it. Meridian write commands cannot reach its state. `approval: never` (or `yolo`) turns the terminal sandbox off and omits `--sandbox`. The sandbox blocks all shell network, so `network: allow` or an `allowlist` with a host left after `network-deny`, under `approval: default` or headless `approval: auto` turns it off too, through `--settings toolPermission=always-proceed`. |
| `sandbox: danger-full-access` | **Native** with `approval: never`; **Partial** with `approval: default` or headless `auto`; **Not enforced** with interactive `auto` / `confirm` | `approval: never` (or `yolo`) disables the terminal sandbox via `--dangerously-skip-permissions`. With `approval: default` or headless `approval: auto`, `--settings toolPermission=always-proceed` disables it and skips approval prompts (`deny` rules still apply). Interactive `approval: auto` requires the terminal sandbox. |
| `network` | **Not enforced** except unrestricted allow when unsandboxed, or `deny` when sandboxed (**Partial**) | When the terminal sandbox is active, it blocks shell network by default, though `settings.json` `read_url` rules can still allow domains. With `workspace-write` or `read-only`, an `allowlist` with a host left after `network-deny` turns the sandbox off under `approval: default` or headless `auto`, so every host is reachable; both sandbox and network report unsupported. Meridian projects no network rules. |
| Platform rules | **Not enforced** | No carrier for built-in-agent denies or Meridian command grants. |

agy may sandbox shell commands even without Meridian's `--sandbox` flag, through its own
mode or settings. On personal accounts, `command(...)` allow rules approve a requested
sandbox bypass; they do not automatically move commands outside it. `unsandboxed(...)`
rules are business/enterprise-only and are ignored on personal accounts. Meridian cannot
project automatic outside-sandbox command grants there. Use another harness for nested spawns
that must work without the model requesting a bypass. See agy's
[terminal sandbox documentation](https://antigravity.google/docs/sandbox?tab=cli).

Interactive agy sessions run without a runner and use agy's user-wide Meridian MCP tool; see
[harnesses.md](../harnesses.md#agy-antigravity).

### Capability names

A `tools` rule names a capability, not a harness tool. Mars translates each capability into the
harness's own tool names when it compiles the profile.

| Capability | Covers |
|---|---|
| `bash` | shell commands; scope with a command prefix, `bash(git log *)` |
| `read` | reading a file |
| `write` | creating or overwriting a file |
| `edit` | changing a file (on Claude and Pi this also covers writing) |
| `notebook` | editing a Jupyter notebook |
| `glob` | finding files by name |
| `grep` | searching file contents |
| `image` | viewing an image file |
| `web` | `web_search` and `web_fetch` together |
| `web_search` | searching the web |
| `web_fetch` | fetching a URL |
| `agent` | starting or messaging sub-agents |
| `task` | the task list (todo tools) |
| `skill` | loading a skill on demand; scope with a skill name, `skill(init)` |
| `ask_user` | asking the human a question |
| `plan_mode` | entering or leaving plan mode |
| `workflow`, `cron`, `notifications`, `worktree`, `lsp`, `monitor`, `send_user_file`, `schedule_wakeup`, `remote_trigger`, `tool_search` | Claude-specific tools of the same names (`tool_search` also exists on Codex, `lsp` on OpenCode) |
| `*` | every tool no other rule names; `'*': deny` makes the profile an allowlist |
| `mcp(server)`, `mcp(server/tool)`, `mcp(server/tool(parameter:value))` | MCP tools; the last, `deny` and `ask` only, is [some calls of one](#deny-an-mcp-call-by-its-parameter) |

The harness name each capability becomes, and which harnesses lack a tool for it, is in the tool
name projection table of Mars's `config/agent-compilation.md`. A capability a harness lacks shows
in `--dry-run`: a deny of a tool it does not have is already met, and a rule Mars cannot name
there is reported `unsupported`.

### Allowlists and scoped rules

- A map containing `'*': deny` is a whole-policy allowlist: only the tools it allows exist. The
  list form `tools: [read, grep]` was removed in schema v1; `meridian mars migrate` rewrites it to
  `read: allow` and `grep: allow`, which restricts nothing.
- **The strictest matching rule wins, on every harness:** `deny`, then `ask`, then `allow`,
  however narrow a key is. A scoped allow such as `'bash(rg *)': allow` pre-approves the calls it
  matches and restricts nothing; `bash: deny` beside it turns Bash off. To allow only `rg`, write
  `'*': deny` beside the allow (on Claude also `skill: allow`), or deny what you mean to block by
  scoped key:

  ```yaml
  tools:
    '*': deny
    'bash(rg *)': allow     # Bash runs only rg; every other tool is off
  ```

- The same holds across overlapping capabilities. `edit` covers writes, so `edit: deny` with
  `write: allow` denies writes. `web` covers `web_search` and `web_fetch` the same way. A scoped
  `'write(src/*)': allow` pre-approves writes under `src/` and does not confine the rest;
  `write: deny` beside it denies `src/` too. To confine writes, use `sandbox`.
- `approval: never` means "do not prompt"; it does not mean "ignore `tools`."
- On a Claude spawn under `approval: default` or `confirm`, a plain `bash: deny` is not emitted
  as `--disallowedTools Bash`, which would also block the spawn's `meridian spawn done`/`rearm`
  grants. The `manual` permission mode refuses the other Bash calls instead, but Claude still
  runs calls it classifies as read-only, such as `cat` or `ls`; the dry run marks the rule
  `partial`. Under `auto` or `never` the deny is native and those grants are blocked (also
  reported).
- Mars normalizes a Bash prefix ending in `:*` to a space before the wildcard: `bash(git push:*)`
  becomes `bash(git push *)`. Write the space form. Colons in non-Bash patterns stay literal.
- MCP rules use `mcp(server)`, `mcp(server/tool)`, `mcp(server/*)`, `mcp(*/tool)` or `mcp(*/*)`.
  `*` is the only wildcard, names are case-sensitive, and bare `mcp` is invalid. It works inside a
  name too: `mcp(github): allow` with `mcp(github/delete_*): deny` gives the server without its
  `delete_` tools, including any it adds later. Name the server in full in an `allow`.
- In an MCP name, every character except letters, digits, `_` and `-` is the same as `_`: the server
  `claude.ai Gmail` is `mcp(claude_ai_Gmail)`. Mars supplies each harness's native spelling; do not
  write `mcp__...` or `Mcp(...)` wire names.
- To refuse only some calls of an MCP tool, see [Deny an MCP call by its
  parameter](#deny-an-mcp-call-by-its-parameter).
- MCP rules grant or deny tools; they do not register servers. Package `mcp/<name>/mcp.toml`
  definitions are installed into harness config by `meridian mars sync`.

### Denied commands and your own hooks

To keep an agent off a command, deny it by the words it starts with:

```yaml
tools:
  bash: allow
  'bash(git stash *)': deny
```

The agent's `git stash list`, and `git fetch && git stash pop`, are refused, and it is told which
rule refused them. This holds when a hook of your own rewrites commands (an output shortener that
turns `git stash list` into `short git stash list`, say). Claude Code and Antigravity check their own
rules after every hook has run, so they would see only the rewritten command. Meridian therefore
checks a session's denied commands twice: in a `PreToolUse` hook of its own, against what the agent
wrote, and in the harness's rules, against what your hooks made of it. Your hooks keep working on
everything else.

- **The rules are fixed when a session starts.** After you change them or upgrade Meridian, restart a
  running session with `meridian --continue <chat id>`.
- **A Claude Code or Antigravity session you start without Meridian isn't covered** by the hook.
- **Antigravity's `ask` is checked once, after your hooks.** In an interactive session a hook that
  rewrites a command can get it past an `ask`; `deny` it if it must not run. A spawn has no one to
  ask, so there an `ask` is a denial and is checked twice.
- **It guards against mistakes, not against an agent set on getting around it.** `sh -c '...'`,
  scripts and options before the subcommand (`git -C <dir> stash`) can pass. In the other direction, a
  line of a here-document that starts with a denied command is refused too; have the agent write that
  file with its file tool.
- **If the hook can't run, every shell command is refused** with `the shell policy hook failed to run`,
  usually because Meridian was moved or removed while the session was open. Restart the session with
  `meridian --continue <chat id>`. If that command is missing or fails, repair or reinstall Meridian
  first. The exception is a hook still running after 10 seconds: the harness then goes on without it,
  and only its own rules hold.

Meridian adds nothing to Claude Code's settings for this. Antigravity takes no hook for a single
launch, so the first launch with a denied command adds the entry `\u0001meridian-tool-rules` to
`~/.gemini/config/hooks.json`; the control character in front makes it run before your hooks. It does
nothing in sessions without Meridian.

In two cases only Antigravity's own rules hold, so a hook of yours can get a denied command past them.
The launch warns, and the rule's line under `Permissions:` in `meridian agy -a NAME --dry-run` says so:

- **Meridian can't add the entry.** Most often `hooks.json` has comments or trailing commas.
  Antigravity then ignores the whole file, your own hooks included, so remove them. You get the same
  warning after turning `meridian-tool-rules` off in Antigravity's `/hooks`; turn it on again there.
- **You pass `--server`** to join Antigravity's shared server, whose hooks don't know which session's
  rules to apply. Leave it out. If you turned the shared server on in Antigravity's settings, there is
  nothing to do: Meridian starts a session with denied commands outside it. Such a session can't be
  left running with `/detach`.

### Deny an MCP call by its parameter

To let an agent use an MCP tool but not on certain values, allow the server and `deny` (or `ask`
about) the calls that have them:

```yaml
tools:
  mcp(github): allow
  "mcp(github/create_pull_request(repo:acme-private*))": deny
  "mcp(github/merge_pull_request(repo:acme*))": ask
```

The agent can open a pull request anywhere except in repositories whose name starts with
`acme-private`. Merging into an `acme` repository asks first, and a spawn, which has no one to ask,
refuses it. Name one server and one tool in full, and quote the key.

- **Only Claude Code 2.1.352 or later, started by Meridian, applies it.** An older Claude Code, Codex,
  OpenCode and Antigravity let the calls through (Pi has no MCP tools). So does Claude Code when you
  start it yourself, since the agent file in `.claude/agents/` can't hold the rule. A Meridian launch
  still starts where the rule isn't applied, so check the
  `Permissions:` section of `meridian spawn -a NAME --dry-run`: the rule is `unsupported` where
  nothing applies it, and `partial` when Meridian can't read Claude Code's version. For an agent
  that also runs on an older Claude Code or on OpenCode, deny the whole tool instead:
  `mcp(github/create_pull_request): deny`. Codex applies no MCP rule.
- **A call that leaves the parameter out isn't matched.** If the tool then falls back to a default
  repository, the deny doesn't stop it. For a hard limit, deny the whole tool.
- **Check the parameter's name against the tool's inputs** (`/mcp` in Claude Code lists them). A
  misspelled one never matches, and nothing reports it.
- **It guards against mistakes, not against an agent set on getting around it.** Another tool, or
  `bash` with `gh`, can reach the same repository.

A package with such a rule sets `requires-mars = ">=0.56.13"`. How values are compared (case, lists,
numbers) is in Mars's [Deny an MCP call by its
parameter](https://github.com/haowjy/mars-agents/blob/main/docs/config/agent-profiles.md#deny-an-mcp-call-by-its-parameter).

### Project-wide tool rules

`[settings.tools]` in `mars.toml`, `mars.local.toml` or the user config adds `deny`, `ask` or
`allow` rules for every agent in the project and for a launch with no agent. `'*'` fails the
load.

```toml
[settings.tools]
"bash(pkill -f *)" = "deny"
```

- **They restrict and never widen.** A project-wide rule goes through the same strictest-wins
  precedence as the agent's own. A project-wide `allow` never gives an agent a tool its `'*'` rule
  closes, and a project-wide `ask` on an allowlist agent asks only where the agent allows.
- **A covered rule stays listed.** An agent allow or ask that a stricter rule covers is kept in
  the rules with a note naming that rule, and has no effect. `meridian spawn --dry-run` shows it
  in the `Permissions:` block.
- **The permission report names project rules** as `project: tools <key> = deny`.
- **Exempting one agent.** An entry in `[agents.<name>.tools]` with the same key replaces the
  project-wide rule for that agent, and `allow` also pre-approves the call:

  | `[settings.tools]` | `[agents.prober.tools]` | `prober` |
  |---|---|---|
  | `"bash(pkill -f *)" = "deny"` | `"bash(pkill -f *)" = "allow"` | may run it, with no prompt |
  | `bash = "deny"` | `bash = "allow"` | has Bash; project-wide scoped Bash denies still hold |

  Only the exact key is replaced: `bash = "allow"` does not lift `"bash(pkill -f *)" = "deny"`.
- **Package rules.** A package's `[package.tools]` in its `mars.toml` acts as if each entry were
  in the `tools:` map of every agent the package ships; the agent's own key wins. Values are
  `allow`, `deny` or `ask`. Set `requires-mars = ">=0.30.0"` in `[package]`, since an older Mars ignores it with
  a warning.
- **Claude.** A project-wide plain deny is enforced as `--disallowedTools <Tool>`, so the tool is
  never available. Under `approval: default` or `confirm` the dry run marks the rule `partial`,
  as for a profile's `bash: deny`. Under `approval: never` the tool is removed, so the spawn's own
  `meridian spawn done` grant is blocked and the report says so.
- **Continued and forked sessions.** `--continue` and `--fork` need a working Mars and pick up the
  project-wide rules in force now: a deny added after the session started holds, one you removed
  is gone, and an allow it covered works again. Your `[agents.<name>.tools]` exemptions still
  apply. The agent's own rules stay as the session started. When the agent no longer resolves, a
  continue prints a warning and applies the project-wide rules alone, and a fork fails. A Mars
  before 0.30.0 does not accept `--agent-tool-rules`, so a continue or fork stops and names the
  Mars it needs.
- **Older Mars.** A Mars before 0.29.0 ignores `[settings.tools]` and the overlay tool keys
  without a word; only `mars validate` checks `min_mars_version`.

### Your own settings stay in force

Meridian does not strip a harness's own configuration to make a profile stricter. Claude reads
your user, project and local settings files as it always does, so their `permissions.allow`
entries run even under an allowlist; `--dry-run` lists them on a `[partial] source:` line. Claude
user network settings and Codex user or ancestor-project proxy-domain allows can also widen
access beyond Meridian's projection; dry runs and launches name those files in warnings, and the
permission report and child-spawn guardrail still compare only Meridian's projected policy. Under
OpenCode, a headless spawn with `approval: default` and no rule naming an OpenCode tool gets an
allow-all fallback; once the profile names a tool, OpenCode's defaults and your config decide the
rest.

### `ask` and headless spawns

A primary can put a human in the loop: Claude, OpenCode and Pi present a native prompt for a
mapped `ask` rule. Codex cannot ask: its hook refuses an `ask` of shell commands and its web and
image switches turn off.

A spawn has no human to answer, so a supported `ask` is refused immediately and never routed to
the parent agent. Claude disables permission prompts, OpenCode lowers the rule to native `deny`,
and Pi's extension blocks it with Meridian's headless reason. Refusals the harness reports are
recorded in `permission_requests.jsonl` and shown by `meridian spawn show`. OpenCode supplies its
own denial text, and a tool removed from its catalog produces no attempted-call event to journal.
Runtime approval requests caused by Codex or OpenCode's approval mode are also refused and
journaled in spawns. In a managed Codex primary they are recorded and remain pending for a
controller; the Codex TUI itself cannot answer them.

## Platform rules

Meridian adds launch rules independently of the profile so delegation stays observable. The
dry-run report marks them `platform`.

- Native sub-agent tools (`agent`) are denied on every launch unless the project's Mars config
  makes native agent copies the delegation mechanism for that harness. No profile rule opts out.
- Spawns also deny task-list tools (`task`) unless the profile has an explicit unscoped
  `task: allow` or `task: ask`. A `'*': allow` does not count.
- A platform deny overrides the profile's rules for its capability, scoped allows such as
  `agent(coder): allow` included.
- Claude and Codex built-in agents are denied unless the matching
  `[harness.<id>] allow_builtin_agents = true` applies.

Meridian also adds the permissions its control plane needs; profile authors do not declare them.

- **State roots.** A sandboxed launch can reach its task checkout, the active work and KB roots,
  the project's runtime state and the bounded temporary directory used for control sockets. The
  launcher pre-creates the project's lifetime lock, which child commands open read-only; the
  shared `.locks` directory is not writable from the sandbox. Codex's `read-only` sandbox can only
  read the projected roots. Claude `read-only` and every `workspace-write` launch can write
  Meridian runtime state, so `meridian message` and `cancel` do not claim a separate delegation
  boundary.
- **Meridian commands.** In Claude Code, use the `mcp__meridian__meridian` tool for
  spawn creation and cancellation, sending messages, changing work items and notifying.
  Use Bash for reads and for `spawn wait`, `spawn done` and `spawn rearm`. In Codex and agy, use the
  Meridian MCP tool (`mcp__meridian__meridian` in Codex, `mcp_meridian_meridian` in agy) for
  all supported Meridian commands because their shell sandboxes can block Meridian's state
  access. For example, to wait for p123 in Codex, call the tool
  with `{"args":["spawn","wait","p123"]}`. Pass `--bg` on a spawn launch so it detaches even
  when the project disables automatic detachment. In Pi and OpenCode, use the shell.
- **Harness user settings.** Claude gets `permissions.allow` entries for the MCP tool
  and the Bash commands above, in `settings.json` under `$CLAUDE_CONFIG_DIR` or
  `~/.claude`. OpenCode V2 still gets `permissions` entries in its user config, except
  where the person's list already has a rule for that exact resource. The edit preserves
  other entries, comments and order; an unparseable file is left alone and the launch
  warns. A launch carries its own grants and never depends on that file. To register the
  tool for plain `claude` or `codex`, follow the one-time instructions in
  `meridian doctor`.
- **Commands outside the sandbox.** The MCP tool runs outside shell confinement with
  host filesystem and network access. It accepts help, read and completion commands
  and a fixed list of Meridian mutations. Where one command has a read form and a form
  that changes something, the tool takes only the read: `session index status` (or bare
  `session index`) but not `session index rebuild`, `session browse --plain` but not the picker, `mars agents list`
  and `mars agents show` but not `mars agents set`, and `doctor` without `--prune`,
  `--kill-orphans` or `--global`. `meridian spawn --dry-run` lists every form it admits
  under "Meridian MCP admission". Shell denies on a command do not control
  a call to the MCP tool. Meridian still checks spawn capability and the child policy
  floor, and accepts completion signals only from the spawn or an ancestor in the same
  project.
- **Spawn capability.** An explicit `capabilities.spawn` overrides the default. Otherwise,
  a launch can spawn if its effective [mode](#mode) is primary or its `subagents` list, after
  your [overlays](#overlays-agentsname), is non-empty. The list does not restrict which agent the caller selects. Spawning
  includes `--continue` and `--fork`. Sessions that cannot spawn can still
  preview a launch (`meridian spawn --dry-run`), send messages, list/read/offer inbox
  messages, cancel themselves or their descendants, and prepare a work path. Taking or releasing an inbox
  claim still requires a primary or a session that can spawn.
- **Child-spawn guardrail.** A spawn from a `read-only` or `workspace-write` caller is refused if
  the child's resolved sandbox is weaker, or its projected network is not contained by the
  caller's. A fresh child inherits sandbox and network settings it leaves unset. An offline
  child is contained by every caller; otherwise child allows must stay within
  caller allows and child denies must preserve caller denies. A Codex spawn with `sandbox` unset
  counts as `read-only` and offline for its children. OpenCode and Pi enforce neither sandbox nor
  network, and `agy` sandboxes shell commands only, so all three count as
  `danger-full-access` and online; a child that a sandboxed caller is
  refused because of its harness gets a refusal naming it, and `--harness claude` or
  `--harness codex` (or a model that routes there) keeps such a child. Harness-native passthrough
  arguments after `--` are refused because they can override the resolved sandbox. A network
  refusal suggests `--network deny`, a different profile, or narrowing allowed hosts and
  preserving the caller's denied hosts. The floor guards against CLI escalation; it does not confine an agent that
  writes files, so treat the files a sandboxed agent can change (project hooks, `.venv`, shell
  startup files) as trusted input.
- **A spawn from sandboxed Bash.** If the Bash process lives in a different sandbox from
  the launcher's, `meridian spawn` refuses and points to the MCP tool instead of starting
  a child that dies with the shell.

The mechanics of the command list, spawn-capability records and guardrail
are in `src/meridian/lib/launch/.context/permissions-platform.md`.

## Overlays: `[agents.NAME]`

An overlay changes an agent's runtime policy for one project or for you, without editing the
installed profile. It lives in Mars config, lowest layer first: `~/.mars/config.toml` (every
project), `mars.toml` (this project, committed), `mars.local.toml` (this project, your machine).
`[agents]` in `meridian.toml` or `meridian.local.toml` is ignored with an unknown-key
warning. Move it to `mars.toml`.

```toml
[settings]
min_mars_version = "0.42.0"

[agents.tech-lead]
model = "sonnet"
effort = "medium"
approval = "auto"

[[agents.tech-lead.model-policies]]
match = { model-glob = "gpt*" }
override = { effort = "medium", sandbox = "workspace-write" }
```

**Supported fields.** `model`, `models`, `cross-family` (requires Mars `>= 0.46.0`), `harness`, `effort`, `approval` (`default`, `confirm`,
`auto`, `never`), `sandbox` (`default`, `read-only`, `workspace-write`, `danger-full-access`),
`network` (`allow`, `deny`, `allowlist`), `tools`, `skills` (`[agents.<name>.skills]` with `load` / `available`, `"..."` inheritance, and `{ skill = "x", drop = true }` drops; requires Mars `>= 0.55.9`), `subagents` (the same list form, with `{ subagent = "x", drop = true }`; requires Mars `>= 0.55.12`), and `append_instructions` (`append-instructions`, requires Mars `>= 0.52.0`). Mars checks these when it loads
`mars.toml`, so a bad value (for example `approval = "yolo"`) fails every `meridian mars` command
and launch (an unknown `cross-family` category instead warns and is ignored). Compaction is not an overlay field: set `autocompact` and `autocompact_pct` on
`[models.<alias>]`. A `model-policies` override sets only `effort`, `sandbox`, `approval`,
`network` and `append_instructions`. `timeout` is not supported; it resolves through CLI, environment, profile and
Meridian config.

**Package agent overlays.** A package can extend a dependency's agent with `[package.agents.<name>]` (`append-instructions` and `[package.agents.<name>.skills]`; requires Mars `>= 0.55.9`) in its own `mars.toml`. Package overlays apply below `~/.mars/config.toml`, so user, project, and local `[agents.<name>]` overlays always have the last word. They can't set `subagents`: whether an agent may start others is your choice ([Change an agent's skills](../agents.md#change-an-agents-skills)).

**Tool rules.** A `[agents.<name>.tools]` table merges into the profile's tool policy. The form
is a map of tool key to `allow`, `deny` or `ask`; an entry replaces the same key in the profile,
in `[settings.tools]` and in the package's `[package.tools]`, for that agent only. Rules with
different keys follow strictest-wins:

```toml
[agents.coder.tools]
"bash(git push *)" = "ask"
"bash(pkill -f *)" = "allow"   # exempts coder from a project-wide deny of this key
```

The `allowed` and `disallowed` lists still work but are deprecated: write the map form. The lists
add rules to the profile's; `{ replace = [...] }` clears the profile's lower rules of that
action, never a project-wide rule or a map entry. A table may mix map entries and lists. Two
spellings of one key in one table (`Bash` beside `bash`) fail the load, and so does a
string-valued key that is not a tool name. The merged rules reach both native agent files and the
launch bundle, so Meridian launches with them. A list-valued `tools` key under `[agents.<name>]`
is a parse error.

**Model-policy rules in an overlay** use the same `match`, `override` and fallback semantics as
profile [`model-policies`](#model-policies), and are prepended before the profile's rules to form
one ordered list. The first match wins; a duplicate match is valid and the earlier rule wins.

**Three states.** `model-policies` absent in the overlay inherits the profile's. An empty array
prepends nothing, so only the profile's rules apply. A non-empty array prepends its rules before
the profile's (rules are not merged by match key).

### Precedence

Per field, strongest first:

1. CLI flags (`-m`, `--effort`, ...)
2. Environment variables (`MERIDIAN_MODEL`, `MERIDIAN_EFFORT`, ...)
3. Overlay scalar fields (`[agents.<name>]` `effort`, `approval`, `sandbox`, `network`)
4. The matched model-policy rule (overlay and profile rules combined, first match wins)
5. Profile defaults
6. Config-level defaults
7. Alias defaults

Effort follows this order inside Mars, not in Meridian: Meridian sends `--effort` and
`MERIDIAN_EFFORT` as `--effort`, and `primary.effort` from `meridian.toml` as `--config-effort`,
which sits above the alias's `default_effort`. Mars then moves the result to a level the model and
harness take. Meridian prints the move only when the level came from `--effort` or
`MERIDIAN_EFFORT`. Between files, `config.toml < mars.toml < mars.local.toml < CLI`.

### Observability

- `meridian spawn --dry-run` reflects overlay-aware routing and shows where each value came from.
- `meridian spawn subagents NAME` shows the merged `models` list.
- `meridian mars agents show NAME` shows the agent's merged metadata.
- `meridian mars export --json` shows the compiled package and materialization plan.
- `meridian mars models aliases --json` shows static aliases; `meridian mars models catalog
  --json` shows raw model metadata; `meridian mars models list` is a curated human view, and
  `resolve ALIAS` resolves one alias.

## Example profiles

Each profile below was built into a package (`schema = 1` and `requires-mars = ">=0.42.0"` in
the package's `mars.toml` `[package]` table, not in a profile; `uses-providers = ["meridian"]`) and passed `meridian mars check`.

```markdown
---
name: coder
description: Implementation tasks for backend, frontend, CLI and infrastructure.
mode: subagent
models:
  - {model: codex, effort: medium}
  - {model: sonnet, effort: high}
  - {model: opus, no-fallback: true, effort: high, when: "Hard design calls"}
model-policies:
  - match: {model-glob: "anthropic/*"}
    override: {sandbox: workspace-write}
skills:
  load: [work__meridian]
  available: [sessions__meridian]
tools:
  bash: allow
  'bash(git push *)': ask
---

You implement features. Keep changes small and run the tests before you report.
```

```markdown
---
name: reviewer
description: Reviews changes for correctness and regressions; reports findings, edits nothing.
models: [sonnet, haiku]
tools:
  edit: deny
  write: deny
sandbox: read-only
network: allowlist
network-allow: [github.com, "*.github.com"]
approval: never
---

Read-only review agent.
```

```markdown
---
name: product-manager
description: Dev workflow entry point. Owns intent capture, scope sizing and plan review.
mode: primary
models:
  - opus
subagents: [coder, reviewer]
---

You are the dev workflow entry point. Capture requirements, size scope and review plans.
```
