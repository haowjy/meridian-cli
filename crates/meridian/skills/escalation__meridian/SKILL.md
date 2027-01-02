# When a spawn was refused something

An agent can do what its user can, less what its profile denies and what its approval mode holds back.
Meridian adds no sandbox and no network rules. So an error such as a closed port or a missing
file permission comes from the machine or from the CLI that the agent runs in: fix it there.

`meridian spawn show <id>` has the report, and a line `Not allowed: <tool> (<who refused it>)` for
each permission that was refused. What to do depends on who refused it:

- **The profile denies the tool or the command.** That is on purpose. Do that step yourself, or give it to an
  agent whose profile allows it. Don't have the spawn reach the same effect another way. Ask the
  human to change the profile only if the need comes back.
- **Nobody was there to answer.** A permission request waits only while a person is attached. Ask the human to run
  `meridian attach <id>`, then send the spawn a message that has it try again.
- **The CLI's own model refused it**, in approval mode `auto`. The line has the reason. If the call was
  right, ask the human whether the spawn may run in a more open mode.

`meridian spawn --continue <id> --approval <mode> --prompt-file <file>` goes on with the same conversation in another mode.
`auto` lets a model of the CLI decide, and `open` asks nothing. Ask the human before you
use `open` for an agent whose profile names a stricter mode.

Before a start, `meridian spawn --dry-run` with the same options prints the approval mode that it would get and each rule of the
profile that its CLI can't be held to.

When you bring it to the human, name the operation that failed, its exact error, and the smallest change that allows it.
