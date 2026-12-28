# State machine: an idle stretch

One harness session's time between the model going quiet and the person coming back.
Meridian sends one *push* (a notification that the session is waiting) and one *warn* (the
prompt cache is about to go cold) per stretch. State: `~/.meridian/idle/<harness>-<session>.json`
(`state/idle_store.py:IdleState`). There is no status enum. The machine is spread over
`stretch_open`, the `stretch` and `anchor` counters, `schedule.push_at`/`warn_at`, and
`done["push"]`/`done["warn"]`. The policy and its reasons are in [CONTEXT.md](CONTEXT.md) and
KB `spawns/idle-notifications.md`.

```mermaid
stateDiagram-v2
  [*] --> open: arm (stretch + 1, stages scheduled, done cleared)
  open --> open: arm again in the same stretch (anchor + 1, undone stages rescheduled)
  open --> open: arm with wake=true after done["warn"]=="sent" (stretch + 1, fresh cycle)
  open --> open: fire push / warn (stage marked sent, failed or skipped)
  open --> closed: return_ (the person or the model came back)
  closed --> open: arm (a new stretch)
  closed --> [*]: file older than 7 days is collected
```

- **A stage fires once.** `fire` claims the stage in `done` before sending, so a crash after
  the claim loses that notice instead of sending it twice. A warning that acts also marks the
  push `skipped:warned`.
- **Guards** (`guards.py`) skip a stage that is stale, late, disabled or for a session that
  isn't a primary, and record why as `skipped:<reason>`.
- **Keepwarm** pings and the state reminder ride the single warning. Their per-session
  prompt-cycle state lives in `~/.meridian/idle/keepwarm/<harness>-<session>.json`
  (`state/idle_store.py:KeepwarmState`), separate from `IdleState` so older builds never open
  it. Active cycle fields apply only while `IdleState.stretch_open` is true and `stretch`
  matches; `keepwarm_override` carries across stretches, restarts, and resumes (7-day GC
  trims stale files with an override down to the override instead of deleting them, and
  deletes stale files without one).
- **A small session** (under `min_warm_tokens`) still gets the push and the warning.
  `claim_prompt` answers `skip` and clears only the due time, even past the cold deadline, so the prompt stays
  owed for a later turn.
- Change this diagram with `service.py` (`arm`, `return_`, `fire`, `claim_prompt`, `end_prompts`).

**What a rewrite could drop.** Five fields stand in for one stretch state across `IdleState`
and `KeepwarmState`. A future `v3` idle format could unify them once older builds no longer
need to read `IdleState` v2.
