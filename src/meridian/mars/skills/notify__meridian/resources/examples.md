# Notify Examples

## Title and Body

The title is what a lock screen shows. Put a few lines of options or summary in the
body. Email carries every attachment; a phone push carries one per message.

- `meridian notify "Pick auth storage: sessions table or JWT" "Tradeoffs in decisions.md"`
- `meridian notify "Chapter 3 draft ready for review" "Reordered by timeline; all citations checked"`
- `meridian notify "Blocked: staging DB refuses connections" "Since 14:10; nothing else to do until it's back"`
- `meridian notify "Review the settings page" --attach screenshot.png --attach report.md`

Weak titles such as "Update", "Done", or "FYI" make the human open the session just
to learn whether the notice matters.

## Push Only and Priority

A notice normally goes to push and email. Add `--no-email` when it can wait until the
human next checks their phone: for example, an uncertain call or a finished task they
were not waiting on. `--priority` runs from 1–5 (default 3); raise it only for a failure
that costs something while it waits, such as a broken deploy or runaway job.

## Uncertain Calls

When you keep going past a costly uncertain call, tell the human before more work
builds on it and reversing it gets expensive. Record the call with the work item's
decisions, then batch open calls into one notice at the next pause. Name what you
chose, the main alternative, and where the record is:

`meridian notify --no-email "2 open calls in decisions.md" "Kept sync; split billing"`

Confident calls and cheap-to-undo choices need no notice.
