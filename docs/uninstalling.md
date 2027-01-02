# Uninstalling Meridian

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

1. Running work. Check that no Meridian session or spawn is running (`meridian spawn list --global`
   covers every project). Run `meridian machine list`; on each machine it names I may want to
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
   `permissions.allow`, where <Meridian home> is ~/.meridian written out in full. In
   ~/.gemini/config/hooks.json, remove the key that ends in `meridian-tool-rules` (it starts with the
   control character `\u0001`) with its value. Keep
   both files valid JSON.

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
   mars-agents and meridian-sync, which provide the `mars`, `meridian-sync` and
   `meridian-mcp` commands;
   ask me whether to uninstall those too.

9. ~/.meridian, Meridian's state. Deleting it loses Meridian's records of every spawn and
   session, their reports, work items, saved machines, this machine's Meridian identity
   and ~/.meridian/config.toml. Before deleting it, check and tell me about:
   - ~/.meridian/git/: clones of git contexts. Show any uncommitted or unpushed changes.
   - ~/.meridian/context/: work items and notes for contexts that aren't in git.
   - ~/.meridian/meridian-pi/sessions/, if it exists: Pi sessions that older Meridian
     builds launched, which live only here, not in Pi's own store. Newer Pi
     sessions are in Pi's store and stay.
   - session archives, if a Meridian config still has the old history.archive.destination
     key: session archiving has been removed, but the folder it wrote to may remain.
   Control sockets live inside ~/.meridian/s/ and go with it; also delete /tmp/meridian-<my uid>/
   if it exists (from older builds or a long MERIDIAN_HOME).

10. Settings I may have added myself while following Meridian's docs. Search
    ~/.claude/settings.json (beyond step 5's entries), ~/.gemini/antigravity-cli/settings.json,
    my shell startup files and ~/.ssh/environment for "meridian", ENABLE_PROMPT_CACHING_1H,
    crossSessionInbound and MERIDIAN_ variables, show me the matches and change nothing
    unless I say so.
```
