# Agent Profiles

A profile is a markdown file: YAML frontmatter, then the body, which becomes the agent's
system prompt. Mars's agent profile reference (`config/agent-profiles.md` in the docs folder
`meridian mars -h` prints) has every field; this covers what the schema doesn't show.

## Where It Lives

`meridian mars sync` compiles the source into `.mars/agents/NAME.md` with every field
intact, and Meridian launches from that copy (except `agy` when native custom agents
are enabled; see Per-Harness Differences below). Native agent files in other harnesses
exist only where `[settings.native_agents]` asks for them, so don't expect other
harnesses' own pickers to list the agent; launch it with `meridian -a NAME` or
`meridian spawn -a NAME`.

To customize an installed package agent without copying its file:

- **Project or local overlay:** add `[agents.NAME]` in `mars.toml` (or
  `mars.local.toml` for this machine) to override `model`, `sandbox`, `tools`, or
  `description` while keeping upstream body updates. Edit lists (`models`,
  `[agents.NAME.skills]` `load`/`available`, and `subagents`) with `"..."` to keep the
  inherited list (`resources/models.md`) and `{ skill = "x", drop = true }` or
  `{ subagent = "x", drop = true }` to remove an item (Mars `>= 0.55.9` / `0.55.12`).
- **Package-wide addition:** use `[package.agents.NAME]` (`requires-mars = ">=0.55.9"`)
  to attach skills or `append-instructions` to your own or a dependency's agent for
  every consumer (a package can't edit a dependency's `subagents:`). Consumer overlays
  apply on top.
- **Full replacement or collision:** a same-named file in `.mars-src/agents/` replaces
  the package's agent outright (sync warns). When two packages ship one name, Mars
  installs one and warns; `rename` one to keep both.

Run `meridian mars agents show NAME` to inspect the resolved fields, skills, and
appended instructions across all layers.

## What a Caller Sees

A caller routes from `meridian spawn subagents`, which prints each agent in its own
`subagents:` list, or each built-in subagent if it can spawn but has no list:

```
- reviewer [neon; backup opus]: DESCRIPTION
  neon: WHEN
  opus: WHEN
- design-lead [opus] (primary): DESCRIPTION
```

The description is what a caller picks the agent on: say what work the agent does and
when to pick it over its neighbors, and name the skills a caller can attach for focus
("Attach skills for focus: ..."). Describe the work, not the model: an agent whose name
or description advertises its model gets picked for the model. Which model suits which
task goes in each model's `when` note, the indented lines (`resources/models.md`).

The `subagents:` list is advisory: `meridian spawn subagents --all` shows every installed
agent and marks those outside it. `model-invocable: false` keeps an agent out of the
default view (`--all` shows it, marked) while `-a NAME` still launches it.

## What Meridian Adds

Every launch gets Meridian's capabilities block (the task directory versus the work
directory, the knowledge base and other context roots, plus the `meridian standing`
pointer unless the profile sets `standing-context: false`, used for blind agents that
should not see project standing orders or work goals) and trigger lines for Meridian's
own skills, read with `meridian skills NAME`; commands a skill covers, such as past
sessions and notify, are named only in its trigger.
Every launch with an agent also gets a short `# Working rules` section: keep files the agent
didn't make, check a path before deleting or overwriting, treat a new message as an addition
to the task, carry on after a summary, and run independent tool calls together. Codex, Pi and
OpenCode each add a line or two about their own tools or messages.
Launch method sets audience: `meridian spawn` tells the agent its final message is the
report its caller reads (with a default list of what that holds), while `meridian -a`
tells it it is talking to the user. Effective `mode` plus `subagents:` sets spawning
capability and lead-only skill triggers: a launch can spawn if its effective mode is
primary or its `subagents:` list (after overlays) is non-empty, unless
`harness-overrides.meridian-cli.capabilities.spawn` says otherwise. Explicit `mode`
applies at any launch; unset, `meridian -a NAME` chooses primary and
`meridian spawn -a NAME` chooses subagent. Set `mode: subagent` for a worker that should
stay in subagent mode even at a root launch.

Spawners get briefing and collection guidance and permission to use `meridian spawn`.
Lead-only skill triggers reach every root launch and spawns with `mode: primary`.

Bodies and skills don't restate any of this. They say what to delegate, what to pass,
and what the report holds when it differs from the default; Meridian supplies the how,
and a copy in a prompt goes stale.

## What Reaches a Spawn

A spawn starts with fresh context: its system prompt (body, loaded skills, Meridian's
guidance), the brief, files the caller passes with `-f`, and anything carried with
`--from`. A carried spawn contributes its report; a carried session contributes pointers
to its transcript. The spawn can read the work directory, the knowledge base, the task
directory, and past sessions. Nothing else from the caller's conversation reaches it, so
the body can't assume the caller's context.

A skill the profile loads reaches the agent in full under `# Skill: /NAME` on every
Meridian-launched harness (one exception on interactive `agy`: `resources/skills.md`), even when
the harness's skill list omits it (`model-invocable: false`), so the body can tell the
agent to follow `/NAME`.

## Per-Harness Differences

| Target | Launch source | `skills.load` delivery | Hides `model-invocable: false` | Sandbox & network | `--dry-run` prompt |
|---|---|---|---|---|---|
| `claude` | `.mars/agents/` | System prompt (inlined) | Yes (unless listed in `available` or native agent) | Enforced (Linux deny leaves loopback) | Written to file (not printed) |
| `codex` | `.mars/agents/` | System prompt (inlined) | Yes (same shared-list caveat) | Enforced (local services reachable; no online `read-only`) | Printed in the requests under the command (`harness_requests` in JSON) |
| `opencode` | `.mars/agents/` | System prompt (inlined) | No (dropped) | Neither enforced | Written to config file (not printed) |
| `pi` | `.mars/agents/` | System prompt (inlined) | No | Neither enforced | Written to file (not printed) |
| `agy` (spawn) | `.agy/agents/` (`--agent`, unless `custom_agent = false`) | Agent file (inlined by sync); first user message for skills it doesn't hold | No (dropped) | Shell commands only; Meridian counts as unsandboxed + online | Not printed (user-turn projection) |
| `agy` (interactive) | `.agy/agents/` (`--agent`, unless `custom_agent = false`) | Agent file (inlined by sync); `"Load these skills..."` line for skills it doesn't hold | No (dropped) | Shell commands only | Not printed |
| Built plugins (`mars build plugin`) | Native plugin tree (`claude`, `opencode`, `agy`; Codex drops agents) | Inlined in the `agy` agent; elsewhere an end-of-body `"Load these skills..."` line (+ Claude subagent `skills:` preload) | Claude only (shared-list caveat) | Target-native; check `build plugin --verbose` for dropped rules | N/A (`publishing.md`) |

On `claude`, `codex`, `opencode`, and `pi`, and on `agy` launched with `--agent`, the body
takes the place of the harness's own coding prompt, so its habits (when to run tests, how
long to answer) are gone too. Tool definitions, `AGENTS.md`, and the skill list still
arrive, and Meridian's working rules (§ What Meridian Adds) put back a few. Write in the
body the other working habits the agent needs.

## Permissions

`tools`, `sandbox`, and `network` are the policy; a sentence in the body only asks.

- `edit: deny` removes edit tools, but an allowed shell can still write through
  redirection. `sandbox: read-only` stops shell writes where the harness enforces it;
  elsewhere restrict the shell too, with `bash: deny`. Scoped allows such as
  `bash(rg *): allow` only pre-approve their calls; they restrict nothing.
- `network` (`allow`, `deny`, `allowlist` with `network-allow` / `network-deny` hosts)
  governs shell connections only; web search and fetch are `tools: web`. Unset, it
  denies under `read-only` and `workspace-write`, allows under `danger-full-access`, and
  stays harness-native when `sandbox` is unset too.
- A sandboxed agent cannot spawn a child with a weaker sandbox or wider network, and a
  child counts by what its harness enforces (see the table above — OpenCode, Pi, and
  `agy` count as unsandboxed). Give a sandboxed lead's children a boundary at least as
  tight as its own, on Claude or Codex.
- Nobody can answer an `ask` rule in a spawn, so it is refused at once (Codex
  ignores `ask` rules).
- `approval` is the fallback for calls `tools` doesn't decide; it never widens `tools`,
  and the same value means different things per harness.
- Meridian grants its own read and completion commands on every launch, and
  `meridian spawn` to spawn-capable sessions; don't list them in `tools`.

Trust the dry run's `Permissions:` report over the frontmatter: it names each rule the
chosen harness enforces, approximates, or drops. Meridian's
permissions by harness (`reference/agent-profile.md#permissions-by-harness` in the docs folder
`meridian -h` prints) has the full table. When a delegated agent is refused access, read
`meridian skills escalation__meridian` before changing its profile.
