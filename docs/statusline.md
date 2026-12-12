# Harness statuslines

Meridian bundles a customizable statusline for Claude Code and Antigravity CLI
(`agy`), and a Pi extension that adds the Meridian agent profile and session ID
(chat ID for interactive sessions, spawn ID for spawned children) to Pi's footer.
Nothing changes in your harness configs until you run `meridian statusline install`.

## Install, check, or uninstall

To install Meridian's statusline in Claude Code, check what is configured, and
later restore your previous setting:

```bash
meridian statusline install --harness claude
meridian statusline status
meridian statusline uninstall --harness claude
```

Pass `--harness agy` or `--harness pi` to target those harnesses individually.
Without `--harness`, `install` targets every supported harness whose config
directory or executable (`claude`, `agy`, `pi`) is present, and `uninstall`
targets every supported harness with a config directory or saved backup.
Restart an open harness session if it doesn't pick up the updated setting right
away.

| Harness | File Meridian edits | Behavior |
| --- | --- | --- |
| Claude Code | `$CLAUDE_CONFIG_DIR/settings.json` (default `~/.claude/settings.json`) | Replaces only the `statusLine` key with `meridian statusline render --harness claude`; preserves the rest of the file and comments. |
| `agy` | `~/.gemini/antigravity-cli/settings.json` | Replaces only the `statusLine` key with `meridian statusline render --harness agy`; preserves the rest of the file and comments. |
| Pi | `$PI_CODING_AGENT_DIR/extensions/meridian-statusline.ts` (default `~/.pi/agent/extensions/meridian-statusline.ts`) | Writes a Meridian-managed extension adding the agent profile and Meridian session ID to Pi's stock footer. Leaves any existing unmanaged file at that path untouched. |

Before replacing `statusLine` in Claude Code or `agy`, Meridian saves the
previous entry (or records that none existed) under
`~/.meridian/statusline/backups/`, keyed by the resolved settings file path.
`uninstall` edits a settings file only while its `statusLine.command` still
points at `meridian statusline render`: it restores the backup (or removes
`statusLine` if none existed before install) and deletes the backup. If you
changed or removed `statusLine` by hand after installing, `uninstall` leaves
the settings file untouched and clears the unused backup.

Codex and OpenCode are unsupported.

Pass `--json` to `status`, `install`, or `uninstall` for machine-readable
output (`segments` plus per-harness `harness`, `supported`, `state`,
`settings_path`, `has_backup`, and `detail` / `outcome`). If any harness fails
during `install` or `uninstall`, Meridian still processes the remaining
harnesses and exits nonzero.

## Preview and customize

Run `meridian statusline` in an interactive terminal to open the live
customizer. The top panel previews the Claude Code and `agy` layouts with
sample data at your terminal width (Pi uses its own footer and is not previewed
here).

- Use Up/Down or `k`/`j` to select a segment. Space or Enter toggles it.
- Use Shift+Up/Down, `K`/`J`, or `[`/`]` to reorder segments. Enabled segments
  render in the order shown. Press `r` to reset the preview to the default
  layout (press `s` afterwards if you want to save that reset).
- Press `s` to save the segment list to `~/.meridian/config.toml`, then `q` or
  Esc to quit. The `* unsaved` marker means the preview differs from
  `~/.meridian/config.toml`; quitting without saving discards those edits.
- Press `i` to run `install` or `u` to run `uninstall` across detected
  harnesses immediately (these keys do not save the preview layout).

Without an interactive terminal (for example when piped or redirected),
`meridian statusline` prints the same summary as `meridian statusline status`.

## Edit the layout in TOML

To show the model, Meridian agent profile, session ID, and Git branch in that order, edit
`~/.meridian/config.toml` (project `meridian.toml` files cannot override this
section):

```toml
[statusline]
segments = ["model", "agent", "meridian_id", "branch"]
```

`meridian statusline render` reads `~/.meridian/config.toml` on each redraw, so
Claude Code and `agy` pick up layout edits without reinstalling. The default
order is model, context, quota, cache, agent, Meridian ID, work item, then
branch. If you already saved a custom segment list, add `agent` or `work` to it
to show the profile or work item attached to the session. Missing values are
omitted. Pi's extension does not read `segments`.

| Segment | Shows |
| --- | --- |
| `model` | The active model display name. |
| `context` | Tokens in context over the model's context window, such as `47k/1000k`. When the token count isn't known, the percentage and window size. |
| `quota` | Five-hour and weekly quota usage percentages, when reported by the harness. |
| `cache` | Prompt cache status (`CW cold` or remaining warm time like `12m`). Claude Code only. |
| `agent` | The Meridian agent profile name, such as `tech-lead`. Not shown in Claude Code, which already names the agent on the prompt's top border. |
| `meridian_id` | The Meridian session ID (chat ID for interactive sessions, spawn ID for spawned children). In Antigravity CLI it appears after the first message, when Meridian registers the conversation; the agent shows from launch. |
| `work` | Current work item slug attached to this session, updated when you switch or clear work items. Truncates with `…` on narrow terminals. |
| `cost` | Total session cost in USD, when reported. |
| `cwd` | Basename of the current working directory. |
| `branch` | Current Git branch. When `branch` is last in `segments` and terminal width is known (from `agy`'s payload or `COLUMNS`), it aligns to the right edge. If the branch doesn't fit in Claude Code, Meridian drops the session ID. |

In Claude Code and Antigravity CLI the segment reads `47k/1000k`: 47,000 tokens in context, of
a model that takes 1,000,000. It turns yellow at 50% and red at 70% of the model's window, capped
at 300k and 500k tokens. A 200k model turns yellow at 100k and red at 140k; a 1M model turns
yellow at 300k and red at 500k. Claude Code doesn't report the window it auto-compacts at, so the
thresholds don't follow it: if a 1M model compacts at 400k (`autoCompactWindow` in Claude
Code's settings), it compacts after turning yellow and before turning red. When a harness sends
only a percentage, the segment shows it and turns yellow at 40% and red at 60%. Antigravity
CLI sends a percentage of the model's window, and Meridian works the tokens out from it. Pi
draws its own footer, which shows the percentage of the model's window (`4.7%/1.0M`);
Meridian's Pi extension doesn't change it.
