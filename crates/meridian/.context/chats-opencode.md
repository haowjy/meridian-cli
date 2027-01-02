# OpenCode chats

An OpenCode chat's client is in the shim of its server (`shim/opencode.rs`, `shim/opencode/`). What holds for every chat is in
[chats.md](chats.md).

## What passes between the TUI and the server

- **OpenCode takes a turn of ours in beside the person's**, where Codex refuses it. So all of the person's requests to a conversation pass
  its `Gate` (engine, `tui/opencode/gate.rs`): no turn of ours begins while one of them is unanswered, and they wait while OpenCode owes the
  answer to a post that may begin one. It goes by requests and answers. Events come too late for that.
- **What the person sends to an OpenCode conversation passes in the order in which it came, and waits for half a second in all** (`Client::let_in`).
  It comes to the gate once its whole body is here: an Esc once waited for good behind a prompt that was still being sent. From then on one deadline counts
  for all that it waits for, so never give a step in there a limit of its own. A prompt is held up while something is to go along with it, and whatever comes
  behind it ends that: an Esc once overtook the prompt, which then began a turn after it. Only the answer to a prompt or a `/command` is
  waited for, as an Esc needs its turn, also if that was sent before the Esc came. Never wait for any other: a `!command` is answered only at its end.
- **A prompt on its way to OpenCode has an owner** (`Theirs` in `shim/opencode/client.rs`), which tells the chat if OpenCode doesn't take it, however that
  comes. Without that the chat counted as running for good.
- **After a post without an answer that may begin a turn, an OpenCode chat starts nothing by itself until it has a new server** (`Talk::lost_one`):
  OpenCode may begin that turn at any time. Reports go along with the person's prompts then, and `live` and `spawn show` say so. One that only
  went along with a prompt begins nothing, so it changes nothing.
- **What runs in an OpenCode server the shim reads from a stream of events of its own** (`Link::listen`), from before the first TUI until the server ends. A
  TUI's stream only passes: one that read slowly and then closed once hid that a turn ran, and the conversation was opened a second time beside
  it. While the shim's own is broken off, `activity.known` says so in its log, and `must_be_free` refuses whatever may be at work there.

- **A conversation goes by its own agent's rules, and never by those of the chat that shows it** (`Daemon::chat_instructions`, by the recipe that also says its
  instructions). The shim once had one list for the chat, and a restricted agent's conversation lost its rules when it was opened from
  another's. One that no thread has, or that Python ran last, goes by the chat. What else a policy has is nothing that an
  OpenCode chat can be held to, so nothing else of it goes by the chat.

## Passwords, tabs, subagents and shells

- **OpenCode's own user has two passwords**: the TUI's opens only the proxy, and the server's never leaves the shim and the server's
  environment, from which OpenCode takes it before it runs anything. The built-in terminal's WebSocket has a ticket in its address and no
  password, so that address is never logged or put into an error.
- **OpenCode keeps the tabs of a window by the address of its server, so a chat's proxy has the same one each time** (`shim/opencode/address.rs`): a
  port and a path that follow from the home and the chat's handle. The path is what keeps two chats apart, as they can come to the same port. Change
  either and everybody's tabs are gone, without a word. If the port is taken, the chat opens on another one without them. Limit: a conversation
  begun with `/new` is a chat of its own, so `--continue` of that one brings back only its own tab, and `--continue` of the chat whose
  window it was brings back all.
- **What a person runs inside an OpenCode chat, by `!command` or in the built-in terminal, has the chat's token and names no
  conversation**, so Meridian refuses it there (`Daemon::holder`). Don't take the one on the screen: an agent that takes the name out of its
  environment would act as that one.
- **A subagent of an OpenCode chat acts for the person's conversation that its parents lead to** (`HarnessEvent::SubagentHeld`), by the tool and by its
  shell. Only OpenCode knows the whole chain, so the shim follows it (`Link::hold_subagent`), and the daemon is told where it ends. In the process's `held`
  a subagent is an entry of its own with that conversation's thread.
- **Limit: a person who has comments in `OPENCODE_CONFIG_CONTENT` can't open an OpenCode chat**, and is told so. Meridian has to read that to add its tool.
