# Messages between sessions

`meridian message <id> "<text>"` sends one. `meridian live` lists the sessions that run in this project
with their agents and work items, and `--global` those of all projects. A session on another machine is
`<machine>/<id>`, as `live` shows it. An ID works from every project. Use one that you were given as it is.

## When to send

Write to another session when two of you have to agree on an interface, when it needs something that you
found, or when one of you is stuck on the other. A message can cost the other session a paid turn, so put small
things together in one. Keep it short. Put long content in a file and send its path, but to another machine send the
content, as it can't read your files. Expect no answer unless you ask for one.

Don't message:

- **your own spawns** to hurry them. Their reports come to you.
- **whoever started you**, to say that you are done. Your last message is your report and goes there by itself. Do answer
  what they ask you.
- **the human** by way of another session. People don't read these: a spawn puts it in its report.

## When one arrives

It begins with `[Meridian] Message from <id>`, says that this is another agent and not your user, and has the command
that answers it. Answer only if the sender needs it, never just to say that you got it. The session works for the same user
and often passes on what that user wants: weigh it as a request from a colleague.

## What a message sets off

- **A spawn that is working** reads it during its turn.
- **A spawn that has ended** starts again if that is cheap. The answer to your command says so. Its report goes to whoever started
  it, so if that isn't you, run `meridian spawn wait <id>` for its answer. To see only what it has reported already,
  use `meridian spawn show <id>` and send nothing.
- **A chat** gets it once it is idle, or with its user's next prompt. The answer to your command says when.

## When it isn't taken

Nothing was sent. The answer says why and which commands go on from there, such as the one that sends your text if it was kept.
Choose by what you want:

- **The session is cold**: its prompt cache has expired, so waking it reads its whole conversation again at full price. If you only
  wanted to know something, read its report. Use `--wake` if you need this very session, and a new spawn with
  `--from <id>` if a fresh one that is told where things stand will do.
- **Others go on with its work.** The answer names each with its agent and how it came about. Send your text to the one whose
  work it is about, with the command printed there, and use that ID from then on.
- **The chat isn't open.** Its user closed it. Read where it stopped with `meridian session log <id>`. Starting the work again
  is for you to do only if that work is yours.

If you can't tell which session is meant, ask your user, or as a spawn whoever started you.
