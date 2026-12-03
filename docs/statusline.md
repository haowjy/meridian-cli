# Harness statuslines

Meridian bundles a statusline for Claude Code and Antigravity CLI (`agy`), and
a Pi extension that adds the Meridian chat or spawn ID to Pi's existing footer.

## Preview and customize

Run `meridian statusline` in a terminal. The top panel shows the Claude Code
and agy layouts with sample data at your terminal width.

- Use Up/Down or `k`/`j` to select a segment. Space or Enter toggles it.
- Use Shift+Up/Down, `K`/`J`, or `[`/`]` to move it. The enabled segments
  appear in the order you see them. Press `r` to put back the defaults.
- Press `s` to save, then `q` to quit. The `* unsaved` marker means your
  preview differs from what's saved; quitting discards those changes.

Use `i` to install for detected harnesses or `u` to uninstall. These keys
change your harness settings immediately; they don't save the preview layout.
If you're running without a terminal, `meridian statusline` prints the same
summary as `meridian statusline status`.

## Install, check, or uninstall

To try Meridian's statusline in just Claude Code:

```bash
meridian statusline install --harness claude
meridian statusline status
# When you want your previous statusline back:
meridian statusline uninstall --harness claude
```

Use `--harness agy` or `--harness pi` for those harnesses. Without
`--harness`, install looks for each supported harness's config directory
or executable on `PATH`. Uninstall checks their config directories and
looks for saved backups. Open a new harness session if an existing session
doesn't pick up the change.

Claude Code and agy install by replacing the `statusLine` entry in their
user settings, not by replacing the whole file. Uninstall restores the saved
entry or removes Meridian's entry if there wasn't one before. Each settings
file has its own backup. If you changed or removed the entry yourself,
uninstall leaves the settings file alone and clears the stale backup.

Pi's extension only adds the Meridian ID. If you already have a file at
the extension's path, Meridian leaves it alone. Codex and OpenCode are
unsupported: Codex's statusline accepts built-in items rather than a command;
OpenCode needs a native TUI plugin that Meridian doesn't bundle.

Use `meridian statusline status --json` to inspect the configured segments,
settings paths and available backups from a script. Install and uninstall
also accept `--json` and report an outcome for each target. If any target
fails, the command still tries the others and exits nonzero.

## Edit the layout in TOML

To show the model, session cost, and Git branch in that order, add or edit this
section in `~/.meridian/config.toml`:

```toml
[statusline]
segments = ["model", "cost", "branch"]
```

This is user-only configuration. Claude Code and agy read it the next time
they render; you don't need to reinstall. They skip segments for which the
harness supplied no data. Pi's extension doesn't use the segment list.

| Segment | Shows |
| --- | --- |
| `model` | The model answering the session. |
| `context` | The percentage of context used and the total window size. |
| `quota` | Usage in the five-hour and weekly quotas. |
| `cache` | Whether the prompt cache is cold or how long it will stay warm. Claude Code only. |
| `meridian_id` | The Meridian chat or spawn ID, for tracked sessions. |
| `cost` | The total cost of the session in USD, when reported. |
| `cwd` | The name of the current working directory. |
| `branch` | The current Git branch. It aligns to the right when it is last and the terminal width is known. |
