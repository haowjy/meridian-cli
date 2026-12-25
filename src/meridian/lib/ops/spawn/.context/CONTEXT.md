# Spawn operations

Create, continue and fork run `check_child_launch` before write bootstrap: caller
capability, sandbox identity, passthrough and depth. The deprecated `streaming serve`
runs the same entry check, but its CLI startup writes project state before it can
refuse. No refused launch leaves a spawn row. The launch bind holds each child to
the caller's floor; a floored caller binds a preview before the row exists. Both
the entry check and the bind read the boundary from `os.environ`, before direnv
reversal can change it.
Continue and fork recheck passthrough arguments found in their source snapshot:
native flags can override the resolved sandbox or approval policy. The harness
escape runs outside the native sandbox, so refusal precedes state writes.

An observing wait pins a launch, not just a spawn ID, so a continue does not
replace the result being waited on. No-argument wait includes the caller's
transitive active descendants and owed direct background results, while excluding
siblings and ancestors. What a caller owns is read from its own spawn row
(`state/spawn_ownership.py`), never from `MERIDIAN_CHAT_ID`, which names the conversation that
launched a child and is empty for one started from a script. Collection records exactly which launches were delivered;
acknowledgement consumes those launches even if the spawn has since continued.

Consumption is scoped to the caller: reading a result from a nested non-owner
cannot consume the primary's child. Cross-project CLI reads do not observe results.
A failed observation must not replace a result already shown.

Cancel and destructive operations select stored status, not the derived display
status: a dead launch still needs its outcome persisted before cleanup. Cancel, done,
and rearm use the same ownership rule: a session controls itself and its descendants
(or its own chat's spawns when it has only a chat ID). Only a terminal can cancel across
sessions. Bulk cancellation selects authorized IDs from one scan of the local runtime
and stops the caller last if it is also a target.

Native-ID continuation preserves the supplied native ID and its harness namespace;
the chat's newest spawn can refer to a different native session. Exact continuation
rejects launch identity and policy changes before replay.

No-argument `spawn wait` gives a missing history index its own sticky cold-build budget,
and the wait deadline bounds one catch-up attempt. If the index is still busy, the command
exits cleanly with a discovery-pending checkpoint and does not print "No pending spawns"
until discovery has complete coverage. Candidate lookup is scoped in the index to the
current chat (or the caller's recursive subtree), and selected rows are then checked
against authoritative spawn state. Already-finished owed children are taken oldest first,
at most 32 per call, and render with the same header and `spawn show` lookup as
`spawn collect`; running targets are not capped. In structured output, blocked-on results
are in `spawns` and finished owed results in `owed_spawns` (no `report_body`, even with
`--full`). Children found only when the wait returns are in `since_started_spawns`: they
are advisory and change no count, fail-fast result, observation or exit code.
