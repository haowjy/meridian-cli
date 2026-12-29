# Sandbox an agent

> This page is about `meridian-next`, the rewrite of Meridian that isn't released yet. With the
> released `meridian`, the same profile fields guard against mistakes only: see
> [Limit what an agent can do](agents.md#limit-what-an-agent-can-do).

A sandboxed agent works in its checkout and can't change anything else of yours. Give a sandbox to
an agent that reads text you didn't write (issues, web pages, a stranger's pull request), or one
that you let work for hours without looking.

## Start one

Set `sandbox` in the agent's profile:

```markdown
---
name: triage
description: Reads new issues and prepares a fix on a branch.
model: gpt-5.6-luna
harness: codex
sandbox: workspace-write
---

Reproduce the issue, fix it, and commit the fix.
```

```bash
meridian-next spawn --agent triage --prompt "Look at issue 41"
```

It belongs in the profile because everything that agent starts is then held to it too, on this
machine and on others.

| `sandbox` | The agent's commands can |
|---|---|
| `workspace-write` | write in the checkout they work in, and commit there |
| `read-only` | write nothing but temporary files |
| `danger-full-access`, or none | do whatever your settings for the CLI let it do; Meridian adds nothing |

In both sandboxes the agent reads your files, except Meridian's own (`~/.meridian` and
`~/.meridian-next`, with your keys, settings and every other agent's texts). It can't change what
your own tools run or obey: git's settings and hooks, `.claude`, `.codex`, `.mcp.json`,
`meridian.local.toml` and the like. Nobody is asked for approval: what isn't allowed fails.

## Choose the CLI

Only a CLI whose own sandbox was shown to hold can be trusted with this:

| | Linux | macOS | Windows |
|---|---|---|---|
| Codex | holds, also in a linked worktree | holds, also in a linked worktree | doesn't hold |
| Claude Code | holds in the main checkout; in a linked worktree it can't commit | the same | doesn't hold |
| Antigravity, OpenCode, Pi | not shown to hold | not shown to hold | don't hold |

**When you start the agent, Meridian starts it anyway and warns you** of what isn't held, and what
to do about it:

```
Warning: Not fully enforced (where it may work): Claude's sandbox keeps /code/app/.git read-only
for a task in a linked worktree, so nothing can be committed there. Commit it yourself, or let
Codex do it.
```

**When a sandboxed agent starts it, Meridian refuses** (`claude can't be held to this agent's
limits`), because nobody would read the warning. For an agent that works in worktrees and has
helpers, use Codex for all of them.

In a linked worktree, Codex can commit, switch branches and tag, but not delete a branch or a tag,
or run `git pack-refs` or `git gc`: git keeps the file for those in a directory that all worktrees
share, and the sandbox keeps that closed. Clean up from your own shell when the agent is done.

The version counts as well: Claude Code from 2.1.358 on, and Codex from 0.180.0. An older one is
treated like a CLI that isn't shown to hold, so update it.

## Give it the network

A sandboxed agent has no network unless its profile says so. Its model still answers; its commands
can't connect. Name the hosts it needs:

```yaml
sandbox: workspace-write
network: allowlist
network-allow: [github.com, "**.crates.io"]
```

`network: allow` opens everything. Prefer the list: an agent that can read your files and reach any
host can send them there. `network-deny` works only inside a list. Beside `network: allow` the
hosts that it names are open too, and the start warns you.

## Let it have helpers

A sandboxed agent talks to Meridian with its `meridian` tool; the command in its shell can't
connect. Its helpers get its limits or less, whatever their profile says:

- They write only where it can, and have no network that it hasn't.
- They run in your login shell's environment, not in the agent's. Put what they need, such as
  `CODEX_HOME`, in `.profile` or `.zprofile`.
- It names no program and no arguments for them (`--program`, `--arg`).

A message from a sandboxed agent doesn't wake an agent that may do more. It is kept for you, and
the answer says how you send it:

```bash
meridian-next message p12 --wake --held h1
```

**On another machine** the helper gets the same place in the same project, found by `project.id` in
`meridian.toml`. A sandboxed agent can edit that file, so once one has worked there, a changed ID counts
when you have [confirmed it](#confirm-what-changed-in-a-projects-settings), on each machine.

## Confirm what changed in a project's settings

Your agents' limits can come from `mars.toml`, which a sandboxed agent in the checkout can edit. Two lines there
would give the next `triage` no sandbox at all:

```toml
[agents.triage]
sandbox = "danger-full-access"
```

So Meridian remembers what a project's settings were when an agent with `sandbox: workspace-write` was
first started there. After a change no agent starts there by its profile, whoever asks, until you say that the change is right:

```
meridian-next: no agent starts by its profile in /code/app: a sandboxed agent has worked there, and this can
say what agents are held to and may be its doing: `[agents.triage] sandbox` in mars.toml. ...
```

Look at the change, undo it if it isn't yours, and confirm the rest from your own shell in that project:

```bash
git diff mars.toml meridian.toml
meridian-next config reload
```

It prints what you confirmed. An agent that runs the same command confirms nothing.

- **A project where no such agent has worked never asks.** An agent without a sandbox can do all that you
  can, so asking you would stop nothing, and a `read-only` one can't change the files.
- **Once one has worked there, your own edits need it too**: a file doesn't say who wrote it. So does the
  first `mars.toml` of the project, and a change that came with `git pull` or with switching branches.
- **What only `mars sync` reads needs nothing**: versions, packages, `[skills]`. Neither does a sync.
- What runs goes on, and so do `spawn --continue` and a start without `--agent`.
- **After a sandboxed session of the released `meridian` has used `meridian-next`, all of `mars.toml` and the
  `project.id` need it once**, if no sandboxed agent of `meridian-next` worked there before. The refusal then
  names the file, though you may not have changed it: such a session can write both, and Meridian
  first hears of it when it asks for something.
- In a linked worktree the main checkout's `mars.toml` counts, so look and confirm there. A sandboxed agent
  in a worktree counts as one in the main checkout, since its commits end up there.
- After a change of `project.id` alone, agents start here as before. Only sandboxed agents start nothing
  on or from that checkout across machines.

## What is refused, and what to do

| It says | Do this |
|---|---|
| `a chat can't be held to the "workspace-write" sandbox` | Start it with `spawn`. Only spawns are sandboxed. |
| `an argument of its own for the CLI (--arg) could undo that` | Leave out `--arg`. |
| `a sandboxed agent can't write in ...: what is in ... decides what you run yourself` | Don't give it your home directory or `~/.config`. Give it a directory further in. |
| `either it or p7, which runs now, could put a link in the place of ...` | Wait for `p7`, or keep the worktree beside the checkout and not inside it. |
| `no agent starts by its profile in ...` | [Look at the change it names](#confirm-what-changed-in-a-projects-settings), then run `meridian-next config reload` there. |
| `mars.toml is a link` | Put the file itself there. A sandboxed agent has worked in this project, and where a link leads can change while Meridian reads it. |
| `another build of Meridian than the one that started it has answered` | Start it again. You updated Meridian just then. |

You are only warned of the link when both agents are yours. It happens on Linux with a Codex whose
worktree lies inside a checkout where another agent writes.

## Settings that a project can't make

An agent can edit `meridian.toml`, so what would open something for the next agent is ignored there:
the variables in `[env]` and the directories in `[workspace.*]`. Put them in `meridian.local.toml`,
which a sandboxed agent can't write, or in your own `config.toml`. Agents that other agents start get
these variables too. `meridian-next config show` names what was ignored.

Keep `meridian.local.toml` out of git. If git tracks it, whoever writes the repository decides what is
in it, so Meridian ignores all of it. If it is yours:

```bash
git rm --cached meridian.local.toml
echo meridian.local.toml >> .gitignore
meridian-next config reload
```

## What it doesn't stop

Look at an agent's changes before you run them. A sandbox holds while the agent runs, and these
come after:

- **What it writes in the checkout is code.** Your next build or test runs it, and so does git if
  `core.hooksPath` names a directory in the checkout.
- **`mars sync` installs what an agent wrote into `mars.toml` or `.mars-src/`**: agents without a
  sandbox, packages, and hooks and servers that your CLIs then run. Before you sync a checkout where an agent
  worked, look at `git diff HEAD -- mars.toml .mars-src` and at `git status` for new files there. Where git
  ignores one of them, look at the file itself.
- **It can change where a branch points and what is staged**, since it can commit. Look at
  `git status` and `git log` before you push, and at `git diff --cached` before you commit.
- **The next agent reads its texts.** `AGENTS.md`, `CLAUDE.md` and the like can tell an agent without
  a sandbox to do what the first one couldn't.
- **It can add a repository of its own inside the checkout.** `git status` in the checkout then
  reads that one's settings, which can name a program. The same goes for a `.claude` or `.codex`
  in a subdirectory, once you start a CLI there, unless that is a project where you have started agents
  with Meridian.
- **It reads your other files.** Without a network it can't send them from a command, but they are
  in its conversation, which its model's provider gets.
- **It can take a tracked `meridian.local.toml` out of git**, though it can't write the file. If a
  repository that you cloned brought one, its settings then count from the next time that Meridian reads
  them. Delete such a file before you start an agent there.
- **It can read every agent's report** with `spawn show` and `spawn wait`. Don't put a secret in one.
- **On Linux, a command that runs while you save `~/.meridian-next/config.toml` can read the new
  file.** Keep passwords in a file of their own and name that file in the settings.
- **On Linux, don't run `git clean` in a checkout where a sandboxed agent works.** Empty files hold
  the place of settings that don't exist yet, and `git clean` would delete them.
- **A CLI's own sandbox isn't Meridian's**, such as that of `agy --sandbox` in a chat. On Linux a command in
  it still reaches Meridian, and can have it start an agent without a sandbox. Only `sandbox` in a profile
  holds that.
- **A session of the released `meridian` has its own rules.** If such a session is sandboxed and is
  the first to start `meridian-next`, the background program keeps the `PATH` of that session. Run
  `meridian-next live` once yourself first.
