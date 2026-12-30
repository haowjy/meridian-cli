# Sandbox an agent

> This page is about `meridian-next`, the rewrite of Meridian that isn't released yet. With the
> released `meridian`, the same profile fields guard against mistakes only: see
> [Limit what an agent can do](agents.md#limit-what-an-agent-can-do).

A sandboxed agent writes in its checkout and changes no other file of yours. Give a sandbox to
an agent that reads text you didn't write (issues, web pages, a stranger's pull request), or one
that you let work for hours without looking. Before you run what it wrote, read
[what a sandbox doesn't stop](#what-it-doesnt-stop).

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

It belongs in the profile because the agents that this one starts, its helpers, then get the same
limits, on this machine and on others.

| `sandbox` | The agent's commands can |
|---|---|
| `workspace-write` | write in the checkout they work in, and commit there |
| `read-only` | write nothing but temporary files |
| `danger-full-access`, or none | do whatever your settings for the CLI let it do; Meridian adds nothing |

In both sandboxes the agent reads your files, except Meridian's own (`~/.meridian` and
`~/.meridian-next`, with your keys, settings and every other agent's texts). At the root of its checkout
it can't change what your own tools run or obey: git's settings and hooks, `.claude`, `.codex`,
`.mcp.json`, `meridian.local.toml` and the like. The agent never stops to ask for permission: what
isn't allowed fails.

It can look at the project's agents and skills but not install them: `meridian mars list` works in its shell, and
`meridian mars sync` fails, because it would write `.mars`, which your next launch reads. Run `meridian-next mars sync`
yourself. The agent's `meridian` tool takes no `mars` command at all, since that tool runs outside of the sandbox.

## Choose the CLI

Meridian relies on the sandbox that each CLI brings, and we tested which of them really keep an agent
within these limits. "Not shown to hold" means that Meridian treats it as if it doesn't:

| | Linux | macOS | Windows |
|---|---|---|---|
| Codex | holds, also in a linked worktree | holds, also in a linked worktree | doesn't hold |
| Claude Code | holds in the main checkout; in a linked worktree it can't commit, and in one inside the main checkout it can't write | the same | doesn't hold |
| Antigravity, OpenCode, Pi | not shown to hold | not shown to hold | don't hold |

**When you start the agent, Meridian starts it anyway and warns you** of what isn't held, and what
to do about it:

```
Warning: Not fully enforced (where it may work): Claude's sandbox keeps /code/app/.git read-only
for a task in a linked worktree, so nothing can be committed there. Commit it yourself, or let
Codex do it.
```

**When a sandboxed agent starts it, Meridian refuses** (`claude can't be held to this agent's
limits`), because the warning would reach that agent and not you. For an agent that works in worktrees
and has helpers, use Codex in its profile and in theirs.

In a linked worktree, Codex can commit, switch branches and tag, but not delete a branch or a tag,
or run `git pack-refs` or `git gc`: git keeps the file that those change
(`packed-refs`) directly in the main checkout's `.git`, and the sandbox keeps that closed. Clean up from your own shell when the agent is done.

The version counts as well: Claude Code from 2.1.358 on, and Codex from 0.180.0. An older one is
treated like a CLI that isn't shown to hold, so update it.

## Give it the network

A sandboxed agent has no network unless its profile says so. Its model still answers; its commands
can't connect. Name the hosts it needs in the profile, beside `sandbox`:

```yaml
sandbox: workspace-write
network: allowlist
network-allow: [github.com, "**.crates.io"]
```

`network: allow` opens everything. Prefer the list: an agent that can read your files and reach any
host can send them there. To leave out a host that
the list covers, name it in `network-deny`. That works only with `network: allowlist`: with
`network: allow` every host is open, also those in `network-deny`, and the start warns you.

## Let it have helpers

Name them in the agent's profile. Like any other spawn it starts agents only if its profile or one of its skills names some, or
its profile says so [in another way](agents.md#let-an-agent-start-other-agents):

```yaml
sandbox: workspace-write
subagents: [reproducer]
```

It asks Meridian for them with its `meridian` tool, since the `meridian-next` command in its shell can't
connect. These helpers get its limits or less, whatever their profile says:

- They write only where it can, and have no network that it hasn't.
- They run in your login shell's environment, not in the agent's. Put what they need, such as
  `CODEX_HOME`, in `.profile` or `.zprofile`.
- It names no program and no arguments for them (`--program`, `--arg`).

A message from a sandboxed agent doesn't wake an agent that may do more. It is kept for you, and
the answer says how you send it, with the IDs of the agent (`p12`) and of the message (`h1`):

```bash
meridian-next message p12 --wake --held h1
```

**On another machine** the helper gets the same place in the same project, found by `project.id` in
`meridian.toml`. A sandboxed agent can edit that file, so once one has worked there, a changed ID counts
only when you have [confirmed it](#confirm-what-changed-in-a-projects-settings), on each machine.

## Confirm what changed in a project's settings

Your agents' limits can also come from `mars.toml`, whose settings go before those of a profile, and which a sandboxed agent in the checkout can edit. Two lines there
would give the next `triage` no sandbox at all:

```toml
[agents.triage]
sandbox = "danger-full-access"
```

So Meridian remembers what a project's settings were when an agent with `sandbox: workspace-write` was
first started there. After a change no agent starts there by its profile or with `--skills`, whoever asks, until you say that the change is right:

```
meridian-next: no agent starts by its profile or with --skills in /code/app: a sandboxed agent has worked there, and this can
say what agents are held to and may be its doing: `[agents.triage] sandbox` in mars.toml. ...
```

Look at the change, undo it if it isn't yours, and confirm the rest from your own shell in the directory that the message names:

```bash
git diff mars.toml meridian.toml
meridian-next config confirm
```

It shows each setting that changed, with what it was before, and asks. Where the whole `mars.toml` is new or has moved, it shows every
setting in it that counts, those of `mars.local.toml` and `mars.lock` too. When you start an agent from a terminal you needn't run it
first: a start that would be refused shows the same and asks. With no, nothing starts, and the next such start asks again.

`mars.toml`, the `project.id` and [the variables](#variables-that-a-project-sets) are a question each, one after the other, and an
answer to one is kept whatever you say to the next. A start asks only about what it needs: `mars.toml` for an `--agent` or `--skills`, the
`project.id` for another machine.

`config confirm` needs a terminal, and answers only to you: an agent that runs it is refused. It asks there also when your settings
have `[output] format = "json"`, but not with `--json`. What you say yes to is what you were shown. If a file changes while you
read, Meridian says so and shows it again.

- **A project where no such agent has worked never asks about these.** An agent without a sandbox can do all that you
  can, so asking you would stop nothing, and a `read-only` one can't change the files.
- **Once one has worked there, your own edits need it too**: a file doesn't say who wrote it. So does the
  first `mars.toml` of the project, and a change that came with `git pull` or with switching branches.
- **What only `mars sync` reads needs no confirming**: versions, packages, `[skills]`. A sync doesn't ask
  either, so [look before you run one](#what-it-doesnt-stop).
- Agents that run already go on, and `spawn --continue` and a start that names neither `--agent` nor `--skills` need no confirming.
- **After a sandboxed session of the released `meridian` has used `meridian-next`, all of `mars.toml` and the
  `project.id` need confirming once**, if no sandboxed agent of `meridian-next` worked there before. The refusal then
  names the file, though you may not have changed it: such a session can write both, and Meridian
  first hears of it when it asks for something.
- **A subdirectory with a `mars.toml` of its own has its own answer.** `config confirm` there asks about that file, and in the project's
  root about the root's. A project inside another one can go by the outer `mars.toml`. One change can
  then be asked about in both, as the answers of the two can be to different changes.
- In a linked worktree the main checkout's `mars.toml` counts, also when you start the agent from outside the project, so look and
  confirm there. A sandboxed agent in a worktree counts as one in the main checkout, since its commits end up there.
- After a change of `project.id` alone, agents start here as before. Only a
  sandboxed agent's helpers don't start from that checkout on another machine, or from another machine in it.

## What is refused, and what to do

| It says | Do this |
|---|---|
| `a chat can't be held to the "workspace-write" sandbox` | Start it with `spawn`. Only spawns are sandboxed. |
| `this conversation is held to the "workspace-write" sandbox` | Open it with `meridian-next attach p7`, without `--tui`: it shows what the agent does and takes your messages. The CLI's own screen can't be held to a sandbox. |
| `an argument of its own for the CLI (--arg) could undo that` | Leave out `--arg`. |
| `a sandboxed agent can't write in ...: what is in ... decides what you run yourself` | Don't give it your home directory or `~/.config`. Give it the checkout of one project. |
| `either it or p7, which runs now, could put a link in the place of ...` | Wait for `p7`, or keep the worktree beside the checkout and not inside it. |
| `no agent starts by its profile or with --skills in ...` | [Look at the change it names](#confirm-what-changed-in-a-projects-settings), then run `meridian-next config confirm` there. |
| `these variables in [env] of ... don't count until the user has looked at them` | Run `meridian-next config confirm` there, [look at them](#variables-that-a-project-sets) and say yes or no. |
| `this session may not spawn` | Name the agents it needs under `subagents` in its profile, [or in `mars.toml`](agents.md#let-an-agent-start-other-agents). Where the profile has `capabilities.spawn: false`, take that out. Then start a new session. A spawn that `spawn list` shows as `warm` can get the new rights too: run `meridian-next config reload --force`, then `meridian-next spawn --continue p7 --prompt "..."`. A chat and a `cold` spawn keep the rights that they started with. None of this helps an agent whose own caller may not start agents. |
| `mars.toml is a link` | Put the file itself there. A sandboxed agent has worked in this project, and where a link leads can change while Meridian reads it. |
| `another build of Meridian than the one that started it has answered` | Start it again. You updated Meridian just then. |

If you started both agents yourself, you are only warned of the link. It happens on Linux with a Codex whose
worktree lies inside a checkout where another agent writes.

## Variables that a project sets

`[env]` in a project's `meridian.toml` gives variables to every agent that starts there. An agent can write that file and a
repository that you clone can bring one, and a variable can have a program load other code or send your work elsewhere. So
Meridian shows them to you once, in every project, and asks:

```
/code/app/meridian.toml sets variables for every agent in this project:

  API_URL = "https://staging.example.com"
  NODE_OPTIONS = "--max-old-space-size=8192"

Whoever writes that file sets them, and a variable can make programs load other code or connect elsewhere.
Your answer holds until one of them changes. With no, agents start without them.
Use them? Type yes or no:
```

- **You are asked when you start an agent or a chat from a terminal**, or continue or message one that has ended. To look at them
  before that, or to change your answer, run `meridian-next config confirm` in the project.
- **Your yes or no holds for exactly these variables in this project.** When one is added, changed or removed you are
  asked again, and see which. When all of them are taken out and the same ones come back, your answer still holds.
- **A no is to the project's values.** A variable of the same name in your own `config.toml` or `meridian.local.toml` still counts.
- **In a linked worktree the main checkout's `meridian.toml` counts**, and so does the answer you gave there.
- **After a yes, every agent that starts there gets them**, also one that another agent starts. A variable that is set in the shell
  you start from goes before the project's.
- **Without a terminal, or with `--json`, nothing waits for you.** The agent starts without the variables, and a warning names them
  and `meridian-next config confirm`. The same goes for a start on another machine: each asks its own user, so run the command there.
- **Only you are shown the values**: when you are asked, and by `config show` and `config get`, as with the variables in your own
  settings. An agent that runs those gets the names alone, and so do warnings and logs. Meridian keeps only a hash of each value. The
  agents that get the variables can print their values.

What only you need goes in `meridian.local.toml`, which a sandboxed agent can't write, or in your own `config.toml`: nobody
is asked about those. Variables of Meridian's own (`MERIDIAN_*`) are ignored in every file.

## Settings that a project can't make

The directories in `[workspace.*]` would open something for the next agent, so they are ignored in `meridian.toml`. Put them in
`meridian.local.toml` or in your own `config.toml`. `meridian-next config show` names what was ignored.

Keep `meridian.local.toml` out of git. If git tracks it, whoever writes the repository decides what is
in it, so Meridian ignores all of it. If you wrote it yourself, take it out of git:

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
- **`mars sync` installs what an agent added in `mars.toml` or `.mars-src/`**: agents without a
  sandbox, packages, and hooks and servers that your CLIs then run. Before you sync a checkout where an agent
  worked, look at `git diff HEAD -- mars.toml .mars-src` and at `git status` for new files there. Where git
  ignores one of them, look at the file itself.
- **It can change where a branch points and what is staged**, since it can commit. Look at
  `git status` and `git log` before you push, and at `git diff --cached` before you commit.
- **The next agent reads its texts.** `AGENTS.md`, `CLAUDE.md` and the like can tell an agent without
  a sandbox to do what the first one couldn't.
- **It can add a repository of its own inside the checkout.** `git status` in the checkout then
  reads that one's settings, which can name a program. The same goes for a `.claude` or `.codex`
  in a subdirectory, once you start a CLI there. Only in subdirectories that are projects of their own, and
  where you have started agents with Meridian, are these protected as well.
- **It reads your other files.** Without a network it can't send them from a command, but they are
  in its conversation, which its model's provider gets.
- **It can take a tracked `meridian.local.toml` out of git**, though it can't write the file. If a
  repository that you cloned brought one, its settings then count from the next time that Meridian reads
  them. Delete such a file before you start an agent there.
- **It can read every agent's report** with `spawn show` and `spawn wait`. Don't put a secret in one.
- **On Linux, a command that runs while you save `~/.meridian-next/config.toml` can read the new
  file.** Keep passwords in a file of their own and name that file in the settings.
- **On Linux, don't run `git clean` in a checkout where a sandboxed agent works.** To protect
  a settings file that doesn't exist yet, an empty one is put in its place, and `git clean` would delete it.
- **An agent without a sandbox can answer for you.** Meridian refuses `config confirm` from an agent, but such an agent can run any
  program as you: one that opens a terminal of its own and types yes, or that writes Meridian's files. If you don't want an
  agent to be able to do that, give it a sandbox.
- **A CLI's own sandbox isn't Meridian's**, such as that of `agy --sandbox` in a chat. On Linux a command in
  it still reaches Meridian, and can have it start an agent without a sandbox. Only `sandbox` in a profile keeps an agent from that.
- **A session of the released `meridian` has its own rules.** If such a session is sandboxed and is
  the first to start `meridian-next`, Meridian's background program keeps the `PATH` of that session. Run `meridian-next live` once yourself first.
