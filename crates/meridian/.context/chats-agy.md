# `agy` chats

An `agy` chat has no server and takes no plugin, so its client is `meridian-next chat` itself (`chat/agy/`). What holds for every chat is in
[chats.md](chats.md).

## Giving it something

- **In an `agy` chat a message without content begins the turn, and its hook puts the text in** (`Client::wake`, engine `tui/agy/talk.rs`). The text
  can't be in the message: whether the person has written or gone elsewhere meanwhile is known only once the hook asks. Until then the text is held in
  memory, the next call of the model there takes it, whoever began that turn, and every other way out proves that it didn't arrive.
  A long text goes in as parts. Its last line names it and is what is looked for, so no cut goes through that.
- **What is saved is read once more right before `agy` is sent a message** (`Talk::may_begin`): none is sent after an error, during the person's prompt or where nothing can
  be read. Limit: a turn that fails between that and the message is followed by an empty one of ours, whose hook gives it nothing.
- **What a chat lacks is worked out in one place from all that it could lack** (`Client::lack`), as good news of one thing once hid that another was missing.
- **What `agy` didn't take waits for the person's prompt** (`Talk::settle_open`), as the next try would go the same way. An Esc doesn't: the next report comes by
  itself and says that the stopped work stays stopped.
- **The way to wake `agy` is known to `meridian-next chat` alone** (`chat/agy/way.rs`), and never on disk, in a log, an argument or the daemon. On Linux `agy`
  tells nobody its token, so it gets one at its start, in the environment, in the place of any that the person has there. Elsewhere it writes its own into a
  file, and would write ours too, so there it is read from that. `command.rs::environment` leaves all of these variables out of whatever it hands on.
  It doesn't go by `for_itself`, which would lay a hash of the token beside it for all that `agy` runs.
- **Whoever connects to the hook's socket gets what is held for the conversation on the screen, once, and proves nothing by it.** The report then waits for the
  person's next prompt. The same user's programs can connect, an agent's shell too, as they can to the daemon's socket, which already gives them any
  spawn's report. A shell in `agy`'s sandbox reaches neither the token nor `agy`'s server.

## What it has saved

- **What `agy` has saved says how a turn ended, whether the person's prompt was in it and what became of a report** (`chat/agy/saved.rs`), never what the
  hook was told or that it printed something. **The hook and the look each second read the same (`Talk::look`), and `Talk` hears of every turn since the last
  that it was told of, in their order.** Whoever takes only the newest forgets that the one before failed. **Each kind of row counts by itself**: where only
  the texts can't be read, the turn has ended all the same, its report is unknown, and nothing is given until all can be read again. An `agy` that went on after a kill asked the hook before
  it saved the prompt, so the prompt is looked for once more at the end of the turn; without that the chat waited for a person who was there.
- **A turn whose hook nobody answered counts like any other, by its end** (`Talk::looks`). Meridian's program may start late or stand still, and `agy` goes on
  without it. So the client looks at rest too. It once looked only while it knew of a turn, and a report then waited for a person who had written. **A call
  counts only while its hook still waits, asked after the database was read** (`waits` in `chat/agy/client.rs`): later the turn may be over in what was read, and
  would be taken for one that runs.
- **What counts begins where it is known who had the turns** (`Talk::show`). The conversation that `agy` was started with counts from what was read before the launch (`Talk::goes_on`). One of which nothing
  is saved when it is first seen, as after `/clear`, counts from its first turn, and so does one in which none has ended by the first look. Every other one counts from that look on. Don't take a file that is newer than the
  launch for a conversation of this `agy`: another one may have made it, and then a turn of ours began where the person had written nothing. Limit: a turn that is over before the first look, in a conversation
  that `agy` wasn't started with, isn't known of, the first of a new chat too. The looks come each 250 ms until the first conversation is known and each second later, and a turn with a real model takes
  longer. So the client has to stand still for that, and the chat then waits for the person and says so.
- **It reads each second until neither the question nor what is saved has changed for ten, and again once it does** (`saved::stamp`: size and time of `<id>.db-wal`, or of the database where that is
  gone). It goes on reading while the last read of all failed, whoever made it
  (`Talk::is_unreadable`), as files that can be read again don't change by that. So an idle chat costs a few microseconds a second, and nothing hides in a database that `agy` has closed. The ten seconds have to stay: SQLite writes to the log, waits for the disk
  and only then shows that to whoever reads. A look in between has the new stamp and the old state, and a chat that never looked again hung. `-shm` would tell exactly, but to open and close it in
  this process takes away the locks of a connection that is open there, and a probe that did so crashed.
- **All reads go through `saved::read`, which leaves no file in the person's home.** A plain connection to a database that nobody has open makes two beside it that it can't remove, so it is opened as
  `immutable=1`. While the log is there the database's own time doesn't count, as `agy` changes that too when it closes one, and a look came right then. And SQLite isn't let wait for a lock: it would
  wait until the database is closed, and then make the two. Limit: if `agy` closes it at the instant of a read, which takes a person who quits during a turn or within ten seconds after it, they
  stay until it opens that conversation again. To take them away we would have to open the person's database for writing, which can hold up an `agy` that opens it then.

## The directory in the place of `~/.gemini`

- **`agy` takes no plugin as an argument, so each launch has a directory in the place of the person's `~/.gemini`** (`procs/<n>.links`,
  by `chat/agy/links.rs`): Meridian's plugin, `config/plugins.json` that names it, and a link to everything else that is theirs. What a new version of `agy` keeps in there needs
  nothing from us. **It is made once and never written to, linked anew or deleted**: another launch gets another one, so a window that is
  open keeps the plugin of its build, and nothing of ours ever goes through a link into the person's files. `platform::link` makes only
  links that a recursive delete takes away without what they lead to: a symlink, and on Windows a junction or a hard link. Don't clear
  these directories away: a conversation names files by their paths in them.
- **`agy` may move a person's files only in their own home, so a chat has `agy agents` set that up before it lays a link**
  (`set_up`, only while something of `agy_tui::IS_SET_UP` is missing). In a chat it would move their rules, skills and hooks into the launch's directory, and save the
  conversations there. A directory that `agy` makes only once it needs it, and whose content has to last, belongs into `agy_tui::LASTING`. Where that command
  doesn't do it, the chat isn't opened. Limit: what a later `agy` moves when it first runs after an update isn't known beforehand, as `agy` notes nowhere
  which version ran last. In a chat such files would end up in the launch's directory, with links to them from the person's home, and the person is told at the end. Nobody deletes that
  directory. `live_agy_chat` fails with an `agy` that has another migration: then have it done in `set_up` too.
- **What stands directly in the launch's own directories (`agy_tui::OWN`) and is no longer the link that was made counts for that launch alone**, and the
  person is told when the chat ends (`Links::differs`), as `agy` has no place for a notice before that. There is no list of what `agy` changes, so a new
  kind of file is told too. It is so for what `agy` saves by a rename: plugins turned on or off, MCP servers, permissions "for all projects",
  and the first global hook. Don't copy it back: another `agy` may have saved something there meanwhile.
- **Of two plugins with one name `agy` drops one, without a word, so ours has a name that nobody else's has**: the chat's and its process's
  (`lay`). Its directory has the same name in each chat, `agy_tui::PLUGIN`, as `agy` leaves something in the person's home for each name of a server.
  By that one a plugin is turned off, so a chat isn't opened where `config/config.json` does that to ours, or where the person has a plugin installed
  in such a directory. Limit: one of theirs in a directory of that name that `config/plugins.json` names, with a server called `meridian`, can take our tool's place. To
  find it we would have to look for plugins as `agy` does.
- **A file of theirs that can't be linked stops the chat**, by name and with what to do (`unlinked`): without it their hooks or permissions could be missing.

## Which conversation is on its screen

- **Nothing in `agy` says which conversation is on its screen, so `meridian-next chat` looks** which lock it holds (`chat/agy/client.rs::look`). It
  proves with its shim key that it speaks for the chat, since it is the TUI's parent and not its child. Limits: a call of the tool in
  the first quarter of a second of a chat is refused and has to be made again, and once `meridian-next` is killed nobody tells of a
  change of the conversation.
- **A look costs by what `agy` has open, not by how many conversations there are** (`platform::open_in`): about 1 ms on Windows and 0.1 ms on
  Linux and macOS with 5,000. On Windows it asks about `agy`'s own handles, and a question about a pipe can hang there, so it takes only
  handles opened to read and to write, and runs on a thread that nobody waits for (`look_for`).
