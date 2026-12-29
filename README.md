# meridian-cli

Let coding harnesses call each other. meridian-cli lets agents running in Claude Code, Codex CLI, OpenCode, Pi and Antigravity (`agy`) spawn named specialist agents in the other harnesses, each with the model, cost, and tool environment you configured.

It is for people who already use more than one AI coding CLI and want one team of agents instead of separate chat sessions.

> **Early development.** meridian-cli is not stable. Expect breaking changes in any release. If you need a stable workflow, this project is not ready for you yet.

## Why

Good agentic coding is an allocation problem. Some tasks need the strongest model you have; some need cheap, parallel throughput; some need a specific harness feature such as sandboxing, tool behavior, context handling, or integrations.

Without meridian-cli, those choices are trapped inside separate CLIs. Switching harnesses means manually copying context between sessions and hoping the next agent understands what happened.

meridian-cli turns that handoff into a command. A caller can delegate to a named specialist, pass only the context that agent needs, and pick up the result from disk. Use the expensive model where judgment matters, use cheaper agents where throughput matters, and keep every agent inside the harness that fits the job.

## One Harness Can Call Another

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

You need at least one harness installed: [Claude Code](https://docs.anthropic.com/en/docs/claude-code), [Codex CLI](https://github.com/openai/codex), [OpenCode](https://opencode.ai), Pi or Antigravity (`agy`).

## Set Up a Project

`meridian init` by itself only bootstraps meridian-cli project config:

```bash
meridian init
```

To initialize Mars package content and link several harnesses at once in the same step:

```bash
meridian init --add haowjy/meridian-dev-workflow --link claude,codex,opencode,pi
```

For first-run onboarding, bootstrap can do setup + launch in one command:

```bash
meridian bootstrap --add haowjy/meridian-dev-workflow --link claude,codex,opencode,pi
```

List every harness you use after `--link`, separated by commas. Including `grok` installs the
package's skills into `.grok/skills/`; Meridian cannot launch Grok. `--add` / `--link` setup
flags cannot be combined with `--dry-run`.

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

## Architecture

```mermaid
graph TB
    User([You]) --> Primary["meridian<br/>(primary session)"]

    subgraph Packages
        Sources["git sources"] -->|"mars add/sync"| Store[".mars/"]
        Store -->|"materialize targets"| Tool[".claude/ · .codex/ · .opencode/ · .pi/ · .agy/"]
    end

    subgraph Runtime
        Primary -->|"meridian spawn"| Router{"Model router"}
        Router --> Claude["Claude Code"]
        Router --> Codex["Codex CLI"]
        Router --> OpenCode["OpenCode"]
        Router --> Pi["Pi"]
        Router --> Agy["Antigravity"]
    end

    subgraph State["~/.meridian/"]
        Spawns["spawns + reports"]
        Sessions["sessions"]
        Work["work items"]
    end

    Agents --> Primary
    Primary --> State
    Claude & Codex & OpenCode & Pi & Agy -->|"meridian CLI"| State
```

## Agent Packages

**[meridian-dev-workflow](https://github.com/haowjy/meridian-dev-workflow)** — A dev team: architects, coders, reviewers, testers, researchers, documenters, and the orchestrators that coordinate them.

**[meridian-base](https://github.com/haowjy/meridian-base)** — Core coordination primitives. Included as a dependency of meridian-dev-workflow.

## Docs

- [Getting Started](docs/getting-started.md) — prerequisites, harness setup, tool integration
- [Delegating work](docs/spawning.md) — spawn, wait, read results, continue and fork
- [Agents](docs/agents.md) — choose, change and write agents
- [Sandbox an agent](docs/sandboxing.md) — with `meridian-next`, the unreleased rewrite
- [Work items](docs/work.md) — work items, checkouts, shared context
- [Messaging](docs/messaging.md) — sessions, people and machines
- [Notifications](docs/notifications.md) and [hooks](docs/hooks.md)
- [Dashboard](docs/dashboard.md) and [statusline](docs/statusline.md) — see what every session is doing
- [Harness notes](docs/harnesses.md) — Claude, Codex, OpenCode, Pi and agy
- [Troubleshooting](docs/troubleshooting.md) — symptom, command, fix
- [Command reference](docs/reference/commands.md), [configuration](docs/reference/configuration.md), [agent profiles](docs/reference/agent-profile.md), [extensions and MCP](docs/reference/extensions-and-mcp.md)
- [Upgrade notes](docs/upgrading.md) — what changed in each release
- [Uninstalling](docs/uninstalling.md) — remove Meridian and everything it leaves behind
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
