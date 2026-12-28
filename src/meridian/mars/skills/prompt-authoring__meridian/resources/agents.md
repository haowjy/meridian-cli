# Agent Profiles

A profile is a markdown file: YAML frontmatter, then the body, which becomes the agent's
system prompt. Mars's agent profile reference (`config/agent-profiles.md` in the docs folder
`meridian mars -h` prints) has every field; this covers what the schema doesn't show.

## Where It Lives

`meridian mars sync` compiles the source into `.mars/agents/NAME.md` with every field
intact, and Meridian launches Claude, Codex, OpenCode, and Pi from that copy.
Plugin-hosted `agy` gets native `.agy/agents/NAME.md` files and runs with
`--agent NAME` unless `harness.agy.custom_agent = false`. Other harness-native
agent files exist only where `[settings.native_agents]` asks for them, so don't expect
other harnesses' own agent pickers to list the agent; launch it with `meridian -a NAME`
or `meridian spawn -a NAME`.

To change a few fields of an installed package agent, write an overlay instead of
copying the file: an `[agents.NAME]` table in `mars.toml` (or `mars.local.toml` for this
machine only) sets fields such as `model`, `sandbox`, `tools`, or `description`, and the
agent keeps receiving upstream body changes. `[agents.NAME.skills]` edits its `load` and
`available` lists the way `models` is edited: `"..."` keeps the list below,
`{ skill = "x", drop = true }` removes one (Mars `>= 0.55.9`). `subagents` in `[agents.NAME]`
edits the profile's `subagents:` list the same way (`{ subagent = "x", drop = true }`, Mars
`>= 0.55.12`); a package can't set it for a dependency's agent. A package adds its skills
and `append-instructions` to its own or a dependency's agent with `[package.agents.NAME]`
(`requires-mars = ">=0.55.9"`), for everyone who installs it; consumers' overlays apply on
top. A same-named file in `.mars-src/agents/` replaces the package's agent outright, and
sync warns that it shadows it. When two packages ship one name, Mars installs one and
warns about the other; `rename` one to keep both. `meridian mars agents show NAME` prints
the installed file's fields, with every layer's skills and appended instructions; the dry
run shows the launch.

## What a Caller Sees

A caller routes from `meridian spawn subagents`, which prints each agent in its own
`subagents:` list, or each built-in subagent if it can spawn but has no list:

```
- reviewer [neon; backup opus]: DESCRIPTION
  neon: WHEN
  opus: WHEN
- design-lead [opus] (primary): DESCRIPTION
```

The description is the only text a caller picks the agent on: say what work the agent does and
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
A spawn is told its final message is the report its caller reads, with a default list of
what that holds; a primary is told it is talking to the user.

A launch can spawn if its effective mode is primary or its `subagents:` list, after
the user's overlays, is non-empty, unless `harness-overrides.meridian-cli.capabilities.spawn` says otherwise. Explicit `mode`
applies at any launch. With no mode set, `meridian -a NAME` chooses primary and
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

A skill the profile loads reaches Claude, Codex, OpenCode, and Pi in full under
`# Skill: /NAME`, even when the harness's skill list omits it (`model-invocable:
false`), so the body can tell the agent to follow `/NAME` (under
`experimental.skill_delivery = "named"`, Meridian instead gives one line per loaded
skill naming `/NAME` and the path to its `SKILL.md`). For how `agy` and built plugins
deliver loaded skills, see `resources/skills.md`.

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
- Only Claude and Codex enforce `sandbox` and `network`, each with gaps: on Linux,
  Claude's deny leaves the sandbox's own loopback reachable, Codex always leaves local
  services reachable, and Codex cannot put a `read-only` sandbox online. OpenCode and
  Pi enforce neither. `agy` sandboxes shell commands only, so Meridian counts it as
  unsandboxed and online when a sandboxed agent spawns on it.
- A sandboxed agent cannot spawn a child with a weaker sandbox or wider network, and a
  child counts by what its harness enforces, so one on OpenCode, Pi, or `agy` counts as
  unsandboxed. Give a sandboxed lead's children a boundary at least as tight as its
  own, on Claude or Codex.
- Nobody can answer an `ask` rule in a spawn, so it is refused at once (Codex
  ignores `ask` altogether).
- `approval` is the fallback for calls `tools` doesn't decide; it never widens `tools`,
  and the same value means different things per harness.
- Meridian grants its own read and completion commands on every launch, and
  `meridian spawn` to spawn-capable sessions; don't list them in `tools`.

Trust the dry run's `Permissions:` report over the frontmatter: it names each rule the
chosen harness enforces, approximates, or drops. Meridian's
permissions by harness (`reference/agent-profile.md#permissions-by-harness` in the docs folder
`meridian -h` prints) has the full table. When a delegated agent is refused access, read
`meridian skills escalation__meridian` before changing its profile.
