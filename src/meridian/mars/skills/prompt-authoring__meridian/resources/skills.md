# Skills

A skill is a folder: `SKILL.md`, with frontmatter and the text that loads, plus optional
`resources/`, `scripts/`, and `assets/`. Mars's skill compilation reference
(`config/skill-compilation.md` in the docs folder `meridian mars -h` prints) has every field and
how each harness receives it; this covers what the schema doesn't show.

## The Folder

`name` and `description` are required once a `SKILL.md` has frontmatter. Keep the folder
name equal to `name`: Mars installs under the folder name but lists the frontmatter
name, so a mismatch gives one skill two names.

Write resource references relative to the skill (`resources/x.md`). A loaded skill
arrives with a line naming its installed folder, and the agent opens resources from
there; nothing beyond `SKILL.md` loads until the agent opens it. Keep `SKILL.md` to what
every activation needs, move depth into resources, and give each resource a line saying
when to open it.

## How a Skill Reaches an Agent

- **`skills.load`** in a profile (or a flat `skills:` list) puts the full text in that
  agent's system prompt on Claude, Codex, OpenCode, and Pi, whatever its
  `model-invocable`. On `agy`, a headless spawn gets loaded skills in full in its first
  user message; an interactive session, like a built plugin (`mars build plugin`, see
  `publishing.md` in the docs folder `meridian mars -h` prints), gets an end-of-body
  `"Load these skills before starting..."` line naming them (plus Claude's
  subagent-only `skills:` preload in Claude plugin trees).
- **`--skills NAME`** on a launch does the same for that run. A caller learns what it can
  attach from the agent's description.
- **`skills.available`** lists the name under `# Available Skills`,
  grouped by type, for the agent to load itself through the harness's skill tool.
- **The harness's own list** offers every model-invocable skill in its skill directory to
  any model running there. `meridian mars sync` fills that directory only for linked
  targets (`meridian mars link .claude`). Without a linked target for the running
  harness, the harness has no copy, and an `available` skill is a name its skill tool
  reports unknown.
- **`model-invocable: false`** is for a skill only some agents should have: the agents that
  list it get it, by `load` or `available`, and `--skills` still delivers it. It takes the
  skill off the harness's list when no agent needs it there. That list is shared by every
  agent in the harness, so an `available` entry, or a `load` in an agent that also has a
  native file there (`.claude/agents/`), keeps the skill on it for all of them.
  OpenCode and `agy` cannot hide a skill from the model (`model-invocable: false` is
  dropped).
- **`user-invocable`** (default `true`) lets the human run `/NAME`; Claude honors
  `false` and `agy` lowers it to `disable-slash-command: true`.

Every model-invocable skill costs its description on every turn of every session, so
keep that pool small. The description is what an agent reads to decide whether to load
the skill: open with the situation that calls for it ("Use when ...", "Load when ...").

A loaded skill is headed `# Skill: /NAME` with a line saying its text is already loaded,
so a body can tell the agent to follow `/NAME` even when the harness's list omits it.
Under the experimental `experimental.skill_delivery = "named"` setting, Meridian instead
gives one line per loaded skill naming `/NAME` and the path to its `SKILL.md`, under the
same type headers.

## Types

`metadata.type` places a loaded skill and prints a line above its group (a top-level
`type:` is a removed key in schema v1):

| `type` | Line printed | Use for |
|---|---|---|
| `principle` | "Override other guidance when loaded." | always-loaded thinking guidance |
| `guardrail` | "Load before acting in sensitive areas." | always-loaded safety boundaries |
| `mode-shift` | "Change how you operate when loaded." | on-demand shifts in activity |
| `checkpoint` | "Load at decision points to verify before continuing." | phase gates |
| `reference` (default) | none | operational how-to |

Principles come first, then guardrails, then everything else. Any other value is
accepted, gets a bare heading, and sorts with `reference`. Pick the type whose line holds
for the skill.

## Other Behavior

- A skill carries no tool policy: schema v1 removed `tools`, `allowed-tools` and
  `disallowed-tools` from skills, so restrict tools in the profile.
- `variants/HARNESS/SKILL.md` replaces the body on one harness; frontmatter always
  comes from the base file. Model-level variant folders are ignored.
- A project skill with a package skill's name replaces it, and sync warns that it
  shadows it. When two packages ship one name, Mars installs one and warns about the
  other; `rename` one to keep both, and agents' `skills:` references follow the rename.
- Meridian's own `NAME__meridian` skills ship with the CLI. Agents reach them through
  Meridian's trigger list and `meridian skills NAME`, or directly via `skills.load` or
  `--skills NAME` (declare `uses-providers = ["meridian"]` in `[package]`); don't put
  them in `skills.available`, because Mars does not project provided skills into
  harness skill directories.

If a prompt-writing skill is available, load it for how to design the skill itself.
