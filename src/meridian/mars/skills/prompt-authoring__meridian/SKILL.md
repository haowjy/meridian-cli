---
name: prompt-authoring__meridian
description: Load when writing, reviewing, or explaining Meridian or Mars agent profiles, skills, plugins, or harness compilation.
metadata:
  mode: primary
---

# Prompt Authoring

An agent is one markdown file: YAML frontmatter for routing and policy, then the body,
which becomes its system prompt. A skill is a folder whose `SKILL.md` holds frontmatter
and the text that loads. Mars compiles both into `.mars/`, and Meridian launches from
there (except `agy`, which launches native `.agy/agents/NAME.md` by default when
`harness.agy.custom_agent = true`). Edit the source, not `.mars/` or the copies sync
writes into harness directories (`.claude/skills/`, `.pi/skills/`, `.agy/`, ...): edited
copies stay diverged from later Mars updates until a package update, `--force` or
`repair` replaces them (Mars saves your copy under `.mars/conflicts/` first).

## The Loop

1. **Edit the source.** A project's own items are `.mars-src/agents/NAME.md` and
   `.mars-src/skills/NAME/SKILL.md`, committed with the project; a package keeps them in
   `agents/` and `skills/` at its root. Keep the file or folder name equal to the
   frontmatter `name`. With no `mars.toml` yet, run `meridian mars init`. Link each
   harness whose skill directory should receive skills with `meridian mars link .claude`.
   Linked targets also limit which harnesses can launch (`resources/models.md`).
   Name an agent in the text by its name in backticks (`explorer`), not `@explorer`:
   Claude Code loads the file a bare `@path` names in a skill or `AGENTS.md`.
2. **Check.** Run `meridian mars validate` in a project or `meridian mars check` in a
   package root (inside a Meridian session, pass `--root <dir>` to `validate`, `check`,
   and `build plugin` so they target that package rather than the outer project). Both
   write nothing and fail on what would stop a sync: an invalid field value, a malformed
   `models` list, a skill without a `description`, or unparseable YAML. `meridian mars
   check` also flags stale `[plugin]` output (rebuild with `meridian mars build plugin`;
   see `publishing.md` in the docs folder `meridian mars -h` prints). A description
   containing `: ` must be quoted.
3. **Sync.** `meridian mars sync` installs into `.mars/` and copies skills into linked
   harness directories. Use it rather than bare `mars sync`, which also writes
   harness-native agent copies that compete with Meridian's routing.
4. **Preview.** `meridian spawn -a NAME --dry-run -p "TASK"` prints the harness command
   and a `Permissions:` report for the harness the model routes to;
   `meridian -a NAME --dry-run` previews a primary launch. Only Codex puts the whole
   composed system prompt in the printed command: Claude and Pi read it from a file the
   dry run doesn't write, and `agy` uses `--agent NAME` (reading `.agy/agents/NAME.md`,
   with headless spawns carrying composed skills and guidance in the first user message).
   To read the composed prompt directly, preview with a Codex model (`-m`). Read the
   prompt as the agent will: the body, the loaded skills, what Meridian added, and every
   rule reported `partial` or `unsupported`. Try a skill on an existing agent with
   `--skills NAME`.
5. **Run it.** Give the agent one real task on a cheap model and read what it does; a
   prompt that reads well can still steer badly.

## Resources

- `resources/agents.md`: writing or reviewing a profile: what callers see, what Meridian
  adds to the prompt, what reaches a spawn, and what each harness enforces.
- `resources/skills.md`: writing or reviewing a skill: the folder, how it reaches an
  agent, invocability, and types.
- `resources/models.md`: choosing an agent's models, writing its `models` list and `when`
  notes, or a launch that finds no usable model.

These cover the formats and how Meridian and Mars treat them. If a prompt-writing skill
is available, load it for the craft of the text itself.
