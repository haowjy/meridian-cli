# Agent Profiles

A profile is a markdown file: YAML frontmatter, then the body, which becomes the agent's
system prompt. Mars's page on profiles
(https://github.com/haowjy/mars-agents/blob/main/docs/config/agent-profiles.md) has every field; this covers
what the schema doesn't show.

## Where It Lives

`meridian mars sync` compiles the source into `.mars/agents/NAME.md` with every field intact, and
Meridian launches from that copy in every harness. Native agent files in the harnesses exist only where
`[settings.native_agents]` asks for them, so a harness's own picker usually doesn't list the agent. Launch it with
`meridian -a NAME` or `meridian spawn -a NAME`.

To customize an installed package agent without copying its file:

- **Project or local overlay:** add `[agents.NAME]` in `mars.toml` (or `mars.local.toml` for this
  machine) to override `model`, `tools`, or `description` while keeping upstream body updates. Edit
  lists (`models`, `[agents.NAME.skills]` `load`/`available`, and `subagents`) with `"..."` to keep
  the inherited list (`resources/models.md`) and `{ skill = "x", drop = true }` or
  `{ subagent = "x", drop = true }` to remove an item.
- **Package-wide addition:** use `[package.agents.NAME]` to attach skills or `append-instructions` to
  your own or a dependency's agent for every consumer (a package can't edit a dependency's
  `subagents:`). Consumer overlays apply on top.
- **Full replacement or collision:** a same-named file in `.mars-src/agents/` replaces the
  package's agent outright (sync warns). When two packages ship one name, Mars installs one and
  warns; `rename` one to keep both.

`meridian mars agents show NAME` has the fields, skills and added instructions that come out of all
layers.

## What a Caller Sees

A caller chooses from `meridian spawn subagents`, which prints each agent in its own `subagents:`
list, or every agent that a model may start if it has no such list:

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

The `subagents:` list is advice: `meridian spawn subagents --all` shows every installed
agent. `model-invocable: false` keeps an agent out of a caller's list unless the caller names it, while
`-a NAME` still launches it.

## What Meridian Adds

Behind the body and the loaded skills, each launch gets:

- with an agent, `# Working rules`: keep files that others made, check a path before deleting,
  treat a new message as an addition to the task, carry on after a summary, and run independent tool calls together
- `# Meridian`: how to see and message other sessions, and when to read which of Meridian's own guides. It also says to run
  `meridian standing`, unless the profile has `standing-context: false`, for an agent that is to judge
  without the project's standing orders and the goal of the work
- `# Where you work`, and the project's folders, such as its knowledge base
- `# Spawns`, if it may start any: how to start one and get its report
- in a spawn, a first message ahead of its task: who started it, its directories, and that its last message is the report
  its caller reads, with what that should hold

An agent may start spawns if it is a lead or its `subagents:` list isn't empty, unless
`harness-overrides.meridian-cli.capabilities.spawn` says otherwise. `mode: primary` makes it a lead and `mode: subagent`
a worker, however it is launched. Without `mode`, it is a lead in a chat and a worker in a spawn.

Don't repeat any of this in a body or a skill. Say what to delegate, what to pass, and what the report holds if that differs
from the default. Meridian says how, and a copy in a prompt goes stale.

## What Reaches a Spawn

A spawn starts with fresh context: its system prompt, its task, the files that the caller
attaches with `-f`, and with `--from <id>` an account of where that session stands, with its report if it has one and the
command that reads its conversation. Nothing else from the caller's conversation reaches it, so the body can't count on
it. The spawn can read the work directory, the project's folders and past sessions.

A skill that the profile loads reaches the agent in full under `# Skill: NAME`, also if the
harness's own skill list doesn't have it, so the body can tell the agent to follow `/NAME`.

In Claude and Codex the body takes the place of the harness's own coding prompt, so its habits (when to
run tests, how long to answer) are gone too. Tool definitions, `AGENTS.md`, and the skill list still
arrive. Write in the body the other working habits the agent needs.

## Permissions

An agent can do what its user can, less what `tools` denies and what its approval mode holds back. A sentence in the body
only asks.

- **`tools` with `deny`** holds where the harness can be told. It keeps an agent from accidents and is no
  sandbox: with `edit: deny` an allowed shell can still write a file, and a script can run a denied
  command. Deny the shell too (`bash: deny`) for an agent that must change nothing.
- **A list of allowed tools** doesn't take away the others. Deny what it must not use.
- **`approval`** is `confirm`, `auto` or `never`. With `confirm` a person is asked, and in a spawn a request waits only
  while a person is attached. With `auto` a model of the harness decides. With `never`, and without `approval`, nothing is asked.
- **`sandbox`, `network` and the choice of MCP servers** have no effect.

`--dry-run` names each rule that the harness of the chosen model can't be held to, and so does each
start. Go by that, as it differs between harnesses. When a spawn was refused something, read
`meridian skills escalation__meridian` before you change its profile.
