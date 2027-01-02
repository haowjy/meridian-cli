# Prompt Authoring

An agent is one markdown file: YAML frontmatter for routing and policy, then the body, which becomes
its system prompt. A skill is a folder whose `SKILL.md` holds frontmatter and the text that
loads. Mars compiles both into `.mars/`, and Meridian launches from there. Edit the source, not
`.mars/` or the copies that a sync writes into harness directories (`.claude/skills/`, `.pi/skills/`,
`.agy/`, ...): an edited copy stops following its source until `--force` or `repair` replaces it.

`meridian mars -h` prints the path to Mars's installed docs (`config/agent-profiles.md`,
`config/skill-compilation.md`, `config/choosing-models.md`, `config/mars-toml.md`, `agent-settings.md`
and `with-meridian.md`); read those for schema and overlay syntax.

## The Loop

1. **Edit the source.** A project's own items are `.mars-src/agents/NAME.md` and
   `.mars-src/skills/NAME/SKILL.md`, committed with the project; a package keeps them in
   `agents/` and `skills/` at its root. Keep the file or folder name equal to the
   frontmatter `name`. With no `mars.toml` yet, run `meridian mars init`. Link each
   harness whose skill directory should receive skills with `meridian mars link claude codex`.
   Linked targets also limit which harnesses can launch (`--harness` can't widen `targets`).
   Name an agent in the text by its name in backticks (`explorer`), not `@explorer`:
   Claude Code loads the file a bare `@path` names in a skill or `AGENTS.md`.
2. **Check.** Run `meridian mars validate` in a project or `meridian mars check` in a
   package root. Both write nothing and fail on what would stop a sync, such as an invalid field
   value or YAML that can't be read. `check --verbose` also names each field that some harness
   drops. `meridian mars` acts on the nearest `mars.toml` from your shell's directory up, so `cd`
   into another package to work on it, or pass `--root <dir>`. A description containing `: ` must be quoted.
3. **Sync.** `meridian mars sync` installs into `.mars/` and copies skills into linked
   harness directories.
4. **Preview.** `meridian spawn -a NAME --dry-run -p "TASK"` starts nothing. It prints the model, harness, effort and
   approval mode, the harness command, and each rule of the profile that this harness can't be held to. `--json` has the first
   message whole. `meridian -a NAME --dry-run` previews a chat. To read the whole system prompt, start the agent
   on a short task: for Claude the file is the one after `--append-system-prompt-file` in the command. Try a skill on an
   existing agent with `--skills NAME`.
5. **Verify behavior.** A dry run checks wiring, not steering. When you test the prompt on a real task, read what the
   agent did with `meridian session log <id> --tools`.

## Skills and Models in Meridian

- **Loaded skills** (`skills.load` or `--skills NAME`) arrive in full under `# Skill: NAME`, whatever
  their `model-invocable`. Keep `SKILL.md` to what every activation needs and link `resources/` relative
  to the skill folder.
- **Meridian's own `NAME__meridian` guides** ship inside the program; Meridian tells each agent when to
  read which via `meridian skills NAME`, so a profile doesn't name them.
- **`meridian spawn subagents`** prints each model's `when` note under its agent and each alias's
  `description` once below the agents. Name tasks in `when` ("Fix rounds and polish"), not model traits;
  an on-request (`no-fallback: true`) model with no `when` doesn't show in the list at all.
- **Fallback runs before launch only**: it picks among installed, permitted harnesses and does not switch
  models after a runtime credit error. Check what can run here with `meridian spawn subagents NAME`.

## Resources

Read with `meridian skills prompt-authoring__meridian resources/agents.md`: what callers see, what
Meridian adds to the prompt, and what reaches a spawn. If a prompt-writing skill is available, load
it for the craft of the text itself.
