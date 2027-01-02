# Agent Profiles

A profile is a markdown file: YAML frontmatter, then the body, which becomes the agent's
system prompt. `meridian mars -h` prints the path to Mars's installed docs (`config/agent-profiles.md`
for every field, `agent-settings.md` for overlays); this covers what Meridian does with them.

## Where It Lives

`meridian mars sync` compiles the source into `.mars/agents/NAME.md` with every field intact, and
Meridian launches from that copy in every harness. Native agent files in the harnesses exist only where
`[settings.native_agents]` asks for them, so a harness's own picker usually doesn't list the agent. Launch it with
`meridian -a NAME` or `meridian spawn -a NAME`. `meridian mars agents show NAME` shows the fields,
skills and added instructions that come out of all layers.

## What a Caller Sees

A caller chooses from `meridian spawn subagents`, which prints each agent in its own resolved `subagents`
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
task goes in each model's `when` note, the indented lines.

The `subagents:` list is advice: `meridian spawn subagents --all` shows every installed
agent. `model-invocable: false` keeps an agent out of a caller's list even if named in `subagents:`;
`meridian spawn subagents --all`, asking for it by name (`meridian spawn subagents NAME`), and
`-a NAME` still show or launch it.

## What Meridian Adds

Behind the body and the loaded skills, Meridian appends working rules, its command and guide briefing,
directories, and (in a spawn) a first message telling the agent its last message is its report. Don't
repeat any of this in a body or a skill: say what to delegate, what to pass, and what the report holds
only where it differs from the default.

- **`standing-context: false`** omits the instruction to run `meridian standing`, for an agent that is
  to judge without the project's standing orders and the goal of the work.
- **Spawning:** an agent may start spawns if it is a lead or its resolved `subagents` list isn't empty,
  unless `harness-overrides.meridian-cli.capabilities.spawn` says otherwise. `mode: primary` makes it a
  lead and `mode: subagent` a worker, however it is launched. Without `mode`, it is a lead in a chat and
  a worker in a spawn.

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

For permissions and tool rules, `meridian spawn --dry-run` shows which rules the chosen harness can't
be held to, and `meridian skills escalation__meridian` covers how refusals work.

### `ask` Rules by Harness

A profile's `ask` rule stays a question in an open agent where the harness supports it, and becomes
a denial where it doesn't (the start warns when it does). In a spawn, a question waits while a
person is attached (`meridian attach`); with nobody attached for 5 seconds it is declined.

- **Claude:** `ask` holds in `open` mode (native `permissions.ask` for tools, Meridian's hook for
  commands).
- **OpenCode:** `ask` holds in `open` mode, except a project's saved "Always allow" approvals
  override `ask` (only `deny` runs before them); the start notes this.
- **Codex and `agy`:** neither supports a per-launch `ask` rule in `open` mode, so Meridian turns
  `ask` into `deny` and warns.
- **Pi:** has no tool rules; the start warns that profile rules aren't enforced.
