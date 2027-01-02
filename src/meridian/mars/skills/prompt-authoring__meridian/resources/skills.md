# Skills

A skill is a folder: `SKILL.md`, with frontmatter and the text that loads, plus optional
`resources/`, `scripts/`, and `assets/`. Mars's skill compilation reference
(`config/skill-compilation.md` in the docs folder `meridian mars -h` prints) has every field and
how each harness receives it; this covers what the schema doesn't show.

## The Folder

`name` and `description` are required once a `SKILL.md` has frontmatter (a body-only
file with no frontmatter reads with a warning and stays model- and user-invocable).
Keep the folder name equal to `name`: Mars installs under the folder name but lists
the frontmatter name, so a mismatch gives one skill two names.

Write resource references relative to the skill (`resources/x.md`). A loaded skill
arrives with a line naming its installed folder, and the agent opens resources from
there; nothing beyond `SKILL.md` loads until the agent opens it. Keep `SKILL.md` to what
every activation needs, move depth into resources, and give each resource a line saying
when to open it.

## How a Skill Reaches an Agent

- **`skills.load`** in a profile (or a flat `skills:` list) inlines the full text for
  that agent under `# Skill: /NAME`, whatever its `model-invocable`. Two
  cases get an end-of-body `"Load these skills before starting..."` line instead: built
  plugins other than `agy`'s, and, in an interactive `agy` session, a personal or
  Meridian-supplied skill that a project's agent loads (`resources/agents.md` § Per-Harness
  Differences). Under
  `experimental.skill_delivery = "named"`, Meridian instead gives one line per loaded
  skill naming `/NAME` and the path to its `SKILL.md`.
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
  skill off the harness's list when no agent needs it there — not as an access-control
  boundary, because a harness has one shared list across agents (so an `available` entry,
  or a `load` in an agent with a native file there, keeps it discoverable by all agents
  on that harness; OpenCode, Pi, and `agy` cannot hide it at all).
- **`user-invocable`** (default `true`) lets the human run `/NAME`; Claude honors
  `false` and `agy` lowers it to `disable-slash-command: true` (other harnesses ignore
  it).

Every model-invocable skill costs its description on every turn of every session, so
keep that pool small. The description is what an agent reads to decide whether to load
the skill: open with the situation that calls for it ("Use when ...", "Load when ...").

## Types

`metadata.type` controls section order and the line printed above a loaded skill's group
— not whether the skill is always loaded (a top-level `type:` is a removed key in
schema v1):

| `type` | Line printed | Typical role |
|---|---|---|
| `principle` | "Override other guidance when loaded." | thinking guidance |
| `guardrail` | "Load before acting in sensitive areas." | safety boundaries |
| `mode-shift` | "Change how you operate when loaded." | on-demand shifts in activity |
| `checkpoint` | "Load at decision points to verify before continuing." | phase gates |
| `method` | "Working method to follow while loaded; principles override it." | ad-hoc procedures and scaffolds for current models |
| `reference` (default) | none | operational how-to |

Principles come first, then guardrails, then `mode-shift`, `checkpoint`, and `method`,
then `reference` and any other value. Any other value is accepted, gets a bare heading,
and sorts with `reference`. Pick the type whose line holds for the skill.
(`metadata.mode: primary` is only for Meridian's own built-in skills, to show their
trigger to primary/lead sessions only.)

## Other Behavior

- A skill carries no tool policy: schema v1 removed `tools`, `allowed-tools` and
  `disallowed-tools` from skills, so restrict tools in the profile.
- `variants/HARNESS/SKILL.md` replaces the body for that harness across Meridian's
  inlined prompt, native copies, and built plugins; frontmatter always comes from the
  base file. Model-level variant folders are ignored.
- A project skill with a package skill's name replaces it, and sync warns that it
  shadows it. When two packages ship one name, Mars installs one and warns about the
  other; `rename` one to keep both, and agents' `skills:` references follow the rename.
- Meridian's own `NAME__meridian` skills ship with the CLI. Agents reach them through
  Meridian's trigger list and `meridian skills NAME`, or directly via `skills.load` or
  `--skills NAME` (declare `uses-providers = ["meridian"]` in `[package]`); don't put
  them in `skills.available`, because Mars does not project provided skills into
  harness skill directories.
