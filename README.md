# meridian-cli

Let coding harnesses call each other. meridian-cli lets agents running in Claude Code, Codex CLI, and OpenCode spawn named specialist agents in the other harnesses, each with the model, cost, and tool environment you configured.

It is for people who already use more than one AI coding CLI and want one team of agents instead of separate chat sessions.

> **Early development.** meridian-cli is not stable. Expect breaking changes in any release. If you need a stable workflow, this project is not ready for you yet.

## Why

Good agentic coding is an allocation problem. Some tasks need the strongest model you have; some need cheap, parallel throughput; some need a specific harness feature such as sandboxing, tool behavior, context handling, or integrations.

Without meridian-cli, those choices are trapped inside separate CLIs. Switching harnesses means manually copying context between sessions and hoping the next agent understands what happened.

meridian-cli turns that handoff into a command. A caller can delegate to a named specialist, pass only the context that agent needs, and pick up the result from disk. Use the expensive model where judgment matters, use cheaper agents where throughput matters, and keep every agent inside the harness that fits the job.

## One Harness Can Call Another

> **Demo placeholder:** add a short terminal recording or screenshot here showing one coding harness spawning an agent in another harness, then collecting the result with `meridian spawn wait` or `meridian spawn show`.

## Install

```bash
uv tool install meridian-cli
```

The package is `meridian-cli`; the command it installs is `meridian`.

<details>
<summary>Other methods</summary>

```bash
pipx install meridian-cli
pip install meridian-cli
```

From source:

```bash
git clone https://github.com/haowjy/meridian-cli.git
cd meridian-cli
uv tool install --force . --no-cache --reinstall
```

A checkout install compiles the `meridian-sync` Rust crate; maturin fetches a Rust toolchain
if none is installed.

</details>

You need at least one harness installed: [Claude Code](https://docs.anthropic.com/en/docs/claude-code), [Codex CLI](https://github.com/openai/codex), [OpenCode](https://opencode.ai) or Pi.

## Set Up a Project

`meridian init` by itself only bootstraps meridian-cli project config:

```bash
meridian init
```

To initialize Mars package content in the same step, use setup flags:

```bash
meridian init --add haowjy/meridian-dev-workflow --link .claude
```

For first-run onboarding, bootstrap can do setup + launch in one command:

```bash
meridian bootstrap --add haowjy/meridian-dev-workflow --link .claude
```

`--add` / `--link` setup flags cannot be combined with `--dry-run`.

## Usage

Launch an interactive session:

```bash
meridian
```

Or spawn agents directly:

```bash
# Code on Codex, review on Claude
meridian spawn -a coder -p "Add rate limiting to the API endpoints"
meridian spawn wait p1    # use the ID printed by the coder launch
meridian spawn -a reviewer --from p1 -p "Review the rate limiting implementation"
meridian spawn wait p2    # use the ID printed by the reviewer launch
```

Agents route to their configured model and harness automatically. Each spawn gets a fresh context window with only the context it needs.

## Uninstalling

`uv tool uninstall meridian-cli` removes only the command. Meridian can also leave a sync
service, Codex rule files, a server registration and allow rules in Antigravity,
entries in Claude's and OpenCode's user settings, files in your projects' harness folders and its state in
`~/.meridian`, and it never cleans any of them up. The sessions it launched stay in each
harness's own store (`~/.claude`, `~/.codex`, `~/.pi`, …) and remain resumable without
Meridian, except Pi sessions older builds started, kept under `~/.meridian` (step 9 below).

To remove the rest, paste this prompt into a coding agent. Start that agent in its harness
directly (`claude`, `codex`, …), not through `meridian`, because the last steps delete the
state a Meridian session runs on.

```text
Uninstall Meridian (the meridian-cli package) from this machine. It does not clean up after
itself, so find each piece below and show me the exact paths you found. Ask me before you
stop, edit or delete anything, one group at a time, because I may want to keep some of it.
Touch only the Meridian pieces named here, never a harness's own config or sessions
beyond the entries in steps 4 and 5. If MERIDIAN_HOME is set, it replaces ~/.meridian
everywhere below. Steps 1 to 7 need the `meridian` command, so do them before step 8.

1. Running work. Check that no Meridian session or spawn is running (`meridian spawn list`
   in each project). Run `meridian machine list`; on each machine it names I may want to
   run this uninstall too. Run `meridian artifact list`, then `meridian artifact stop
   <slug>` for each serve: this also removes its `tailscale serve` or `tailscale funnel`
   path, which otherwise stays registered.

2. The sync service. `meridian sync service uninstall` stops and deletes the user service
   for the current home: ~/.config/systemd/user/meridian-sync.service on Linux,
   ~/Library/LaunchAgents/dev.meridian.sync.plist on macOS. Look for more units named
   meridian-sync-<8 hex digits>.service or plists named dev.meridian.sync.<8 hex
   digits>.plist, from installs with another MERIDIAN_HOME. Remove each one by hand:
   `systemctl --user disable --now <unit>`, delete the file, `systemctl --user
   daemon-reload`; on macOS, `launchctl bootout gui/$(id -u)/<label>`, then delete the plist.

3. Project files. The folders Meridian ran in are the "path" values in
   ~/.meridian/projects/*/roots/*.json, plus any I name. In each one that has a mars.toml,
   run `meridian mars unlink <target>` for every entry in `targets` in mars.toml and
   mars.local.toml (.claude, .codex, .opencode, .pi, .agy, …). That deletes the skills,
   agents, hooks and MCP entries Mars installed in those folders and keeps files that
   aren't Mars's. Then show me the Meridian and Mars files left in the project:
   meridian.toml, meridian.local.toml, mars.toml, mars.local.toml, mars.lock, .mars/ and
   .mars-src/. Say which ones git tracks, because deleting a committed file changes the
   project for everyone who shares it. .mars-src/ holds agents and skills written for
   that project, so ask before deleting it. Skip this step for a project that keeps
   using Mars.

4. MCP registration. If I set it up for hand-started Claude Code or Codex sessions, use
   `claude mcp remove --scope user meridian` and `codex mcp remove meridian` for the
   matching registrations; repeat for any other CLAUDE_CONFIG_DIR or CODEX_HOME I use.
   Only remove the Meridian registrations. Claude Code and Codex sessions started
   through Meridian get their registration per launch; those need no cleanup.
   For Antigravity, use `agy mcp remove meridian` to remove the user-wide entry.
   In ~/.gemini/antigravity-cli/settings.json (Antigravity's settings), remove the entries
   `read_file(<Meridian home>/agy/watch)` and `mcp(meridian/meridian)` from
   `permissions.allow`, where <Meridian home> is ~/.meridian written out in full. Keep the
   file valid JSON.

5. Harness user settings. In settings.json in ~/.claude (or $CLAUDE_CONFIG_DIR), remove
   the `mcp__meridian__meridian` allow and the entries of `permissions.allow` that start
   with `Bash(meridian `. Pre-0.32 launches also wrote `sandbox.excludedCommands` entries
   starting with `meridian ` and files named `meridian*.rules` under ~/.codex/rules/
   (or $CODEX_HOME/rules/). Remove those legacy grants if present, not `default.rules`.
   In opencode.json and opencode.jsonc in ~/.config/opencode (or
   $XDG_CONFIG_HOME/opencode, or $OPENCODE_CONFIG_DIR), remove entries of `permissions`
   whose action is `shell` and whose resource starts with `meridian`. Show me the
   entries and delete only those; keep every other entry, key and comment.

6. Shell completion, if `meridian completion install` ever ran. The script is at
   ~/.local/share/bash-completion/completions/meridian, ~/.zsh/completions/_meridian,
   $ZSH_CUSTOM/completions/_meridian or ~/.config/fish/completions/meridian.fish, or
   wherever --output put it. With --add-to-startup it also added two lines: in ~/.bashrc
   the line "# Load meridian completion" and the line after it, or in ~/.zshrc the line
   "# meridian completions" and the fpath line after it.

7. Mars outside projects. Ask me first whether I still use Mars, the package manager
   Meridian bundles; if I do, skip this step. If ~/mars.toml exists, an older Mars
   installed into folders under my home (~/.claude and others): run `meridian mars --root
   ~ unlink <target>` for each entry in its `targets` before deleting ~/mars.toml,
   ~/mars.local.toml and ~/mars.lock. Then the rest: ~/.mars or $MARS_HOME (my own Mars
   packages), Mars's download cache (`meridian mars cache info` prints its path, such as
   ~/.cache/mars/cache; delete the mars/ folder that holds it), ~/.mars-src,
   ~/.mars-migration-backup/, and old Mars config in ~/.config/mars/,
   $XDG_CONFIG_HOME/mars/, $MARS_CONFIG_DIR or, on macOS, ~/Library/Application
   Support/mars/.

8. The command. `uv tool uninstall meridian-cli`, or `pipx uninstall meridian-cli` if
   pipx installed it (`uv tool list` and `pipx list` show which). After a plain `pip
   install`, `pip uninstall meridian-cli` leaves its dependencies installed, among them
   mars-agents and meridian-sync, which provide the `mars` and `meridian-sync` commands;
   ask me whether to uninstall those too.

9. ~/.meridian, Meridian's state. Deleting it loses Meridian's records of every spawn and
   session, their reports, work items, saved machines, this machine's Meridian identity
   and ~/.meridian/config.toml. Before deleting it, check and tell me about:
   - ~/.meridian/git/: clones of git contexts. Show any uncommitted or unpushed changes.
   - ~/.meridian/context/: work items and notes for contexts that aren't in git.
   - ~/.meridian/meridian-pi/sessions/, if it exists: Pi sessions that older Meridian
     builds launched, which live only here, not in Pi's own store. Newer Pi
     sessions are in Pi's store and stay.
   - session archives in another folder, if history.archive.destination in a Meridian
     config points there.
   Control sockets live inside ~/.meridian/s/ and go with it; also delete /tmp/meridian-<my uid>/
   if it exists (from older builds, compatibility links, or a long MERIDIAN_HOME).

10. Settings I may have added myself while following Meridian's docs. Search
    ~/.claude/settings.json (beyond step 5's entries), ~/.gemini/antigravity-cli/settings.json,
    my shell startup files and ~/.ssh/environment for "meridian", ENABLE_PROMPT_CACHING_1H,
    crossSessionInbound and MERIDIAN_ variables, show me the matches and change nothing
    unless I say so.
```

## Architecture

```mermaid
graph TB
    User([You]) --> Primary["meridian<br/>(primary session)"]

    subgraph Packages
        Sources["git sources"] -->|"mars add/sync"| Store[".mars/"]
        Store -->|"materialize targets"| Tool[".claude/ · .codex/ · .opencode/ · .pi/"]
    end

    subgraph Runtime
        Primary -->|"meridian spawn"| Router{"Model router"}
        Router --> Claude["Claude Code"]
        Router --> Codex["Codex CLI"]
        Router --> OpenCode["OpenCode"]
    end

    subgraph State[".meridian/"]
        Spawns["spawns + reports"]
        Sessions["sessions"]
        Work["work items"]
    end

    Agents --> Primary
    Primary --> State
    Claude & Codex & OpenCode -->|"meridian CLI"| State
```

## Agent Packages

**[meridian-dev-workflow](https://github.com/haowjy/meridian-dev-workflow)** — A dev team: architects, coders, reviewers, testers, researchers, documenters, and the orchestrators that coordinate them.

**[meridian-base](https://github.com/haowjy/meridian-base)** — Core coordination primitives. Included as a dependency of meridian-dev-workflow.

## Docs

- [Getting Started](docs/getting-started.md) — prerequisites, harness setup, tool integration
- [Delegating work](docs/spawning.md) — spawn, wait, read results, continue and fork
- [Agents](docs/agents.md) — choose, change and write agents
- [Work items](docs/work.md) — work items, checkouts, shared context
- [Messaging](docs/messaging.md) — sessions, people and machines
- [Notifications](docs/notifications.md) and [hooks](docs/hooks.md)
- [Harness notes](docs/harnesses.md) — Claude, Codex, OpenCode, Pi and agy
- [Troubleshooting](docs/troubleshooting.md) — symptom, command, fix
- [Command reference](docs/reference/commands.md), [configuration](docs/reference/configuration.md), [agent profiles](docs/reference/agent-profile.md), [extensions and MCP](docs/reference/extensions-and-mcp.md)
- [Upgrade notes](docs/upgrading.md) — what changed in each release
- [INSTALL.md](INSTALL.md) — agent-friendly install guide

## Development

```bash
uv sync --extra dev
uv run ruff check .
uv run ruff format --check .
uv run pytest-llm
uv run --extra dev python -m pyright --warnings
```

See [DEVELOPMENT.md](DEVELOPMENT.md) for full dev setup.

## Contributing

This project is not accepting external contributions at this time. The maintainer is keeping it closed to outside contributions until the codebase is stable enough to support them well. Bug reports and feedback are welcome as GitHub issues.

## License

[Apache 2.0](LICENSE)
