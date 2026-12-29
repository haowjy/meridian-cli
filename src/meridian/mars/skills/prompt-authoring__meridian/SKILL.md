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
there (for harness-specific differences such as `agy` and built plugins, see the table
in `resources/agents.md`). Edit the source, not `.mars/` or the copies sync
writes into harness directories (`.claude/skills/`, `.pi/skills/`, `.agy/`, ...): edited
copies stay diverged from later Mars updates until a package update, `--force` or
`repair` replaces them (Mars saves your copy under `.mars/conflicts/` first).

## The Loop

1. **Edit the source.** A project's own items are `.mars-src/agents/NAME.md` and
   `.mars-src/skills/NAME/SKILL.md`, committed with the project; a package keeps them in
   `agents/` and `skills/` at its root. Keep the file or folder name equal to the
   frontmatter `name`. With no `mars.toml` yet, run `meridian mars init`. Link each
   harness whose skill directory should receive skills with `meridian mars link claude,codex`.
   Linked targets also limit which harnesses can launch (`resources/models.md`).
   Name an agent in the text by its name in backticks (`explorer`), not `@explorer`:
   Claude Code loads the file a bare `@path` names in a skill or `AGENTS.md`.
2. **Check.** Run `meridian mars validate` in a project or `meridian mars check` in a
   package root. Both write nothing and fail on what would stop a sync: an invalid field
   value, a malformed `models` list, a skill with frontmatter missing `name` or
   `description` (body-only skills with no frontmatter read with a warning), or
   unparseable YAML. `meridian mars check` also flags stale `[plugin]` output (rebuild
   with `meridian mars build plugin`; see `publishing.md` in the docs folder
   `meridian mars -h` prints). `meridian mars` acts on the nearest `mars.toml` from your
   shell's directory up, so `cd` into another package to work on it, or pass
   `--root <dir>`. A description containing `: ` must be quoted.
3. **Sync.** `meridian mars sync` installs into `.mars/` and copies skills into linked
   harness directories. Use it rather than bare `mars sync`, which also writes
   harness-native agent copies that compete with Meridian's routing.
4. **Preview.** `meridian spawn -a NAME --dry-run -p "TASK"` prints the harness command
   and a `Permissions:` report for the harness the model routes to;
   `meridian -a NAME --dry-run` previews a primary launch. Only Codex's preview prints the
   whole composed system prompt, in the requests under the command; Claude, OpenCode, and
   Pi read it from a file or config the dry run doesn't show (`resources/agents.md` §
   Per-Harness Differences). To read the composed prompt directly, preview with a Codex
   model (`-m`): `baseInstructions` is the profile, `developerInstructions` the rest. Read the
   prompt as the agent will: the body, the loaded skills, what Meridian added, and every
   rule reported `partial` or `unsupported`. Try a skill on an existing agent with
   `--skills NAME`.
5. **Verify behavior.** A dry run checks wiring, not steering. When you test the prompt
   on a real task (following your craft skill on when to run a test and which model to
   use), read the transcript to see what the agent actually did.

## Resources

- `resources/agents.md`: writing or reviewing a profile: what callers see, what Meridian
  adds to the prompt, what reaches a spawn, and what each harness enforces.
- `resources/skills.md`: writing or reviewing a skill: the folder, how it reaches an
  agent, invocability, and types.
- `resources/models.md`: choosing an agent's models, writing its `models` list and `when`
  notes, or a launch that finds no usable model.

These cover the formats and how Meridian and Mars treat them. If a prompt-writing skill
is available, load it for the craft of the text itself.
