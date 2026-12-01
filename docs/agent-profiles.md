# Agent Profiles

Agent profiles are markdown files that tell Meridian how to launch and configure a specific agent: which model to use, which harness to run it on, which skills it loads, and what policies to apply when the selected model changes.

## Location

Meridian reads agent profiles from `.mars/agents/*.md`. This directory is
compiled by `meridian mars sync` from Mars packages — do not edit it directly.
Change source packages or use Mars config overlays instead.

```
.mars/
  agents/
    coder.md
    reviewer.md
    ...
```

To list installed profiles:

```bash
meridian mars list        # installed agents and skills
meridian mars list --json # machine-readable
```

Mars looks a name up in the project's `.mars/agents/` (which a sync fills from the project's
packages and your user-level ones), or outside a project in the Mars user level's store, then
among the profiles built into Meridian, which Meridian hands it on every lookup. A user-level
agent is installed with `meridian mars --user add <source>`. A package or project agent with a built-in profile's
name replaces it. A name collision Mars renamed (`inbox-router__a`, `inbox-router__b`)
fails with the error that lists the renamed names instead of falling back to the built-in.
The one built-in profile today is `inbox-router`, which the
[meridian-comms](https://github.com/haowjy/meridian-comms) router starts to decide where
an inbox message goes. It cannot spawn and is not offered to other agents
(`model-invocable: false`): `meridian spawn subagents --all` lists it with scope
`provided`, and `meridian mars list` doesn't show it. Its model, harness and effort are set in
[`[inbox.router]`](configuration.md#the-inbox-router).

## Format

Each profile is a markdown file with YAML frontmatter:

```markdown
---
name: reviewer
description: >
  Reviews changes for correctness, regressions, and design alignment.
model: claude-sonnet
mode: subagent
skills:
  - meridian-spawn
---

Read-only review agent. Reports findings with severity, does not edit.
```

The frontmatter controls Meridian's routing and policy behavior. The markdown body is the agent's system prompt — it replaces Claude's default system prompt when passed via `--agent`. On `agy` the body reaches the session as a system message the plugin's hook injects, after agy's own system prompt, with a line naming the profile's skills ([Antigravity](antigravity.md#the-profile-without---agent)).

## Frontmatter Fields

| Field | Type | Default | Purpose |
|---|---|---|---|
| `name` | str | filename stem | Profile identifier used with `-a NAME` |
| `description` | str | `""` | One-line description shown in `mars list` |
| `model` | str | — | Default model alias or ID (e.g. `claude-sonnet`, `gpt-5.3-codex`) |
| `harness` | str | — | Force a specific harness: `claude`, `codex`, `opencode`, or `pi` |
| `mode` | str | `subagent` | `primary` or `subagent` — marks leads in `meridian spawn subagents` and decides which lead-only Meridian guidance the prompt carries; see [`mode`](#mode) |
| `model-invocable` | bool | `true` | `false` hides the agent from `meridian spawn subagents` unless `--all` is given; explicit `-a NAME` invocation still works. Skills have their own `model-invocable`; see [Skills](#skills-and-skill-variants) |
| `skills` | list[str] or `{load, available}` | `[]` | Skills the agent loads into its system prompt; the mapping form also lists skills it may load itself. See [Skills](#skills-and-skill-variants) |
| `tools` | map | — | Per-tool rules: `bash: allow`, `edit: deny`, or `web: ask`. A map containing `'*': deny` is an allowlist. A scoped key such as `bash(rg *)` limits a rule to matching calls. MCP rules use `mcp(server)` or `mcp(server/tool)`. What each harness enforces: [Permissions by harness](#permissions-by-harness) |
| `sandbox` | str | — | `default`, `read-only`, `workspace-write`, or `danger-full-access`. Harness support differs: [Permissions by harness](#permissions-by-harness) |
| `network` | str | sandbox-derived | Whether shell commands may open connections: `allow`, `deny`, or `allowlist`. `network-allow` and `network-deny` hold exact hosts, IPs, or wildcard hosts. Unset denies under `read-only`/`workspace-write`, allows under `danger-full-access`, and leaves an unset/default sandbox harness-native. Built-in web tools remain under `tools: web`. See [Permissions by harness](#permissions-by-harness) |
| `network-allow` | list[str] | `[]` | Hosts permitted by `network: allowlist`. Plain lists add across policy layers; see the [merge rules](#permissions-by-harness) |
| `network-deny` | list[str] | `[]` | Hosts denied under `allow` or `allowlist`. Plain lists add and denies win; see the [merge rules](#permissions-by-harness) |
| `effort` | str | — | Effort level: `auto` (send none), `none` (reasoning off), `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`. Mars moves it to a level the model and harness take. What each harness does with it: [Effort by harness](#effort-by-harness) |
| `approval` | str | — | When the harness stops to ask: `default`, `confirm`, `auto`, or `never`. Write `never`: schema v1 rejects `yolo` in a `mars.toml` overlay or an installed profile (`meridian mars migrate` rewrites authored profiles). Meridian's `--approval yolo`, `--yolo` and `MERIDIAN_APPROVAL=yolo` still mean `never`. See [Permissions by harness](#permissions-by-harness) |
| `harness-overrides` | map | `{}` | Config for the resolved harness, plus Meridian's own `meridian-cli` namespace; see [Harness-native passthrough](#harness-native-passthrough) and [Meridian settings](#meridian-settings) |
| `model-policies` | list | `[]` | Per-model override rules (see below) |

## `mode`

Marks a lead. `meridian spawn subagents` tags primary-mode agents `(primary)`; see
[Which agents a caller sees](#which-agents-a-caller-sees). A root launch (the session you
steer) receives the lead-only bundled skill triggers whatever its profile's mode, and so
does a primary-mode profile launched as a spawn; see
[Skills](#skills-and-skill-variants).

```yaml
mode: primary    # top-level orchestrators, primary sessions
mode: subagent   # spawned workers (default)
```

On Claude, a primary-mode spawn gets no five-minute TTL override from Meridian; its
cache lifetime comes from the session's environment or Claude's own default. The
rationale is that these roles can wait on children longer than the spawn default.
See [Claude prompt caching](harness-integration.md#claude-prompt-caching) for the
settings and their precedence.

## `model-policies`

Per-model override rules applied when the resolved model matches a selector. Use this when one profile should behave differently depending on which model runs it — for example, setting higher effort for a weaker model, or a read-only sandbox for an unfamiliar one.

```yaml
model-policies:
  - match:
      model: anthropic/claude-sonnet-4-5
    override:
      effort: high

  - match:
      alias: gpt5

  - match:
      model-glob: "openai/*"
    override:
      sandbox: read-only
```

### Match selectors

| Selector | Matches on | Example |
|---|---|---|
| `model` | Exact canonical model ID | `model: anthropic/claude-sonnet-4-5` |
| `alias` | Exact alias token used to select the model | `alias: sonnet` |
| `model-glob` | Glob pattern against canonical model ID | `model-glob: "openai/*"` |

Matching is first-match-wins by list order. No specificity ranking or ambiguity errors are applied. If multiple rules could match, the earliest rule wins.

### Override keys

Omit `override` or set `override: {}` when the rule only declares fallback order.

An `override:` sets only these keys:

`sandbox`, `network`, `approval`, `effort`

Mars fails to load a `mars.toml` rule with any other key, and `meridian mars migrate`
deletes `harness`, `autocompact` and `autocompact_pct` from authored profile rules.
Set compaction on the model alias ([Compaction](#compaction-by-harness)) and `harness`
on the profile or the alias.

`harness-overrides.meridian-cli.resident-rearm-budget` is a profile-level default, not a
model-policy override. The Mars launch-bundle schema does not currently expose a
per-model resident rearm budget.

Spawn timeout is not an agent-profile field. Set the runtime ceiling in minutes
with `--timeout`, `MERIDIAN_TIMEOUT`, or Meridian's `primary.timeout` config.

### Precedence

Model-policy overrides sit between explicit user flags and the profile's generic defaults:

```
CLI flag / ENV var  >  Mars agent overlay  >  model-policies match  >  profile defaults  >  Meridian config  >  alias defaults
```

Agent overlays (`[agents.<name>]` in Mars config such as `mars.toml`) prepend
their `model-policies` rules before profile rules to form one effective ordered
list. Legacy `[agents]` sections in `meridian.toml` / `meridian.local.toml` are
unsupported. See [configuration.md — Mars-Owned Routing and Agent Runtime](configuration/mars.md#model-policy-rules).

## Implicit Fallback Ordering in `model-policies`

Harness-availability fallback candidates are derived directly from
`model-policies` list order:

- rules with `match.alias` or `match.model` are fallback candidates, in the
  order they appear
- rules with `match.model-glob` are override-only (never fallback candidates)
- `no-fallback: true` opts a rule out of fallback candidacy

```yaml
model: claude-sonnet
model-policies:
  - match: { alias: gpt5 }
    override: { effort: medium }
  - match: { alias: codex }
    override: { effort: medium }
  - match: { model: openai/gpt-5.3-codex }
    no-fallback: true
    override: { effort: high }
```

Fallback only activates when:

- the head candidate's harness is unavailable, **and**
- the user did not explicitly set a model with `-m` / `MERIDIAN_MODEL`

Profile `fallback-order` and `fanout` are gone in schema v1: sync drops them
from pre-v1 content, and a `schema = 1` package fails on them. Order
`model-policies` rules directly and add `no-fallback: true` for rules that
should never be considered for fallback; name fan-out agents in
[`[settings.meridian.fanout]`](configuration/mars.md#fan-out-agent-routing). See
[upgrading](upgrading.md#if-you-write-profiles-or-skills).

## Compaction by harness

A profile has no compaction field. Mars takes `autocompact` (an absolute token value) and
`autocompact_pct` (a percentage) from the model alias, in `[models.<alias>]`; the primary
session also reads `primary.autocompact` and `primary.autocompact_pct` from
[`meridian.toml`](configuration.md), and `--autocompact` / `--autocompact-pct` override both.
The two are separate controls, not alternate spellings of the same number. An alias that
sets its own value wins over `primary.autocompact`. What each harness does with them:

| Harness | `autocompact` | `autocompact_pct` |
|---|---|---|
| **Claude** | `--autocompact <tokens>` for values from 100000 through 1000000 | `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE=<percent>` |
| **Codex** | `-c model_auto_compact_token_limit=<tokens>` | `-c model_post_turn_compact_threshold_percent=<percent>` |
| **OpenCode**, **Pi** | Not applied | Not applied |

Claude applies the percentage to its autocompact window, so both fields can be
set together. A Claude token value outside its native 100000–1000000 range is
not passed to the CLI. `--dry-run` reports every applied value and every
unsupported value or harness.

## Effort by harness

`effort` comes from `--effort`, `MERIDIAN_EFFORT`, the profile or an overlay, a matching
`model-policies` rule, `primary.effort` in `meridian.toml`, or the model alias's
`default_effort`; the [precedence](configuration/mars.md) decides which. Meridian sends the
value to Mars and launches what Mars returns. The levels run `none < minimal < low < medium <
high < xhigh < max`; `none` means reasoning off, and `auto` sends no effort and overrides the
lower layers.

Mars reads each model's levels from models.dev and the harness's own list. A level that is not
on both moves to the nearest one that is, a tie goes up, and a move never lands on `none`
unless `none` was asked. `meridian spawn --dry-run` and the launch print a warning when the level came from
`--effort` or `MERIDIAN_EFFORT`, for example ``effort `max` → `high`: `o3` takes low, medium,
high``. A level from an agent profile, a model alias's `default_effort`, `primary.effort` or a
stored spawn moves without a warning; the resolved level shows in the dry-run command and
`--json`. A model that does not reason
gets no effort. What each harness does with the level Mars returns:

| Harness | `none` | `minimal` through `max` |
|---|---|---|
| **Claude** | Claude Code cannot turn thinking off, so Mars moves `none` to `low` | `--effort <level>` |
| **Codex** | `-c model_reasoning_effort="none"` on a model that takes it | `-c model_reasoning_effort="<level>"` |
| **Pi** | `--thinking off` | `--thinking <level>` |
| **OpenCode** | Not applied | Not applied, except the legacy V1 `run` fallback, which gets `--variant <level>` |

## Harness-native passthrough

Mars selects `harness-overrides.<resolved-harness>` and passes the block to Meridian
without interpreting it. The selected block is applied as written and can change anything
in Codex's config, including providers and MCP server commands. Installing a package that
carries harness overrides is therefore installing code you trust. Blocks in already-installed
packages that older Meridian builds left inert now take effect. Codex flattens nested mappings
to dotted config keys and emits TOML-compatible scalar, array, and inline-table values as
`-c` overrides. Network access is not one of them: a profile that sets
`sandbox_workspace_write.network_access` fails to launch; use the profile's `network` field.

Meridian-owned Codex settings win: native entries that collide with its model, effort,
sandbox, approval, network, writable-root, tool-switch, agent, feature, or notification config are
skipped. Meridian does not synthesize Codex MCP config,
so `mcp_servers.*` entries pass through like other native config. A key segment containing
`.`, `=`, whitespace, or quotes cannot be addressed by Codex's `-c` syntax and is reported
as unsupported and ignored. `--dry-run` shows each applied or skipped key, for example
`[native] native_config: some_key = true -> -c some_key=true`.
Claude and Pi do not apply native config; their report lists the key
names as `[unsupported] native_config: ... -> not applied for <Harness>`. OpenCode applies
only `permission`: its denies and asks join the profile's tool rules and the strictest match
wins; its allows are ignored, and an `ask` or `deny` under `*` raises every rule.

The selected harness block is the config tree. A key named `native-config` inside it is a
literal root key and is flattened like any other key; Meridian does not unwrap it.

## Meridian settings

`harness-overrides.meridian-cli` is not a harness. Mars keeps the block in
`.mars/agents/<name>.md`, never lowers it into a harness file, and never selects it
for a launch; Meridian reads it from the installed profile.

| Key | Type | Default | Purpose |
|---|---|---|---|
| `resident-rearm-budget` | int | — | Maximum `spawn rearm` grants; omitted means unlimited |
| `capabilities` | map | — | Meridian runtime capabilities. `spawn: false` withholds spawning even when `subagents:` is non-empty |

```yaml
harness-overrides:
  meridian-cli:
    resident-rearm-budget: 3
    capabilities:
      spawn: false
```

Meridian reads only this location. Mars 0.22.0 moves old top-level
`resident-rearm-budget` and `meridian-capabilities` keys into it in the installed copy of a
pre-v1 profile and rejects them in a `schema = 1` package; `meridian mars migrate` rewrites the
source. See [the upgrade notes](upgrading.md#mars-0234).

## Skills and Skill Variants

Meridian's own operating guidance ships with the binary. A launch reads it in place:
Mars finds a bundled skill by name in the binary's bundle directory when no installed
skill has that name, as it does for built-in agents. Every
launch receives a compact `# Meridian
skills` trigger list generated from the binary's bundled descriptions, except for
a skill Mars loaded with non-blank content into the prompt. The agent reads a
trigger only when needed with
`meridian skills NAME [RESOURCE-PATH]`, which prints a skill under the same header a
loaded skill gets, naming its installed folder; `meridian skills list` shows the same
catalog, with structured entries under `--json`. These binary-owned skills may name
the concrete Meridian commands and flags they explain. Bundled skill frontmatter may
set `metadata.mode: primary`; its trigger then appears in a root launch whatever its profile's mode, and in a spawn
only when the agent profile declares `mode: primary`. Handoff, notification,
messaging, work-item, privilege-escalation, and prompt-authoring guidance use this
lead-only gate, while session mining and Markdown validation remain visible to every
profile. Bundled skills are named
`escalation__meridian`, `handoff__meridian`, `md-validation__meridian`,
`messaging__meridian`, `notify__meridian`, `prompt-authoring__meridian`,
`sessions__meridian`, and `work__meridian`.
`prompt-authoring__meridian` covers writing agent profiles and skills in `.mars-src/`
without a prompt package. The
`name__meridian` suffix follows Mars's `name__source` collision spelling and stays
stable across profiles instead of appearing only when a package skill collides.
Bundled skills version with the CLI. Where Mars has provided them, a profile that
needs one on every turn may put its suffixed name in `skills.load` (or receive it
through `--skills`); its full body then follows the same loaded-skill path described
below and its trigger is omitted. With a Mars older than 0.20 the name is a missing
skill.
They do not belong in `skills.available`, because Mars deliberately does not project
provided skills into harness-native skill directories.

Package skills continue to use the harness-native loading path described below.

`skills:` takes a flat list or a mapping:

```yaml
skills:
  - meridian-spawn
  - shared-workspace
```

```yaml
skills:
  load: [meridian-spawn, shared-workspace]
  available: [diagnose, probe]
```

A flat list means every skill is loaded. A name in both `load` and `available`
counts as loaded.

`shared-workspace` guidance should set the work item's source-edit
directory with `meridian work start ... --task-dir <path>` or
`meridian work task-dir <path>` (for example, pointing at a `git worktree add`
directory).

| How the agent gets the skill | What reaches the agent |
|---|---|
| `load` (or the flat list) | The skill's full text, in the system prompt after the profile body, when the conversation starts. An exact `--continue` recomposes the prompt from the launch snapshot, so profile and skill edits take effect on the next fresh launch, not mid-conversation. |
| `--skills NAME` on `meridian spawn` or `meridian start` | Same as `load`, for that launch |
| `available` | The skill's name under `# Available Skills`, grouped by [`metadata.type`](https://github.com/meridian-flow/mars-agents/blob/main/docs/config/skill-compilation.md#metadata). The agent loads it itself through the harness's own skill mechanism, such as Claude Code's Skill tool |

**Loaded skills ignore the skill's `model-invocable`.** A skill's own
`model-invocable: false` only keeps it out of the harness's skill list, the list
a model browses to find skills by itself. A loaded skill still arrives in full.
So `model-invocable: false` plus `load` gives one agent a skill that no other
agent sees or loads on its own. The reverse pairing doesn't work: an `available`
skill with `model-invocable: false` is named in the listing, but the harness
won't load it.

An exact `--continue` recomposes the system prompt from the launch snapshot, so it
sends the same profile, skills, and capability guidance the conversation started
with; edits apply on the next fresh launch, not mid-conversation. `--fork` keeps that
identity too, except the experimental skill delivery mode, which every fork takes
from the current setting; `--fork-fresh` is the branching form that picks up edits.
Claude is stricter still: its default `--system-prompt-snapshot on` keeps the prompt
it recorded until the conversation compacts, even if Meridian passes different text.

Each loaded skill is headed `# Skill: /<name>` with a line saying its text is
already loaded and where its resource files are. An agent body can name a loaded
skill (`/solo-dev`) even though the skill won't appear in the harness's skill
list.

That is the default (`experimental.skill_delivery = "inline"`). The experimental
`named` mode instead delivers the same type groups and headers with one line per
skill naming `/name` and the path to its `SKILL.md`. See
[experimental skill delivery](configuration.md#experimental-skill-delivery).

**Package bundle interface.** Package skill content comes from the Mars
launch-bundle JSON, not from Meridian reading `.mars/skills/` on disk. Mars owns
the `.mars/` directory schema, skill variant selection, and compilation:

```
Mars launch-bundle → skills.loaded[{name, skill_type, source_path, body}]
                   → skills.available[{name, skill_type, source_path}]
                   → skills.missing[name]
```

Meridian receives already-resolved content and:
- Renders type-group headers (`## Principle`, `## Guardrail`, etc.) for loaded skills
- Lists available skills by name, grouped by `metadata.type`, with a load nudge
- Unknown skill names produce a warning, not a failed launch

**Variant selection** happens inside Mars. If a skill has
`variants/<harness>/SKILL.md`, its body replaces the base body for that harness;
the base frontmatter still supplies metadata. Model-level
variants (`variants/<harness>/<model>/`) are not supported.

See [mars docs: skill-compilation.md](https://github.com/meridian-flow/mars-agents/blob/main/docs/config/skill-compilation.md) for the skill authoring format.

## Which agents a caller sees

A spawn-capable agent (one with a non-empty `subagents:` list and no
`harness-overrides.meridian-cli.capabilities.spawn: false`) is told to run
`meridian spawn subagents` before delegating. The command reads the installed agents
live, so a long session sees agents added after it started. By default it lists the
agents in the caller's `subagents:` list, one line each with its description:

```
- coder [sonnet · claude · medium]: Implementation tasks
- design-lead [fable · claude · medium] (primary): Heavy design with research
- reviewer [opus · claude · medium]: Adversarial review
- mockup-dev [opus · claude · high] (native copy available): Throwaway HTML mockups
Models an agent can run on, and when to change: meridian spawn subagents NAME
A primary gets its own session (meridian skills handoff__meridian); spawn one only when nobody will steer it. Use a native copy only for a short task you can lose.
```

The bracket is what a spawn started now would run on: model alias, harness and effort, with
`[spawn] deny_headless_harnesses` and harnesses Meridian never launches ruled out (a primary
is shown without them: `meridian -a` applies none). `neon → terra` means the default `neon`
couldn't run and `terra` replaces it; `can't run` means nothing can.
`meridian spawn subagents NAME` shows one agent in full: what it runs on and which file decided
it, then each other model on its list (backup or on request, with when to use it, or why it
can't run) and how to brief the selected model.

`meridian spawn` is the default route for every agent. Markers: `primary` for a lead, which
gets its own session or a spawn and never the harness's agent tool; `native copy available`
for a subagent installed into the session's harness, which its own agent tool may run for a
short task you can lose with the session. A `[settings.meridian.fanout]` agent has no
native copy. A footer line states the rule when the list has either marker.
Profiles with `model-invocable: false` are left out of the default list.

The `subagents:` list is advisory: `meridian spawn -a NAME` launches any installed agent.
`meridian spawn subagents --all` lists every installed agent, including
`model-invocable: false` ones, and marks those outside the caller's list. Called with no
agent session, the command lists nothing by default and points at `--all`.

`meridian mars list` is a separate catalog of installed agents, skills, and bootstrap
docs, showing names and descriptions (`--json` for structured output).

`meridian spawn subagents NAME` shows the agent's whole list of models, each with its
role and its `when` note. To change the list for your machine or project without editing
the profile, see [Choosing the models an agent runs on](configuration/mars.md#choosing-the-models-an-agent-runs-on).

## Harness Availability Fallback

When a spawn is launched with an agent profile and the current head candidate's harness is unavailable — whether that is the profile's base model or a harness rerouted by a matched `model-policies` rule — Meridian walks the candidate chain and selects the next available alternative without failing:

1. Compile the base launch candidate from normal precedence (profile/config/user inputs).
2. Apply the active `model-policies` list to that base candidate. When a rule matches, its override becomes the new head. The original base candidate is retained as the next availability fallback in the chain.
3. Append fallback-eligible `model-policies` rules in declared list order (rules matched by `alias` or `model`; skip `no-fallback: true`; `model-glob` remains override-only).
4. Walk the resulting ordered candidate chain (policy-rerouted head → demoted base → implicit list-order fallback chain) and pick the first candidate whose harness is available.
5. If nothing resolves, fail with a clear error naming the unavailable harness.

`model-policies` participate as candidate transforms on top of the base launch candidate. They are not a separate token-discovery list outside the chain.

This means a profile like:

```yaml
model: claude-sonnet
model-policies:
  - match: { alias: gpt5 }
    override: { effort: medium }
```

...works on a machine with only Codex installed — it silently routes to `gpt5` rather than erroring.

## Permissions by harness

A profile has four separate permission fields:

- `tools` says which tool calls the model may make. `allow` runs a matching call without
  asking, `deny` blocks it, and `ask` requires human approval where the harness supports it.
- `sandbox` limits what a call that does run may touch on disk.
- `network` decides whether shell commands may connect to the public internet, host
  services, or local sockets. `allowlist` permits only `network-allow` hosts, less any
  `network-deny` hosts; `allow` can also carry denies. An omitted value follows the sandbox:
  constrained modes deny, `danger-full-access` allows, and an unset/default sandbox stays
  harness-native. It does not decide built-in web tools; use `tools: web` for those.
- `approval` supplies the harness's fallback prompt behavior for calls that `tools` does not
  decide. It does not widen an allowlist or turn an explicit `ask` into `allow`.

These fields keep a cooperative agent inside its job: a reviewer that can't edit files, or a
worker that can't write outside the project by mistake. They are not a security boundary
against an agent trying to break out. `meridian spawn` has to run outside the harness sandbox
to start children, and it loads things a sandboxed agent can change, such as project hooks,
a project `.venv` or `PYTHONPATH`. An agent that plants code there gets it run unsandboxed the
next time `meridian spawn` runs. Don't rely on these fields to contain an untrusted agent or
project.

These fields are not substitutes for one another. `edit: deny` removes edit tools, but an
allowed shell can still write with redirection. Use a sandbox for filesystem confinement;
where the table says the sandbox is partial or not enforced, also restrict every tool that
can write.

```yaml
tools:
  'bash(rg *)': allow     # scoped key: pre-approves matching shell commands
  'bash(git push *)': ask
  edit: deny
sandbox: read-only
network: deny
approval: never
```

An allowlist can name exact hosts and IP addresses, `*.x` for subdomains only, and
`**.x` for the apex plus subdomains:

```yaml
network: allowlist
network-allow: [github.com, "*.github.com", "**.pypi.org", 127.0.0.1]
network-deny: [uploads.example]
```

Mars lowercases, sorts, and deduplicates these sets. Plain lists add across user, project,
local, profile, overlay, and launch CLI layers; a `{replace: [...]}` value clears lower
entries where that surface permits replacement ([how lists combine](https://github.com/meridian-flow/mars-agents/blob/main/docs/config/mars-toml.md#adding-to-or-replacing-a-permission-list)). Denies win. An empty allowlist becomes
`deny`. See Mars's [network profile reference](https://github.com/meridian-flow/mars-agents/blob/main/docs/config/agent-profiles.md#network)
for the complete host grammar, precedence, and replacement rules.

A *spawn* is a headless agent launched with `meridian spawn`; a *primary* is the
interactive session started with `meridian`. Supported profile rules bind both roles.
A profile limits the model, not the human operating a primary;
for example, an OpenCode user can intentionally switch to another agent or choose
"always allow" in the TUI.

The table uses **Native** when the harness carries the requested meaning, **Partial** when
only some of it reaches the harness, and **Not enforced** when it has no carrier. A specific
rule can still be unsupported because Mars has no native name for that capability. Run
`meridian spawn -a NAME --dry-run` before relying on a profile: its `Permissions:` section
is the per-launch report, including each gap and the native flag or setting used. The JSON
form exposes the same lines as `permission_report`.

| Harness | `tools` | `sandbox` | `network` | `approval` | Meridian platform rules |
|---|---|---|---|---|---|
| **Claude** | **Native**, with caveats. Plain and scoped `allow`/`deny`/`ask` use native permissions; a whole-policy allowlist also limits `--tools`. Claude checks file paths only through `Edit(path)` and `Read(path)`, so scoped `write`/`edit`/`notebook` rules become `Edit(path)` and scoped `read`/`glob`/`grep` rules become `Read(path)`: a scoped deny also refuses Claude's other file edits (or reads) at that path, and `--tools` still lists the tool itself (`Write`, `Grep`). **Partial** for a spawn's plain `bash: deny` under `approval: default` or `confirm`: Meridian carries it in Claude's `manual` mode so the platform grants can run, and that mode still auto-approves Read/Grep/Glob and Bash calls it classifies as read-only. Only a whole-policy `*: deny` allowlist uses `dontAsk`. | **Partial** for `read-only` and `workspace-write`: the native sandbox confines Bash subprocesses, not Edit/Write. **Native** for `danger-full-access`, which disables it. Standalone `meridian message ...` and `meridian inbox ...` commands of a primary or a spawn-capable launch, and a spawn-capable launch's `meridian spawn ...`, are excluded from the sandbox and run fully outside it. Work lifecycle and notify calls are also excluded on every launch. Meridian's entries in Claude's user settings exclude the full shared command list in every Claude session, whatever the profile. | In an enabled sandbox, **Native** for external host filtering with `strictAllowlist`, `allowedDomains`, and `deniedDomains`; denies win. `**.x` becomes Claude's equivalent pair `x` plus `*.x`. A finite allowlist explicitly disables local binding and Unix sockets from ordinary user settings unless it contains `localhost` or `127.0.0.1`; either entry enables Claude's coarse switches for all local binding and all Unix sockets, so that case is **Partial**. On Linux, host localhost is also **Partial**: it is reachable only through Claude's proxy, and clients honoring `NO_PROXY` bypass that proxy (`curl --noproxy '' ...` uses it). Strict deny is **Partial** on Linux because processes inside the same sandbox can still connect over its private TCP loopback. In the user settings root selected by `CLAUDE_CONFIG_DIR`, a non-empty `sandbox.network.allowedDomains` or either proxy-port key produces an attributed warning because the setting can widen access beyond Meridian's projection. The warning does not change the permission report or child guardrail, which compare only Meridian's projected policy. `deniedDomains` is narrowing and is not modelled; project `.claude/settings*.json` did not widen the launch-local strict allowlist. An excluded `meridian spawn ...` command runs outside the sandbox and can connect. Under `danger-full-access`, restrictions are **Not enforced**. | **Native** without an allowlist or `ask`: `auto` uses Claude's own `--permission-mode auto`, where a classifier approves or refuses unmatched calls (it can refuse), `confirm` uses `manual`, and `never` bypass prompts. `deny` and `ask` rules hold under `auto`. Claude falls back to `manual` when the model or the account does not offer `auto`; a spawn's report then carries a warning. **Partial** with an allowlist or `ask`, which stays authoritative instead of being bypassed: a profile that gates a tool through the mode (a plain `deny` or `ask` of Bash, or an unscoped `*: ask`) runs `auto` as `acceptEdits` or `manual`, and `dontAsk` for an allowlist, because the classifier would approve the gated calls. Under `auto`, a confined `sandbox` does not cover Edit/Write outside the working directories and `network: deny` does not cover WebFetch/WebSearch; the classifier decides those, where `acceptEdits` refused them. | **Native** sub-agent and built-in-agent denies. **Partial** when built-in agents are enabled, because Claude cannot deny generic `Agent` while retaining them. Exact and prefix Meridian-command grants are native unless a profile `deny` or `ask` matching the command blocks them (Claude checks denies and asks first). The same grants, every command any launch may be given, are also `permissions.allow` entries in Claude's user settings, which reach every Claude session; the CLI refuses `meridian spawn`, `spawn cancel`, `work path`, and a non-primary's `message` and `inbox`, to a Meridian-launched session whose profile may not spawn; adding Bash to a whole allowlist also exposes Claude's auto-approved read-only Bash class. |
| **Codex** | **Partial**. Exact unscoped `web`, `web_search`, and `image` allow/deny rules use native switches; a `bash` allow needs none, since Codex's shell is on by default. A whole-policy allowlist turns off web search and image viewing, and so does an `ask` of either (Codex cannot ask, so the stricter result is off). Meridian installs a Meridian-owned `PreToolUse` hook on the app-server whenever any shell rule could refuse a command: a `bash` or `*` deny, or an `ask`, scoped or not. A rule Mars reports as covered by a stricter one is not carried; the stricter one is. The hook is **Partial** throughout. The hook splits a command on `;`, `&&`, `||`, `|`, `&` and newlines and wildcard-matches each segment, as Pi does. An allowlist (`*: deny`, or any rule that denies unmatched shell commands) needs every segment to match an allow or a Meridian command grant and refuses `$`, backticks, redirection and other shell syntax, so it binds file reads too: allow the read commands the agent needs. It is a guard against accidents, not a sandbox: wrapped, full-path or compound forms it does not see (`/usr/bin/uname -a`, `sh -c 'uname -a'`, `sudo git reset --hard`, `bash -c`, substitutions, subshells, scripts, interpreters, `git -C <dir> reset --hard`) get past a deny. The hook cannot ask, so an `ask`, scoped or not, is a deny. An agent that can replace the Python interpreter turns the hook off, and `apply_patch` and MCP calls never reach it. A Codex without `hooks/list`, or one that does not list the hook as trusted and intact, refuses the launch. Scoped rules on other capabilities and every other capability are **not enforced**. | **Native** for every explicit non-default mode. An unset value is omitted; Codex chooses its default (`workspace-write` in a trusted project, `read-only` otherwise, unless the user's Codex config sets one); a spawn holds its children to a `read-only`, offline floor, a primary to none. Before every launch, whatever its sandbox, Meridian writes one `$CODEX_HOME/rules/` file per command in the shared escaping list, including work lifecycle and notify. Released files stay byte-identical; each runs its commands outside the sandbox for every Codex session using that home. | `workspace-write` is **Native** for `allow` without denies (`network_access=true`) and for `deny` or an empty allowlist (`false`). Host sets use Codex's network proxy and one inline domain map: finite allows are `"host"="allow"`; `allow` plus denies adds `"*"="allow"`; denies are `"host"="deny"`. Any `allow` entry under `features.network_proxy.domains` in the child-selected `$CODEX_HOME/config.toml` or `.codex/config.toml` in the child cwd or an ancestor produces an attributed warning because it can widen access beyond Meridian's projection. A boolean `features.network_proxy` declares no domains and does not warn. Warnings do not change the permission report or child guardrail, which compare only Meridian's projected policy. Domain `deny` entries are narrowing and are not modelled. Host-map cases are **Partial** because Codex always leaves local services reachable. `read-only` stays offline in Meridian's projection and reports any `allow` or non-empty allowlist **Not enforced**. Under `danger-full-access`, restrictions are **Not enforced**. The user-wide Meridian rules run matching commands outside constrained modes with network access. | **Native** for `auto` (`approval_policy=on-request` plus `approvals_reviewer=auto_review`, Codex's own auto, set on every launch so `~/.codex/config.toml` does not decide it) and `never` (`never`). A reviewer-approved request can escape the sandbox. Meridian does not use `--approve-for-me`: it refuses `--sandbox`. **Partial** for `confirm`, which is `on-request` with `approvals_reviewer=user` because Codex has no stricter mode: the user is asked, and a spawn refuses every request. Meridian sets the reviewer on every launch that can escalate, so neither `~/.codex/config.toml` nor a forked thread decides it. | **Partial**. By default Meridian disables Codex's built-in multi-agent feature; `[harness.codex] allow_builtin_agents = true` removes that rule. The user-wide rules files grant the `meridian spawn`, `meridian message` and `meridian inbox` prefixes to every Codex session; what a session may do with them is decided by the command (its spawn capability, its floor, and whose spawns `done` and `rearm` may touch). Other exact or prefix Meridian commands and the task-list deny are not projected. |
| **OpenCode** | **Native** on the selected `meridian-<profile>` config agent in V1 and V2, for spawns and primaries. Scoped rules and allowlists work. **Partial** in V2 where distinct `write` and `patch` meanings collapse onto `edit`; the strictest conflicting effect wins. | **Not enforced**. | `allow` without denies is already satisfied because shell network is unrestricted; `allowlist`, deny exceptions, and `deny` are **Not enforced**. | **Native** unless a `*` tool rule in the profile already decides unmatched calls: `confirm` asks in a primary and denies in a headless spawn; `auto` and `never` allow unmatched calls without prompting. An `ask` or `deny` under `*` in `harness-overrides.opencode.permission` raises the result; its `*: allow` is ignored. `default` leaves OpenCode's behavior, except an otherwise unrestricted spawn keeps Meridian's historical allow-all fallback. | **Native** sub-agent denies and exact/prefix Meridian-command grants. Meridian-command grants are decided before profile rules. |
| **Pi** | **Native** for mapped tools. Plain rules use `--tools`/`--exclude-tools`; scoped rules, allowlists, and `ask` use Meridian's `meridian-permissions` Pi extension, which checks each simple command of a Bash call. A `*: deny` allowlist, a `bash: deny`/`ask` beside scoped Bash rules, or a scoped Bash `ask` also refuses shell syntax the extension cannot split (expansion, redirection, loops, here-docs). **Partial** for scoped Bash denies when Bash allows unmatched commands (`bash: allow` or `*: allow`): a command the extension cannot split runs unchecked. | **Not enforced**. | `allow` without denies is already satisfied because shell network is unrestricted; `allowlist`, deny exceptions, and `deny` are **Not enforced**. | **Not enforced**. This does not affect tool-level `ask`, which the extension enforces separately. | **Native**. Pi has no native sub-agent or built-in-agent tools, so those denies already hold; when a policy could restrict the shell, the extension grants exact and prefix Meridian commands. |

If Mars predates the bundle's `network_source` field, Meridian refuses the launch and asks
you to upgrade Meridian; it names the selected executable because Meridian's bundled Mars
wins over `PATH`. It never falls back to a harness network default.

The same harness limits apply when `approval` or `sandbox` comes from a CLI flag,
environment variable, [Mars agent overlay](configuration/mars.md#agent-runtime-overlays),
or [Meridian config](configuration.md). `network` can also come from a Mars agent overlay
or model policy. `tools` comes from the profile, plus any `[agents.<name>.tools]` overlay;
Mars merges them into the rules the launch bundle carries.

### Capability names

A `tools` rule names a capability, not a harness tool. Mars translates each capability into
the target harness's own tool names when it compiles the profile; Meridian applies what Mars
names. These are the capabilities a profile can write:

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
| `mcp(server)`, `mcp(server/tool)` | MCP tools |

The harness name each capability becomes, and which harnesses have no tool for it, is in
Mars's [tool name projection table](https://github.com/meridian-flow/mars-agents/blob/main/docs/config/agent-compilation.md#tool-name-projection).
A capability a harness lacks shows in `--dry-run`: a deny of a tool it does not have is
already met, and a rule Mars cannot name there is reported `unsupported`.

### Allowlists and scoped rules

- A map containing `'*': deny` is a whole-policy allowlist: only the tools it allows
  exist. The list form `tools: [read, grep]` was removed in schema v1; `meridian mars migrate`
  rewrites it to `read: allow` and `grep: allow`, which restricts nothing.
- **The strictest matching rule wins, on every harness:** `deny`, then `ask`, then `allow`,
  however narrow a key is. A scoped allow such as `'bash(rg *)': allow` pre-approves the calls
  it matches and restricts nothing; `bash: deny` beside it turns Bash off. To allow only
  `rg`, write `'*': deny` beside the allow (on Claude also `skill: allow`), or deny what you
  mean to block by scoped key:

  ```yaml
  tools:
    '*': deny
    'bash(rg *)': allow     # Bash runs only rg; every other tool is off
  ```

- The same holds across overlapping capabilities. `edit` covers writes, so `edit: deny` with
  `write: allow` denies writes. `web` covers `web_search` and `web_fetch` the same way. A
  scoped `'write(src/*)': allow` pre-approves writes under `src/` and does not confine
  the rest. `write: deny` beside it denies `src/` too; to confine writes, use `sandbox`.
- `approval: never` means "do not prompt"; it does not mean "ignore `tools`."
- On a Claude spawn under `approval: default` or `confirm`, a plain `bash: deny` is not
  emitted as `--disallowedTools Bash`, which would also block the spawn's
  `meridian spawn done`/`rearm` grants. The permission mode (`manual`) refuses the other
  Bash calls instead, but Claude still runs Bash calls it classifies as read-only, such as
  `cat` or `ls`; the dry-run marks the rule `partial`. Under `auto` or `never` the
  deny is native and those grants are blocked (also reported).
- Mars normalizes a Bash prefix ending in `:*` to a space before the wildcard:
  `bash(git push:*)` becomes `bash(git push *)`. Write the space form in new profiles.
  Colons in non-Bash patterns remain literal.
- MCP rules use `mcp(server)`, `mcp(server/tool)`, `mcp(server/*)`, `mcp(*/tool)`, or
  `mcp(*/*)`. `*` is the only wildcard, names are case-sensitive, and bare `mcp` is
  invalid. Mars supplies each harness's native spelling; do not put `mcp__...` or
  `Mcp(...)` wire names in a Mars-native profile.
- MCP rules grant or deny tools; they do not register servers. Package
  `mcp/<name>/mcp.toml` definitions are installed into harness config by
  `meridian mars sync`. The launch bundle does not carry those server definitions.

### Project-wide tool rules

`[settings.tools]` in `mars.toml`, `mars.local.toml` or the user config adds `deny`, `ask` or
`allow` rules for every agent in the project and for a launch with no agent. `'*'` fails the
load. See
[Project-wide tool rules](https://github.com/haowjy/mars-agents/blob/main/docs/config/mars-toml.md#project-wide-tool-rules)
in the Mars docs for the keys and merge order. This needs Mars 0.30.0; earlier, only `deny`
loaded.

```toml
[settings.tools]
"bash(pkill -f *)" = "deny"
```

- **They restrict and never widen.** A project-wide rule goes through the same strictest-wins
  precedence as the agent's own. A project-wide `allow` never gives an agent a tool its `'*'`
  rule closes, and a project-wide `ask` on an allowlist agent asks only where the agent allows.
- **A covered rule stays listed.** An agent allow or ask that a stricter rule covers is kept
  in the rules with a note naming that rule, and has no effect. `meridian spawn --dry-run`
  shows it in the `Permissions:` block; it no longer prints a `Set aside:` block, and
  `tool_rules_set_aside` in `--format json` is deprecated and always `[]`.
- **The permission report names project rules** as `project: tools <key> = deny`.
- **Exempting one agent.** An entry in `[agents.<name>.tools]` with the same key replaces
  the project-wide rule for that agent, and `allow` also pre-approves the call:

  | `[settings.tools]` | `[agents.prober.tools]` | `prober` |
  |---|---|---|
  | `"bash(pkill -f *)" = "deny"` | `"bash(pkill -f *)" = "allow"` | may run it, with no prompt |
  | `bash = "deny"` | `bash = "allow"` | has Bash; project-wide scoped Bash denies still hold |

  Only the exact key is replaced: `bash = "allow"` does not lift
  `"bash(pkill -f *)" = "deny"`.
- **Package rules.** A package's `[package.tools]` in its `mars.toml` acts as if each entry
  were in the `tools:` map of every agent the package ships; the agent's own key wins. Use it
  to state a deny once (`"bash(pkill -f *)" = "deny"`). Values are `allow`, `deny` or `ask`.
  A Mars before 0.30.0 ignores it with a warning, so set `requires-mars = ">=0.30.0"`.
- **Claude.** A project-wide plain deny is enforced as `--disallowedTools <Tool>`, so the denied
  tool is never available. Under `approval: default` or `confirm` the dry run marks the rule
  `partial`, as it does for a profile's `bash: deny`, because the completion gate still
  applies. Under `approval: never` the tool is removed, so the spawn's own `meridian spawn
  done` command grant is blocked and the report says so.
- **Continued and forked sessions.** `--continue` and `--fork` need a working Mars. They pick
  up the project-wide rules in force now: a deny added after the session started holds, one you
  removed is gone, and an allow it covered works again. Your `[agents.<name>.tools]`
  exemptions still apply. The agent's own rules stay as the session started, and a
  project-wide `allow` or `ask` is shaped by the session's own `*` rule, as at a fresh launch.
  Meridian sends the session's own rules back to Mars, which recomputes native names and
  covering, so an older session gets the current precedence too: `edit: deny` beside
  `write: allow` now refuses writes. A session an older build wrote with no rule names to send
  Mars keeps its rules and gains the
  current project-wide denies. When the agent no longer resolves, a continue prints a warning
  and applies the project-wide rules alone, and a fork fails. A Mars before 0.30.0 does not
  accept `--agent-tool-rules`, so a continue or fork stops and names the Mars it needs.
- **Older Mars.** A Mars before 0.29.0 ignores `[settings.tools]` and these overlay keys
  without a word; only `mars validate` checks `min_mars_version`.

### Your own settings stay in force

Meridian does not strip a harness's own configuration to make a profile stricter.
Claude reads your user, project and local settings files as it always does, so their
`permissions.allow` entries run even under an allowlist; `--dry-run` lists them on a
`[partial] source:` line. Claude user network settings and Codex user or ancestor-project
proxy-domain allows can also widen access beyond Meridian's projection. Dry runs and
launches name those files in warnings; the permission report and child-spawn guardrail
still compare only Meridian's projected policy. Under OpenCode, a headless spawn with `approval: default` and
no rule naming an OpenCode tool gets an allow-all fallback; once the profile names a
tool, OpenCode's defaults and your OpenCode config decide the rest.

### `ask` and headless spawns

A primary can put a human in the loop: Claude, OpenCode, and Pi present a native prompt
for a mapped `ask` rule. Codex cannot ask: its hook refuses an `ask` of shell commands and its web and image switches turn off.

A spawn has no human to answer, so a supported `ask` is refused immediately and never
routed to the parent agent. Claude disables permission prompts, OpenCode lowers the rule
to native `deny`, and Pi's extension blocks it with Meridian's headless reason. Refusals
that the harness reports are recorded in `permission_requests.jsonl` and shown by
`meridian spawn show`. OpenCode supplies its own denial text, and a tool removed from its
catalog produces no attempted-call event to journal.

Runtime approval requests caused by Codex or OpenCode's approval mode are also refused
and journaled in spawns. In a managed Codex primary they are recorded and remain pending
for a controller; the Codex TUI itself cannot answer them.

### Platform rules

Meridian adds launch rules independently of the profile so delegation stays observable:

- Native sub-agent tools (`agent`) are denied on every launch unless the project's Mars
  config makes native agent copies the delegation mechanism for that harness. No profile
  rule opts out of this deny.
- Spawns also deny task-list tools (`task`) unless the profile has an explicit unscoped
  `task: allow` or `task: ask`. A `'*': allow` does not count.
- A platform deny overrides the profile's rules for its capability, scoped allows such as
  `agent(coder): allow` included.
- Claude/Codex built-in agents are denied unless the corresponding
  `[harness.<id>] allow_builtin_agents = true` setting applies.

Meridian also adds the permissions its control plane needs; profile authors do not declare
them:

- **State roots.** A sandboxed launch can reach its task checkout, the active work and KB
  roots, the project's runtime state, and the bounded temporary directory used for control
  sockets. The launcher pre-creates this project's lifetime lock, which child commands open
  read-only; the shared `.locks` directory is not writable from the sandbox. Codex's
  `read-only` sandbox can only read the projected roots. Claude `read-only` and every
  `workspace-write` launch can write Meridian runtime state, so `meridian message` and `cancel`
  do not claim a separate delegation boundary.
- **Meridian commands.** Meridian adds completion and read-command grants to every launch.
  A primary session, whatever its profile, and a launch whose profile can spawn also get
  `meridian message` and `meridian inbox`; only a launch whose profile can spawn gets the
  `meridian spawn ...` launch commands and `meridian work path`. Every launch also gets `work start`, `switch`, `done`, `rename`, `task-dir`,
  `update`, `delete`, `reopen`, `clear` and `notify`. These and `work path`,
  `meridian spawn`, `meridian message` and `meridian inbox` run outside a sandbox. Completion
  (`spawn done` / `rearm`) is control-plane liveness and a profile cannot restrict it. It
  writes only the spawn's runtime state, which the sandbox can write, except under Codex
  `read-only` or an unset Codex sandbox, where `meridian.rules` lets it out (below). A spawn
  accepts it only from itself or from a spawn or session above it, in the same project.
  Pi, Codex and OpenCode decide these grants before any profile rule, so no profile rule
  restricts them; the report marks a deny or ask that reaches a grant `partial` and names the grants that still run. Claude checks every deny and ask before any allow, so there a profile
  `deny`/`ask` that matches a grant still wins, and the report marks the grant `partial`.
  Each grant is exact or prefix-matched in the target harness's syntax. Run
  `meridian spawn -a NAME --dry-run` to see the exact command list and which grants that
  harness can enforce.
- **Harness user settings.** So that a session Meridian didn't start can run Meridian's
  commands without asking, every launch adds allows for all of them (every command any
  launch may be granted) to the harness's user settings, if they are missing. It only adds:
  it never removes or reorders an entry, keeps the rest of the file byte for byte, and
  leaves a file it cannot parse (JSON with comments and trailing commas is accepted)
  unchanged, with a warning at every launch's bind, so `--bg` and `--dry-run` show it. A
  launch still carries its own grants, so it never depends on that file. Claude:
  `permissions.allow` and `sandbox.excludedCommands` in `settings.json` in the config root
  (`$CLAUDE_CONFIG_DIR`, else `~/.claude`). OpenCode V2: allow rules appended to
  `permissions` in the user config (`opencode.jsonc` if it exists, else `opencode.json`, in
  `$OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode` or `~/.config/opencode`), except
  where the person's list already has a rule for that exact resource; OpenCode runs shell
  commands without asking unless that config restricts them. Pi asks before no tool call
  and has no permission file, so it gets nothing. No path under `~/.meridian` is granted:
  the commands need none.
- **Commands outside the sandbox.** One list, `OUTSIDE_SANDBOX_COMMANDS`, supplies
  every harness's grants: `meridian spawn`, `message`, `inbox`, `notify`, and
  `meridian work start`, `switch`, `done`, `rename`, `task-dir`, `update`, `delete`,
  `reopen`, `clear` and `path`. Root harness launches and `mars sync`/`check` are not
  on it. Work lifecycle commands change Meridian's work store, not project files;
  notification hooks, like other command hooks, load only from user config.
  A project can still redirect the work store outside Meridian's state directory
  ([known gap #1168](https://github.com/haowjy/meridian-cli/issues/1168)).
  Claude's per-launch `sandbox.excludedCommands` excludes each granted command
  with a trailing ` *`; its user settings exclude the whole list for every session.
  The space separates the subcommand from its arguments: `work startx` does not
  match `work start *`. In a sandbox Meridian enables,
  `allowUnsandboxedCommands: false` keeps other calls inside. With a user-enabled
  sandbox Claude defaults that setting to true, so allowed calls may be retried
  outside it. Codex writes one user rules file per command under `$CODEX_HOME/rules/`.
  Its `prefix_rule` matches argv tokens, not character prefixes: `work startx` does
  not match `["meridian", "work", "start"]`. No broad `meridian work` grant is made.
  The first three files remain `meridian.rules`, `meridian-message.rules` and
  `meridian-inbox.rules`; each later grant has a new `meridian-<command>.rules` file.
  Released files' bytes never change and files are never removed, so old and new
  builds can share a home. These rules reach every session using that home.
  agy's MCP tool matches resolved catalog command paths on token boundaries and
  also permits catalog read-only commands and help. Matching calls run wholly
  outside the sandbox, with host filesystem and network access. The CLI still
  checks spawn capability and the caller's floor; completion takes only the caller's
  own spawns. Always run an escaping command on its own, not behind `cd`, pipes or
  an environment assignment.
- **Spawn capability in the command.** Meridian's grants in a harness's user settings reach
  every session of it, so the command decides: a Meridian-launched session whose record says
  it may not spawn is refused `meridian spawn` (create, `--continue`, `--fork`, `--dry-run`),
  `spawn cancel`, `spawn cancel-all`, `spawn message`, `work path`, and, unless it is a
  primary, `message` and `inbox`: every command the launch rules grant it only if it may
  spawn, on every harness and with or without a sandbox. The profile decides, for a primary
  too; a primary started with no profile is the person's own session and may. `spawn done`,
  `rearm` and the read commands are not checked, nor are `spawn collect` and `spawn ack`,
  which act only on the caller's own children (Claude's spawn-watch hook runs them in every
  interactive session). A session with no record (not launched by Meridian) is not refused;
  a record an older build wrote without `primary` is refused only where it has a floor
  and `spawn: false`, and then only for `spawn` and `work path`. It keeps `message` and
  `inbox`, since older builds did not record whether it was a primary. Older builds
  refused only spawn creation; their launch rules also withheld `work path`. A record
  without `spawn` is not refused at all.
- **Child-spawn CLI guardrail.** Every Meridian-launched harness receives its resolved
  sandbox, spawn capability, and Meridian-projected network in a launcher-owned boundary
  record. Only `read-only` and
  `workspace-write` callers have a floor, and both sides are compared by what their harness
  actually enforces. A Codex spawn with `sandbox` unset has a `read-only`, offline floor,
  the narrowest Codex may choose, which is fail-safe (every shipped profile sets a sandbox
  anyway); a primary with `sandbox` unset has none, because it is the person's session. As a
  child, a Codex launch with `sandbox` unset counts as weaker than every floor, since Codex
  may choose up to full access. OpenCode and Pi enforce neither sandbox nor network, so they count as
  `danger-full-access` and online. A
  caller that counts as `danger-full-access` has no floor, and a child that a sandboxed caller
  is refused because of its harness gets a refusal naming that harness. Pass `--harness claude` or `--harness codex` (or a model that
  routes there) to keep such a child. `spawn`, `spawn --continue`, and `spawn --fork` (including `--dry-run`)
  refuse a child whose resolved sandbox is
  weaker, or a child whose projected network is not contained by the caller's. An offline
  child is contained by every caller; otherwise child allows must stay within caller allows
  and child denies must preserve caller denies. Each harness owns that pure projection,
  which also drives its `network:` report line. User harness config can widen actual
  access and is reported separately as a warning; it does not alter the floor. Harness-native passthrough
  arguments after `--` are refused
  because they can override Meridian's resolved sandbox or sandbox flags. A child emits its
  own resolved floor to its descendants.
  A missing network key creates no floor for compatibility with an older running caller. A
  network refusal says to narrow the child's allowed hosts, preserve the caller's denied
  hosts, or widen the caller policy.
  `danger-full-access` callers, `default` callers other than a Codex spawn, top-level commands, and shells that were not
  launched by Meridian have no floor; read commands, `spawn done`, and `spawn rearm` do
  not consult it. A non-empty `subagents:` list supplies spawn capability but does not yet
  restrict which agent name the caller selects; declared-child enforcement is tracked in
  [#742](https://github.com/haowjy/meridian-cli/issues/742).
- **Loud failure for compound shell calls.** Meridian records the harness launcher's
  sandbox identity: its PID namespace on Linux, whether Seatbelt confines it on macOS. A
  child launch attempted from a different identity stops with an error rather than
  starting a child that dies with the sandboxed shell. Run `meridian spawn` as a standalone
  shell call, without `cd ... &&`, pipes, command substitution, or a leading environment
  assignment. The check is skipped where neither can be read.

The floor is a guardrail against CLI escalation, not confinement against an agent that
writes files. On Claude, a sandbox alone does **not** confine an adversarial agent; on
Codex, a sandbox plus spawn capability does not:
the escaped process reads runtime requests, session state, project hooks, workspace/context
configuration, shell startup files, and executables that some sandboxed callers can modify.
Codex's rule is also user-wide, so a Codex session not launched by Meridian has no floor
even though the rule may let its standalone `meridian spawn ...` command escape. Treat
those inputs as trusted. Real confinement work is tracked in
[#747](https://github.com/haowjy/meridian-cli/issues/747).

The dry-run report marks platform decisions as `platform` and calls out partial or missing
projections. Mars supplies each harness's native agent/task names in the launch bundle;
Meridian does not keep a second name table. A launch snapshot written before that metadata
existed takes the names from a fresh bundle for the same harness when it replays; only if Mars
cannot build one are those platform denies reported as unsupported.

OpenCode receives all Meridian-owned launch settings in `OPENCODE_CONFIG_CONTENT`, including
the reserved config agent. Meridian no longer sets `OPENCODE_PERMISSION`.

## Example Profiles

### Minimal subagent

```markdown
---
name: summarizer
description: Summarizes documents concisely.
model: claude-haiku
---

You summarize documents. Be concise. Return only the summary.
```

### Multi-harness agent with model policies

```markdown
---
name: coder
description: Implementation tasks for backend, frontend, CLI, and infrastructure.
model: gpt55
model-policies:
  - match:
      alias: gpt55
    override:
      effort: medium
  - match:
      alias: codex
    override:
      effort: medium
  - match:
      model-glob: "anthropic/*"
    no-fallback: true
    override:
      effort: high
skills:
  - meridian-spawn
mode: subagent
---

You implement features. Pick over @frontend-coder when functional correctness is the goal.
```

### Primary orchestrator

```markdown
---
name: product-manager
description: Dev workflow entry point. Owns intent capture, scope sizing, and plan review.
model: claude-opus-4-6
mode: primary
---

You are the dev workflow entry point. Capture requirements, size scope, approve designs, review plans.
```
