# Models

A profile's `models` list names every model the agent is meant for. The first entry is the
default. Later entries are backups, tried in order when the ones before can't run. An entry
with `no-fallback: true` is on request: it runs only when a caller passes `-m`. A caller can
pass `-m` with any model, listed or not, and a model named that way never falls back.

```yaml
models:
  - {model: opus, effort: high, when: "New features and from-scratch builds."}
  - {model: sonnet, when: "Fix rounds and polish."}
  - gpt
  - {model: fable, no-fallback: true, when: "Rare full step-back review of a design."}
effort: medium
```

Here Opus is the default at high effort, Sonnet and then GPT back it up at the profile's
medium effort, and Fable runs only when asked for.

An entry is a name (an alias, or a model ID) or a mapping with `model` and any of:

- `when`: one line on which tasks to pick this model for, on this agent.
- `no-fallback: true`: on request only. Not allowed on the first entry.
- `effort`, `sandbox`, `approval`, `network`, `append-instructions`: settings that apply
  when this model runs. The first four override the profile's top-level
  value; `append-instructions` adds its text to the system prompt.

Before choosing a model, see what an agent lists now and what can run here with
`meridian spawn subagents NAME`, the aliases this project resolves with
`meridian mars models aliases`, and the models your harnesses offer with
`meridian mars models list`.
`meridian mars models prompting ALIAS` prints the briefing advice an alias carries, when it
has any.

## Writing `when`

`meridian spawn subagents` prints each `when` under its agent, so a caller reads it at the
moment it picks the model. A listed backup with no `when` still shows by name, but an
on-request model with none doesn't show there at all.

- Name the tasks, in the words a caller would use for them: "Fix rounds and polish", not
  "Fast and literal". What a model is like on any agent belongs in its alias's
  `description`, which `meridian spawn subagents` prints once, below the agents.
- Give every on-request model one. For the default and backups, write one only where the
  choice matters: interchangeable backups need none, and each note costs every caller a line.
- Make the notes on one agent distinguish its models from each other. Two that claim the
  same task leave the caller guessing.

## Backups

Fallbacks are decided per agent: a model can be a backup in one agent and on request in
another. When you add a model to an agent's list, mark it `no-fallback: true` unless the
human decided it belongs among that agent's backups. Keep the list short.

Fallback starts only when no installed, permitted harness can run the model before it.

## Older Spelling

`model:` with concrete `alias` or `model` rules in `model-policies` is the older way to write
the same list: `model` is the first entry and each rule a following one. When you edit such a
profile, convert it: a rule's `override` keys move onto its entry. A profile
that has `models` beside `model` or a concrete rule is an error.

`model-policies` remains for `model-glob` rules, which set `effort` and the like for every
matching model and never add a backup:

```yaml
model-policies:
  - match: {model-glob: "gpt-*"}
    override: {effort: high}
```

A package whose profiles use `models` needs `requires-mars = ">=0.42.0"` (`>=0.52.0` with
`append-instructions`) under `[package]` in its `mars.toml`.

## Which Harnesses Can Run It

`targets` in `mars.toml` also decides which harnesses a launch may use.
`targets = [".claude"]` allows only Claude: a Pi or Codex model fails even when
that harness is installed and logged in. The error names each resolved id and the
harness that was tried. Link it (`meridian mars link .pi`) to allow it; `--harness`
can't widen the list. With no `targets`, routing picks among installed harnesses. A model
family is not a harness: an Anthropic model may still run through an enabled OpenCode
route.

The harness decides what the profile's permissions are worth (`resources/agents.md`). A
child that a sandboxed lead spawns on OpenCode, Pi, or `agy` is refused, because
Meridian counts those harnesses as unsandboxed and online.

Fallback chooses a route before launch. It does not promise credits, and it does not
switch models after a runtime credit error.

## Changing an Installed Agent's Model

Write an `[agents.NAME]` table in `mars.toml`, or in `mars.local.toml` for this machine
only, rather than copying the profile:

```toml
[settings]
min_mars_version = "0.42.0"

[agents.reviewer]
models = ["...", {model = "fable", no-fallback = true, when = "Rare full step-back review."}]
```

`"..."` stands for the package's list, with any changes from `~/.mars/config.toml`, so the
agent keeps following its package; a list without it replaces that one. `model = "sonnet"`
instead moves Sonnet to the front and keeps the old default as the first backup. An entry
with no `when` keeps the package's.

`[models.ALIAS]` defines or pins an alias and can carry its `description`, `note` and
`prompting`. Confirm the result with `meridian spawn subagents NAME`, or with the dry run,
which prints the chosen model and harness.
