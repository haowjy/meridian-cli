# Operations

A spawn or chat ID asks `claim_root` first (`locate()`), so a claimed ID names its session from
any project; selectors, native IDs and legacy IDs look in the current project. A located
target carries its runtime root and project root (a row's `control_root`; that directory may
be gone, which only commands that work in it refuse). A projection keeps that root
(`RunTarget`, `ChatTarget`, `SessionLogTarget.runtime_root` and `.located`): read the session's rows from
it, never from the invoking project's root, which for a claimed ID is another project's. A
read about a named session (`standing REF`) locates the reference from the invoking project,
then reads from the located roots and resolves the work item from the named chat with an empty
environment, so the caller's `MERIDIAN_*` never answer for it. The caller's spawn ID is meaningful
only in its own root: anything keyed by "the caller" asks `RuntimeContext.caller_in(root)`
or `state/caller.py` and gets none for another root, so no observation, pin or owed result
is written there. `-C` into another project still removes the caller's project-scoped
variables for the whole invocation (`cli/main.py`); `--continue` of a claimed ID in another
project re-runs the command under `-C` (`cli/project_reentry.py`) rather than trying to
keep the caller's identity out of a launch. A claimed ID needs no `-C` when finding
the session is all `-C` would do: the ID finds its project from anywhere on its machine. `-C`
stays beside an unclaimed ID, and where it picks the project a command runs in rather than where its ID is found (`--from`,
`--fork`, `session relocate`). A command another machine sent with no `-C` that
needs a project (its catalog descriptor's `needs_project`) re-runs the same way under the
project its `Target` IDs' claims name, or is refused before bootstrap: its current directory
is that machine's home, which no read may answer for and no write may make a project of. The shared session reader also uses the caller block to catch bare references to the
caller's own IDs, which would otherwise name a different session on this machine.

`resolve_launch_inputs` settles inherited work once. Local inheritance shares the same
disk; remote inheritance goes through `join_work`, proving project, clone-relative root
and ancestor commit before choosing the work directory or validating reference files.
A failed proof returns a launch warning and no attachment, rather than creating an item
or matching by name. The caller's inherited item precedes `--from`; typed `--work` bypasses
proof and retains local name semantics. Rendering uses the join result: only a joined
remote source names a local `work show` step. The hidden `spawn context` handler adds the git proof and the projected explicit
`SourceLaunchSettings` (no `field_provenance` on the wire; non-failing on extraction error) to
its answer; local session reads do not compute the git proof. `--from` carries launch settings
only when the source is in the same project (locally via `same_runtime_root`, remotely via
`matches_committed_project_id`, so ad-hoc projects never match across machines and a moved or
deleted remote checkout carries nothing).

Work attachment publishes item links before session updates. Holding the work
and session locks together deadlocks against restore; done and reopen move the
item while its links carry attached chats to the new location.

Relocation's old-root candidates come from the harness record and control root,
not task or execution cwd. A worktree chat is pinned there intentionally;
treating its task cwd as the old project would pull it out of the worktree.
Only offer a runnable relocate command when both endpoints are known.

A chat transcript uses its recorded native binding. A missing binding or source
is unavailable, not permission to substitute a different transcript or runner
output. KB `state/native-session-binding.md` explains the identity choice.

A session-log entry is the user's text, an injected message, or one agent step: its text,
tool calls and results. Only text the user typed has role `user`; a user-role message a
plugin, hook, scheduler, task notification or peer wrote gets role `injected` (Claude:
`origin.kind` other than `human`, or `isMeta`; Pi `custom_message`; Codex's injected
context; OpenCode `synthetic` text parts). Text Meridian injects itself (peer messages,
idle nudges) carries the `[Meridian]` marker from `harness/injected_marker.py`, which every
producer builds with and the shared normalizer reads for every harness; the module also
lists the opening of the pre-marker nudges so older transcripts classify. A new producer of
user-turn text must use it. Claude's `isCompactSummary` message is the setup entry that opens
its segment, not a user entry. Tool traffic is a message with a call or a result, whatever role the harness
stored it under; each adapter sets that where it parses (`harness/transcript.py`), the
renderer never sniffs text. Views choose parts: the default shows user and assistant
text, `--tools` adds tool traffic and injected messages, `--user` keeps only the user's text.
Entries are numbered once across the session (segment 0's system prompt slot is 0, and each
compaction's summary is the entry that starts its segment); hidden entries leave gaps, so a
printed position opens in any view, and window selection (`session_render.py`) works on the
shown entries by ordinal. `--segment S` is only an offset and a scope over that numbering
(`ParsedSessionTranscript.segment_starts`), never a second numbering. Each page has a focus entry
(the newest, or the one `--around`/`--from` names); `session_log_render.py` gives it most of an
8 KB budget and previews the rest. The budget is agy's tool-result cut-off (about 10 KB) minus
room for labels and footer: raise it and agy readers lose the footer's commands. The search
index stores the same ordinals, so changing grouping, numbering or what the parsers emit means
bumping `PARSER_VERSION` in `state/native_search_index.py`.
