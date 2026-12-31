# tool_policy_runtime/ — Context

`evaluate.py` is the only place a tool call is decided against a launch's rules. Pi's
`meridian-permissions` extension (`pi_runtime/`) and the `PreToolUse` hooks of Codex, Claude and
agy each run it once per call and act on the answer; none holds rule-matching code. The request and
answer shapes are in the module docstring. The policy is `ExtensionPolicy`
(`lib/harness/projections/tool_extension_policy.py`), JSON in `_MERIDIAN_TOOL_POLICY`.

- **Second check on Claude and agy.** Both also carry the rules natively and check them after
  every hook, against what a person's own hook made of the command. The hook covers what the agent
  wrote. The native rules stay: they catch a command a hook rewrote *into* a denied one, read
  compound syntax the splitter can't, and hold where the hook doesn't run. So their policy holds
  only scoped denies (and Claude's asks), never `bash_fail_closed`, and a call it has no opinion on
  gets no answer rather than `allow`, which would skip the native check.
- **Stdlib only, no Meridian imports.** A hook starts it per shell call; a CLI import costs
  too much (#721). The interpreter is the one Meridian ran on, passed explicitly with `-I`
  (`evaluator_argv()`; Pi gets it as JSON in `_MERIDIAN_TOOL_EVALUATOR`).
- **Fail closed.** A missing policy, bad request, crash or unreadable answer refuses
  on every caller. The hook commands wrap a failure into a refusal, since Codex, Claude and agy all
  let a call run when its hook fails. They can't catch the harness's own hook timeout, which lets the
  call run; the evaluator is linear in the command so that only a stuck process reaches it. The Pi
  extension blocks on any failure to get a valid answer, a timeout included.
- **Command grants before rules.** Meridian's own commands (`meridian_commands`) are allowed
  as a whole command before any rule is read.
- **Ask.** The evaluator answers `ask`; Pi prompts in a primary TUI and rejects otherwise with
  the policy's `headless_reject_reason`. Codex cannot ask, so its compile turns `ask` into
  `deny` and the script refuses any `ask` it still sees. Claude prompts in a primary. agy drops a
  hook's `ask` when a later hook answers `allow` (1.6.7), so an interactive ask isn't in its policy;
  `force_ask` holds but removes agy's "always allow" choices. In every spawn an ask is a deny.
- **Decision table:** `tests/fixtures/tool_policy_cases.json`, run in
  `tests/unit/harness/test_tool_policy_evaluator.py`. Change a decision there first.
- `bash_fail_closed` and which tools need the evaluator at all are compile-time choices in
  `tool_extension_policy.py` (`bash_fails_closed`, `needs_extension`).

Do not add a shell parser to close individual gaps: wrappers, `bash -c`, substitutions and
interpreters get past the splitter by design, and it is an accident guard, not a sandbox.
